//! ONC RPC v2 (RFC 5531) message encoding, TCP record marking, UDP portmapper discovery and the
//! [`RpcTransport`] seam the NFS client talks through.
//!
//! The seam exists so tests can drive the NFS protocol with an in-memory mock server: no live
//! network is required to test MOUNTv3/NFSv3 request/response handling.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::protocol::{PMAP_PROGRAM, PMAP_VERSION, PMAPPROC_GETPORT};
use super::xdr::{put_opaque, put_u32, Reader};

/// RPC version implemented by NFSv3 (`RPCVERS`).
pub const RPC_VERSION: u32 = 2;
/// `msg_type` of a call.
pub const RPC_CALL: u32 = 0;
/// `msg_type` of a reply.
pub const RPC_REPLY: u32 = 1;
/// `reply_stat` accepted.
pub const MSG_ACCEPTED: u32 = 0;
/// `reply_stat` denied.
pub const MSG_DENIED: u32 = 1;
/// `accept_stat` success.
pub const SUCCESS: u32 = 0;
pub const PROG_UNAVAIL: u32 = 1;
pub const PROG_MISMATCH: u32 = 2;
pub const PROC_UNAVAIL: u32 = 3;
pub const GARBAGE_ARGS: u32 = 4;
pub const SYSTEM_ERR: u32 = 5;
/// `reject_stat` mismatch.
pub const RPC_MISMATCH: u32 = 0;
/// `reject_stat` authentication error.
pub const AUTH_ERROR: u32 = 1;

/// Authentication flavor: no credentials.
pub const AUTH_NULL: u32 = 0;
/// Authentication flavor: Unix uid/gid (what NFS `sec=sys` exports expect).
pub const AUTH_UNIX: u32 = 1;

/// `IPPROTO_TCP`, used when asking the portmapper for a port.
pub const IPPROTO_TCP: u32 = 6;
/// Well-known portmapper port.
pub const PMAP_PORT: u16 = 111;

/// Largest RPC message accepted from the network (NFS replies with a 1 MiB read fit comfortably).
pub const MAX_RPC_MESSAGE: usize = 32 * 1024 * 1024;

/// Credentials attached to every RPC call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcAuth {
    /// `AUTH_NULL`.
    Null,
    /// `AUTH_UNIX`, the only flavor NFSv3 `sec=sys` exports accept.
    Unix {
        stamp: u32,
        machine_name: String,
        uid: u32,
        gid: u32,
        gids: Vec<u32>,
    },
}

impl RpcAuth {
    /// Builds `AUTH_UNIX` for a uid/gid pair with no supplementary groups.
    pub fn unix(uid: u32, gid: u32) -> Self {
        Self::Unix {
            stamp: 0,
            machine_name: "supercopy".to_string(),
            uid,
            gid,
            gids: Vec::new(),
        }
    }

    /// The `flavor` field of `opaque_auth`.
    pub fn flavor(&self) -> u32 {
        match self {
            Self::Null => AUTH_NULL,
            Self::Unix { .. } => AUTH_UNIX,
        }
    }

    /// The `body` field of `opaque_auth` (empty for `AUTH_NULL`).
    pub fn encode_body(&self) -> Vec<u8> {
        match self {
            Self::Null => Vec::new(),
            Self::Unix {
                stamp,
                machine_name,
                uid,
                gid,
                gids,
            } => {
                let mut body = Vec::with_capacity(32 + machine_name.len());
                put_u32(&mut body, *stamp);
                put_opaque(&mut body, machine_name.as_bytes());
                put_u32(&mut body, *uid);
                put_u32(&mut body, *gid);
                put_u32(&mut body, gids.len() as u32);
                for group in gids {
                    put_u32(&mut body, *group);
                }
                body
            }
        }
    }
}

/// Encodes a complete RPC call message (without the TCP record mark).
pub fn encode_call(
    xid: u32,
    program: u32,
    version: u32,
    procedure: u32,
    auth: &RpcAuth,
    args: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(48 + args.len());
    put_u32(&mut out, xid);
    put_u32(&mut out, RPC_CALL);
    put_u32(&mut out, RPC_VERSION);
    put_u32(&mut out, program);
    put_u32(&mut out, version);
    put_u32(&mut out, procedure);
    // cred: opaque_auth
    put_u32(&mut out, auth.flavor());
    put_opaque(&mut out, &auth.encode_body());
    // verf: opaque_auth with AUTH_NULL and an empty body.
    put_u32(&mut out, AUTH_NULL);
    put_u32(&mut out, 0);
    out.extend_from_slice(args);
    out
}

fn accept_stat_message(stat: u32) -> &'static str {
    match stat {
        SUCCESS => "success",
        PROG_UNAVAIL => "the server does not export that program",
        PROG_MISMATCH => "the server does not support that program version",
        PROC_UNAVAIL => "the server does not implement that procedure",
        GARBAGE_ARGS => "the server rejected the arguments",
        SYSTEM_ERR => "the server reported a system error",
        _ => "unknown RPC accept status",
    }
}

/// Decodes and validates an RPC reply, returning the procedure's result body.
///
/// A reply for another xid, a denied call, an authentication error or a truncated message all
/// become a descriptive `Err` (never a panic).
pub fn decode_reply(expected_xid: u32, message: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = Reader::new(message);
    let xid = reader.u32()?;
    if xid != expected_xid {
        return Err(format!(
            "RPC: reply xid {} does not match request xid {}",
            xid, expected_xid
        ));
    }
    let message_type = reader.u32()?;
    if message_type != RPC_REPLY {
        return Err(format!(
            "RPC: expected a reply message ({}), got message type {}",
            RPC_REPLY, message_type
        ));
    }
    match reader.u32()? {
        MSG_ACCEPTED => {
            // verifier: opaque_auth
            let _flavor = reader.u32()?;
            let _body = reader.opaque()?;
            let accept_stat = reader.u32()?;
            if accept_stat != SUCCESS {
                return Err(format!("RPC: {}", accept_stat_message(accept_stat)));
            }
            Ok(message[reader.position()..].to_vec())
        }
        MSG_DENIED => match reader.u32()? {
            RPC_MISMATCH => {
                let low = reader.u32()?;
                let high = reader.u32()?;
                Err(format!(
                    "RPC: the server only speaks RPC version {}..{} (this client uses {})",
                    low, high, RPC_VERSION
                ))
            }
            AUTH_ERROR => {
                let auth_stat = reader.u32()?;
                Err(format!(
                    "RPC: authentication rejected by the server (auth_stat {})",
                    auth_stat
                ))
            }
            other => Err(format!("RPC: unknown reject status {}", other)),
        },
        other => Err(format!("RPC: unknown reply status {}", other)),
    }
}

/// Wraps one RPC message in a single TCP record mark (last-fragment flag set).
pub fn encode_record(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 4);
    out.extend_from_slice(&(0x8000_0000u32 | message.len() as u32).to_be_bytes());
    out.extend_from_slice(message);
    out
}

/// Decodes one record-marked message from `buffer`.
///
/// Returns `Ok(None)` when the buffer holds only part of a message, and supports multi-fragment
/// records (a message may arrive as several fragments with the last one flagged).
pub fn decode_record(buffer: &[u8]) -> Result<Option<(Vec<u8>, usize)>, String> {
    let mut position = 0;
    let mut payload = Vec::new();
    loop {
        if buffer.len() < position + 4 {
            return Ok(None);
        }
        let header = u32::from_be_bytes([
            buffer[position],
            buffer[position + 1],
            buffer[position + 2],
            buffer[position + 3],
        ]);
        let last = header & 0x8000_0000 != 0;
        let length = (header & 0x7fff_ffff) as usize;
        if length > MAX_RPC_MESSAGE {
            return Err(format!(
                "RPC: record fragment length {} exceeds the {} byte limit",
                length, MAX_RPC_MESSAGE
            ));
        }
        if buffer.len() < position + 4 + length {
            return Ok(None);
        }
        if payload.len().saturating_add(length) > MAX_RPC_MESSAGE {
            return Err("RPC: message exceeds the size limit".to_string());
        }
        payload.extend_from_slice(&buffer[position + 4..position + 4 + length]);
        position += 4 + length;
        if last {
            return Ok(Some((payload, position)));
        }
    }
}

/// A request/response RPC channel. Production uses [`TcpTransport`]; tests use a mock.
pub trait RpcTransport {
    /// Sends one call and returns the procedure result body (the accepted reply after the RPC
    /// header). Implementations must be synchronous: one outstanding call at a time.
    fn call(
        &mut self,
        program: u32,
        version: u32,
        procedure: u32,
        args: &[u8],
    ) -> Result<Vec<u8>, String>;
}

fn seed_xid() -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    (nanos ^ (pid << 16)).max(1)
}

/// ONC RPC over TCP (RFC 5531 record marking).
pub struct TcpTransport {
    stream: TcpStream,
    auth: RpcAuth,
    next_xid: u32,
    inbound: Vec<u8>,
}

impl TcpTransport {
    /// Connects to `host:port`, trying every resolved address.
    pub fn connect(host: &str, port: u16, timeout: Duration, auth: RpcAuth) -> Result<Self, String> {
        let addresses = (host, port)
            .to_socket_addrs()
            .map_err(|error| format!("cannot resolve {}:{}: {}", host, port, error))?;
        let mut last_error = None;
        for address in addresses {
            match TcpStream::connect_timeout(&address, timeout) {
                Ok(stream) => {
                    stream
                        .set_read_timeout(Some(timeout))
                        .map_err(|error| format!("cannot set the read timeout: {}", error))?;
                    stream
                        .set_write_timeout(Some(timeout))
                        .map_err(|error| format!("cannot set the write timeout: {}", error))?;
                    return Ok(Self {
                        stream,
                        auth,
                        next_xid: seed_xid(),
                        inbound: Vec::new(),
                    });
                }
                Err(error) => last_error = Some(error),
            }
        }
        match last_error {
            Some(error) => Err(format!("cannot connect to {}:{}: {}", host, port, error)),
            None => Err(format!("{}:{} resolved to no usable address", host, port)),
        }
    }

    fn next_xid(&mut self) -> u32 {
        let xid = self.next_xid;
        self.next_xid = self.next_xid.wrapping_add(1);
        if self.next_xid == 0 {
            self.next_xid = 1;
        }
        xid
    }
}

impl RpcTransport for TcpTransport {
    fn call(
        &mut self,
        program: u32,
        version: u32,
        procedure: u32,
        args: &[u8],
    ) -> Result<Vec<u8>, String> {
        let xid = self.next_xid();
        let request = encode_call(xid, program, version, procedure, &self.auth, args);
        let framed = encode_record(&request);
        self.stream
            .write_all(&framed)
            .map_err(|error| format!("RPC write failed: {}", error))?;
        let _ = self.stream.flush();

        loop {
            match decode_record(&self.inbound)? {
                Some((payload, consumed)) => {
                    self.inbound.drain(..consumed);
                    return decode_reply(xid, &payload);
                }
                None => {}
            }
            let mut chunk = [0u8; 16 * 1024];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err("RPC: the server closed the connection".to_string()),
                Ok(read) => self.inbound.extend_from_slice(&chunk[..read]),
                Err(error) => return Err(format!("RPC read failed: {}", error)),
            }
            if self.inbound.len() > MAX_RPC_MESSAGE {
                return Err("RPC: reply exceeds the size limit".to_string());
            }
        }
    }
}

/// Asks the UDP portmapper (`rpcbind`) on port 111 for a program's TCP port.
pub fn portmap_getport(
    host: &str,
    program: u32,
    version: u32,
    protocol: u32,
    timeout: Duration,
) -> Result<u16, String> {
    let mut args = Vec::new();
    put_u32(&mut args, program);
    put_u32(&mut args, version);
    put_u32(&mut args, protocol);
    put_u32(&mut args, 0);
    let xid = seed_xid();
    let message = encode_call(
        xid,
        PMAP_PROGRAM,
        PMAP_VERSION,
        PMAPPROC_GETPORT,
        &RpcAuth::Null,
        &args,
    );

    let bind_address = if host.contains(':') { "[::]:0" } else { "0.0.0.0:0" };
    let socket = UdpSocket::bind(bind_address)
        .map_err(|error| format!("cannot open a UDP socket: {}", error))?;
    socket
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("cannot set the UDP read timeout: {}", error))?;
    socket
        .set_write_timeout(Some(timeout))
        .map_err(|error| format!("cannot set the UDP write timeout: {}", error))?;
    let address = (host, PMAP_PORT)
        .to_socket_addrs()
        .map_err(|error| format!("cannot resolve {}:{}: {}", host, PMAP_PORT, error))?
        .next()
        .ok_or_else(|| format!("{}:{} resolved to no address", host, PMAP_PORT))?;
    socket
        .connect(address)
        .map_err(|error| format!("cannot reach the portmapper at {}:{}: {}", host, PMAP_PORT, error))?;
    socket
        .send(&message)
        .map_err(|error| format!("portmapper query to {}:{} failed: {}", host, PMAP_PORT, error))?;
    let mut buffer = [0u8; 4096];
    let read = socket
        .recv(&mut buffer)
        .map_err(|error| format!("portmapper reply from {}:{} failed: {}", host, PMAP_PORT, error))?;
    let body = decode_reply(xid, &buffer[..read])?;
    let mut reader = Reader::new(&body);
    Ok(reader.u32()? as u16)
}

/// Resolves a service port: an explicit port wins, otherwise the portmapper is asked and
/// `fallback` covers servers that do not run `rpcbind` (common for dedicated NAS appliances).
pub fn resolve_port(
    host: &str,
    explicit: u16,
    program: u32,
    version: u32,
    fallback: u16,
    timeout: Duration,
) -> u16 {
    if explicit != 0 {
        return explicit;
    }
    match portmap_getport(host, program, version, IPPROTO_TCP, timeout) {
        Ok(port) if port != 0 => port,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::protocol::{MOUNT_PROGRAM, MOUNT_VERSION, NFSPROC3_GETATTR, NFS_PROGRAM, NFS_VERSION};
    use super::super::xdr::put_u32;

    #[test]
    fn call_encoding_is_wire_exact() {
        let auth = RpcAuth::Unix {
            stamp: 0,
            machine_name: "host".to_string(),
            uid: 1000,
            gid: 100,
            gids: vec![10],
        };
        let encoded = encode_call(0x0102_0304, NFS_PROGRAM, NFS_VERSION, NFSPROC3_GETATTR, &auth, &[0xaa, 0xbb]);
        assert_eq!(&encoded[..4], &0x0102_0304u32.to_be_bytes());
        assert_eq!(&encoded[4..8], &RPC_CALL.to_be_bytes());
        assert_eq!(&encoded[8..12], &RPC_VERSION.to_be_bytes());
        assert_eq!(&encoded[12..16], &NFS_PROGRAM.to_be_bytes());
        assert_eq!(&encoded[16..20], &NFS_VERSION.to_be_bytes());
        assert_eq!(&encoded[20..24], &NFSPROC3_GETATTR.to_be_bytes());
        assert_eq!(&encoded[24..28], &AUTH_UNIX.to_be_bytes());
        // cred length: stamp(4) + machine_name opaque(4+4) + uid(4) + gid(4) + gids count(4) + gids(4) = 28
        assert_eq!(&encoded[28..32], &28u32.to_be_bytes());
        // The args trail the AUTH_NULL verifier.
        assert_eq!(&encoded[encoded.len() - 2..], &[0xaa, 0xbb]);
        assert_eq!(auth.flavor(), AUTH_UNIX);
    }

    #[test]
    fn null_auth_has_an_empty_body() {
        assert_eq!(RpcAuth::Null.flavor(), AUTH_NULL);
        assert!(RpcAuth::Null.encode_body().is_empty());
    }

    #[test]
    fn reply_decoding_covers_success_and_every_denial() {
        let mut success = Vec::new();
        put_u32(&mut success, 7);
        put_u32(&mut success, RPC_REPLY);
        put_u32(&mut success, MSG_ACCEPTED);
        put_u32(&mut success, AUTH_NULL);
        put_u32(&mut success, 0);
        put_u32(&mut success, SUCCESS);
        put_u32(&mut success, 0xdead);
        assert_eq!(decode_reply(7, &success).unwrap(), 0xdeadu32.to_be_bytes());

        // Wrong xid.
        assert!(decode_reply(8, &success).is_err());

        // Accepted but not successful.
        let mut unavailable = Vec::new();
        put_u32(&mut unavailable, 7);
        put_u32(&mut unavailable, RPC_REPLY);
        put_u32(&mut unavailable, MSG_ACCEPTED);
        put_u32(&mut unavailable, AUTH_NULL);
        put_u32(&mut unavailable, 0);
        put_u32(&mut unavailable, PROG_UNAVAIL);
        assert!(decode_reply(7, &unavailable).unwrap_err().contains("does not export"));

        // Denied: RPC mismatch.
        let mut mismatch = Vec::new();
        put_u32(&mut mismatch, 7);
        put_u32(&mut mismatch, RPC_REPLY);
        put_u32(&mut mismatch, MSG_DENIED);
        put_u32(&mut mismatch, RPC_MISMATCH);
        put_u32(&mut mismatch, 2);
        put_u32(&mut mismatch, 2);
        assert!(decode_reply(7, &mismatch).unwrap_err().contains("RPC version"));

        // Denied: auth error.
        let mut denied = Vec::new();
        put_u32(&mut denied, 7);
        put_u32(&mut denied, RPC_REPLY);
        put_u32(&mut denied, MSG_DENIED);
        put_u32(&mut denied, AUTH_ERROR);
        put_u32(&mut denied, 1);
        assert!(decode_reply(7, &denied).unwrap_err().contains("authentication"));

        // Truncated.
        assert!(decode_reply(7, &success[..6]).is_err());
    }

    #[test]
    fn record_marking_handles_split_and_fragmented_messages() {
        let message = b"hello rpc";
        let record = encode_record(message);
        assert_eq!(&record[..4], &(0x8000_0000u32 | 9).to_be_bytes());

        for split in 0..record.len() {
            assert!(decode_record(&record[..split]).unwrap().is_none(), "split {}", split);
        }
        let (payload, consumed) = decode_record(&record).unwrap().unwrap();
        assert_eq!(payload, message);
        assert_eq!(consumed, record.len());

        // Two fragments, only the second flagged as last.
        let mut fragmented = Vec::new();
        fragmented.extend_from_slice(&4u32.to_be_bytes());
        fragmented.extend_from_slice(b"hell");
        fragmented.extend_from_slice(&(0x8000_0000u32 | 5).to_be_bytes());
        fragmented.extend_from_slice(b"o rpc");
        let (payload, consumed) = decode_record(&fragmented).unwrap().unwrap();
        assert_eq!(payload, b"hello rpc");
        assert_eq!(consumed, fragmented.len());

        // Hostile fragment length.
        assert!(decode_record(&[0x7f, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn port_helpers_prefer_explicit_ports() {
        assert_eq!(
            resolve_port("127.0.0.1", 20048, MOUNT_PROGRAM, MOUNT_VERSION, 20048, Duration::from_millis(1)),
            20048
        );
        assert_eq!(
            resolve_port("127.0.0.1", 2049, NFS_PROGRAM, NFS_VERSION, 2049, Duration::from_millis(1)),
            2049
        );
    }
}
