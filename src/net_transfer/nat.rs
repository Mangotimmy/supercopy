//! Automatic port exposure + NAT traversal for the serverless share code
//! (`src/net_transfer/nat.rs`).
//!
//! The existing custom protocol is untouched: this module only produces candidate `IPv4:Port`
//! endpoints for the existing `ShareCodePayload` (max 3), which the receiver already races.
//!
//! Three tiers (all bounded by timeouts and run on [`crate::net_transfer::async_rt`]):
//! 1. **PCP / NAT-PMP** (`crab_nat`) and then **UPnP IGD** (`igd-next`): map the sender's bound
//!    local port with a 3600 s lease and read back the external address. A mapping is refreshed
//!    before it expires and removed when the session ends.
//! 2. **STUN**: query the public mapping on a UDP socket bound to the *same local port* as the TCP
//!    listener. STUN never opens a port; it only supplies a speculative candidate (the listener
//!    port is used, because a UDP mapping does not prove the TCP mapping).
//! 3. **Native bore relay** ([`crate::net_transfer::tunnel`]): started in the background by
//!    default, it exposes the same listening port at `bore.pub:<assigned>` with zero external
//!    executables. The initial session code is emitted **immediately** with LAN/UPnP/STUN
//!    candidates; the tunnel endpoint is announced later through [`NatSession::take_tunnel_rx`]
//!    and the sender re-encodes the code.
//!
//! LAN/VPN addresses are collected through the existing filtered discovery logic, so unreachable
//! hypervisor/WSL/VMware adapters never enter the code while physical LAN and overlay
//! (`100.64.0.0/10`, `26/8`, `25/8`) addresses do.
//!
//! Cancellation uses [`CancellationToken`]s shared with the TCP worker: a direct (non-loopback)
//! peer makes the worker cancel the relay so nothing keeps running in the background.

use crate::net_transfer::async_rt;
use crate::net_transfer::discovery::{
    build_stun_binding_request, choose_local_ip, default_gateway_ipv4, detect_cgnat,
    enumerate_physical_ipv4_addresses, is_public_ipv4, parse_stun_mapped_endpoint,
    scan_share_code_ipv4_endpoints, MappingMethod, NatReport,
};
use crate::net_transfer::tunnel::{self, BoreConfig, TunnelHandle};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Lease requested from the gateway (same value the share dialog reports).
pub const DEFAULT_LEASE_SECS: u32 = 3600;
/// Public STUN endpoint used when no `SUPERCOPY_STUN_SERVER` override is set.
pub const DEFAULT_STUN_SERVER: &str = "stun.l.google.com:19302";

/// Options for [`NatSession::open`]. `enable == false` keeps the sender LAN-only (used by tests
/// and by callers that explicitly disable NAT).
#[derive(Debug, Clone)]
pub struct NatOptions {
    pub enable: bool,
    /// LAN/VPN candidates to use instead of scanning adapters (tests pass loopback here).
    pub advertise_ips: Vec<Ipv4Addr>,
    pub stun_server: Option<String>,
    /// Start the native bore relay fallback in the background (default: enabled).
    pub enable_tunnel: bool,
    /// Optional custom Bore relay server host from Settings (`lan_relay_server`).
    pub bore_server: Option<String>,
    pub gateway: Option<Ipv4Addr>,
}

impl Default for NatOptions {
    fn default() -> Self {
        Self {
            enable: false,
            advertise_ips: Vec::new(),
            stun_server: None,
            enable_tunnel: false,
            bore_server: None,
            gateway: None,
        }
    }
}

impl NatOptions {
    /// Production options: NAT enabled, tunnel/STUN read from the environment.
    pub fn from_env(advertise_ips: Vec<Ipv4Addr>) -> Self {
        Self {
            enable: true,
            advertise_ips,
            stun_server: std::env::var("SUPERCOPY_STUN_SERVER")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            enable_tunnel: true,
            bore_server: None,
            gateway: None,
        }
    }
}

/// Result of one exposure attempt.
#[derive(Debug, Clone)]
pub struct NatOutcome {
    pub report: NatReport,
    /// Final endpoints for the existing session code (at most 3, priority order).
    pub candidates: Vec<SocketAddrV4>,
    /// The primary advertised inbound endpoint actually present in `candidates` (if any).
    pub inbound: Option<SocketAddrV4>,
    /// Human-readable diagnostics for the console log (never shown as a false success).
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Active mapping lifecycle
// ---------------------------------------------------------------------------------------------

enum ActiveMapping {
    Crab(crab_nat::PortMapping),
    Igd {
        gateway: igd_next::aio::Gateway<igd_next::aio::tokio::Tokio>,
        external_port: u16,
        protocol: igd_next::PortMappingProtocol,
    },
}

/// A share-code exposure session: owns the router mapping, its keep-alive task and the optional
/// tunnel subprocess. Dropping it removes the mapping and kills the tunnel (best effort).
pub struct NatSession {
    outcome: NatOutcome,
    active: Arc<Mutex<Option<ActiveMapping>>>,
    keepalive: Option<JoinHandle<()>>,
    tunnel: Option<TunnelHandle>,
    tunnel_rx: Option<std::sync::mpsc::Receiver<SocketAddrV4>>,
    tunnel_cancel: Option<CancellationToken>,
}

impl NatSession {
    /// Runs the exposure pipeline synchronously (call from a sender/worker thread, never from a
    /// tokio runtime thread).
    pub fn open(port: u16, is_udp: bool, options: &NatOptions) -> Self {
        if !options.enable {
            return Self::lan_only(port, &options.advertise_ips);
        }
        async_rt::block_on(Self::open_async(port, is_udp, options))
    }

    pub fn outcome(&self) -> &NatOutcome {
        &self.outcome
    }

    /// Takes the receiver that announces relay endpoints. The sender re-encodes its code each
    /// time a new endpoint arrives (the relay may assign a different port on reconnect).
    pub fn take_tunnel_rx(&mut self) -> Option<std::sync::mpsc::Receiver<SocketAddrV4>> {
        self.tunnel_rx.take()
    }

    /// Cancellation token shared with the TCP worker: a direct (non-loopback) peer cancels the
    /// relay immediately so no background forwarding keeps running.
    pub fn tunnel_token(&self) -> Option<CancellationToken> {
        self.tunnel_cancel.clone()
    }

    fn lan_only(port: u16, lan_ips: &[Ipv4Addr]) -> Self {
        let candidates = assemble_candidates(&[], lan_ips, None, port, 3);
        Self {
            outcome: NatOutcome {
                report: NatReport {
                    lan_ip: lan_ips.first().copied(),
                    ..Default::default()
                },
                candidates,
                inbound: None,
                warnings: Vec::new(),
            },
            active: Arc::new(Mutex::new(None)),
            keepalive: None,
            tunnel: None,
            tunnel_rx: None,
            tunnel_cancel: None,
        }
    }

    async fn open_async(port: u16, is_udp: bool, options: &NatOptions) -> Self {
        let lan_ips = if options.advertise_ips.is_empty() {
            scan_share_code_ipv4_endpoints(None)
        } else {
            options.advertise_ips.clone()
        };
        let gateway = options.gateway.or_else(default_gateway_ipv4);
        let physical = enumerate_physical_ipv4_addresses();
        let local_ip = gateway
            .map(|gw| choose_local_ip(gw, &physical))
            .or_else(|| physical.first().copied());
        let mut warnings: Vec<String> = Vec::new();
        let mut report = NatReport {
            lan_ip: local_ip.or_else(|| lan_ips.first().copied()),
            ..Default::default()
        };

        let mut active: Option<ActiveMapping> = None;
        let mut lease_secs = DEFAULT_LEASE_SECS;
        let mut mapping_method: Option<MappingMethod> = None;

        // Tier 1a: PCP / NAT-PMP (the crate tries PCP first, then NAT-PMP).
        if let (Some(gw), Some(local)) = (gateway, local_ip) {
            match try_crab_nat(gw, local, port, is_udp).await {
                Ok(mapping) => {
                    let (method, external_ip) = match mapping.mapping_type() {
                        crab_nat::PortMappingType::NatPmp => (MappingMethod::NatPmp, None),
                        crab_nat::PortMappingType::Pcp { external_ip, .. } => (
                            MappingMethod::Pcp,
                            match external_ip {
                                IpAddr::V4(v4) => Some(v4),
                                IpAddr::V6(_) => None,
                            },
                        ),
                    };
                    lease_secs = mapping.lifetime().max(60);
                    report.mapped = true;
                    report.mapping_verified = true;
                    report.external_port = Some(mapping.external_port().get());
                    report.gateway_external_ip = external_ip;
                    mapping_method = Some(method);
                    active = Some(ActiveMapping::Crab(mapping));
                }
                Err(error) => warnings.push(format!("PCP/NAT-PMP: {error}")),
            }
        }

        // Tier 1b: UPnP IGD (only when the fast protocols failed).
        if active.is_none() {
            if let Some(local) = local_ip {
                match try_upnp(local, port, is_udp).await {
                    Ok(upnp) => {
                        report.mapped = true;
                        report.mapping_verified = upnp.verified;
                        report.external_port = Some(upnp.external_port);
                        report.gateway_external_ip = upnp.external_ip;
                        mapping_method = Some(MappingMethod::Upnp);
                        active = Some(ActiveMapping::Igd {
                            gateway: upnp.gateway,
                            external_port: upnp.external_port,
                            protocol: protocol_for(is_udp),
                        });
                    }
                    Err(error) => warnings.push(format!("UPnP: {error}")),
                }
            }
        }

        // Tier 2: STUN (same local port first, then an ephemeral probe for the public IP only).
        let stun_server = options
            .stun_server
            .clone()
            .unwrap_or_else(|| DEFAULT_STUN_SERVER.to_string());
        let stun_mapped = stun_same_port(port, &stun_server).await;
        report.public_ip = stun_mapped.map(|endpoint| *endpoint.ip());
        if report.public_ip.is_none() {
            report.public_ip = stun_public_ip(&stun_server).await;
        }
        report.cgnat = detect_cgnat(report.public_ip, report.gateway_external_ip);

        // Inbound candidates in priority order (tunnel first, then a public mapped WAN).
        let mut inbounds: Vec<(SocketAddrV4, MappingMethod)> = Vec::new();
        let mapping_can_be_advertised = report
            .external_port
            .zip(report.gateway_external_ip.or(report.public_ip))
            .filter(|(_, ip)| is_public_ipv4(*ip))
            .map(|(port, ip)| SocketAddrV4::new(ip, port));
        if let (Some(method), Some(endpoint)) = (mapping_method, mapping_can_be_advertised) {
            inbounds.push((endpoint, method));
        } else if report.mapped {
            let external = report.gateway_external_ip;
            if external.is_some_and(|ip| !is_public_ipv4(ip)) {
                warnings.push(
                    "router WAN address is not public (CGNAT); the mapped endpoint is not advertised"
                        .to_string(),
                );
            } else if external.is_none() && report.public_ip.is_none() {
                warnings.push(
                    "mapping accepted but no public IPv4 could be discovered; the WAN endpoint is not advertised"
                        .to_string(),
                );
            }
        }

        // The relay is a background fallback: its endpoint never blocks the initial session code.
        // Start it even when a mapping looked verified: CGNAT/ISP filters can still make the
        // router's WAN endpoint unreachable, and a direct peer cancels the relay immediately.
        let mut tunnel = None;
        let mut tunnel_rx = None;
        let mut tunnel_cancel = None;
        if options.enable_tunnel && !is_udp {
            if let Some(config) = BoreConfig::from_env_or_server(port, options.bore_server.as_deref()) {
                let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                let handle = tunnel::start(config, ready_tx);
                tunnel_cancel = Some(handle.token());
                tunnel = Some(handle);
                tunnel_rx = Some(ready_rx);
            }
        }

        let stun_candidate = stun_mapped
            .map(|endpoint| SocketAddrV4::new(*endpoint.ip(), port))
            .filter(|endpoint| is_public_ipv4(*endpoint.ip()));
        let inbound_static: Vec<SocketAddrV4> = inbounds.iter().map(|(endpoint, _)| *endpoint).collect();
        let candidates = assemble_candidates(&inbound_static, &lan_ips, stun_candidate, port, 3);
        if candidates.is_empty() {
            warnings.push("no endpoint could be advertised; a manual forward or VPN is required".to_string());
        }

        // The UI method describes the primary advertised inbound path, not merely a local mapping.
        // A STUN candidate counts only when it actually made it into the code.
        let primary = inbounds
            .first()
            .map(|(endpoint, method)| (*endpoint, *method))
            .or_else(|| {
                stun_candidate
                    .filter(|endpoint| candidates.contains(endpoint))
                    .map(|endpoint| (endpoint, MappingMethod::Stun))
            });
        report.method = primary.map(|(_, method)| method);
        report.external_port = primary.map(|(endpoint, _)| endpoint.port());
        let inbound = primary.map(|(endpoint, _)| endpoint);
        report.mapping_error = warnings.first().cloned();

        let active = Arc::new(Mutex::new(active));
        let keepalive = if active.lock().await.is_some() {
            let shared = Arc::clone(&active);
            let interval = Duration::from_secs((lease_secs / 2).clamp(60, 1800) as u64);
            Some(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(interval).await;
                    let mut guard = shared.lock().await;
                    match guard.as_mut() {
                        Some(ActiveMapping::Crab(mapping)) => {
                            let _ = mapping.renew().await;
                        }
                        Some(ActiveMapping::Igd {
                            gateway,
                            external_port,
                            protocol,
                        }) => {
                            if let Some(local) = local_ip {
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(3),
                                    gateway.add_port(
                                        *protocol,
                                        *external_port,
                                        SocketAddr::new(IpAddr::V4(local), port),
                                        DEFAULT_LEASE_SECS,
                                        "SuperCopy share code",
                                    ),
                                )
                                .await;
                            }
                        }
                        None => break,
                    }
                }
            }))
        } else {
            None
        };

        Self {
            outcome: NatOutcome {
                report,
                candidates,
                inbound,
                warnings,
            },
            active,
            keepalive,
            tunnel,
            tunnel_rx,
            tunnel_cancel,
        }
    }
}

impl Drop for NatSession {
    fn drop(&mut self) {
        let had_mapping = self.keepalive.is_some();
        if let Some(handle) = self.keepalive.take() {
            handle.abort();
        }
        if let Some(tunnel) = self.tunnel.as_ref() {
            tunnel.cancel();
        }
        if had_mapping {
            // Removing a router mapping can take seconds: never block the UI thread that drops the
            // session. The timer is built inside the runtime context (tokio needs a reactor).
            let active = Arc::clone(&self.active);
            std::thread::spawn(move || {
                let _ = async_rt::block_on(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(3), async {
                        let mut guard = active.lock().await;
                        if let Some(mapping) = guard.take() {
                            match mapping {
                                ActiveMapping::Crab(mapping) => {
                                    let _ = mapping.try_drop().await;
                                }
                                ActiveMapping::Igd {
                                    gateway,
                                    external_port,
                                    protocol,
                                } => {
                                    let _ = gateway.remove_port(protocol, external_port).await;
                                }
                            }
                        }
                    })
                    .await;
                });
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Candidate assembly (pure, unit-tested)
// ---------------------------------------------------------------------------------------------

/// Builds the final code endpoints: inbound paths first, then LAN/VPN, then the speculative STUN
/// candidate, deduplicated and capped at `max` (the existing payload supports 3).
pub fn assemble_candidates(
    inbounds: &[SocketAddrV4],
    lan_ips: &[Ipv4Addr],
    stun: Option<SocketAddrV4>,
    port: u16,
    max: usize,
) -> Vec<SocketAddrV4> {
    let mut out: Vec<SocketAddrV4> = Vec::with_capacity(max);
    let push = |endpoint: SocketAddrV4, out: &mut Vec<SocketAddrV4>| {
        if out.len() < max && !out.contains(&endpoint) {
            out.push(endpoint);
        }
    };
    for endpoint in inbounds {
        push(*endpoint, &mut out);
    }
    for ip in lan_ips {
        push(SocketAddrV4::new(*ip, port), &mut out);
    }
    if let Some(endpoint) = stun {
        push(endpoint, &mut out);
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Tier 1: gateway protocols
// ---------------------------------------------------------------------------------------------

fn protocol_for(is_udp: bool) -> igd_next::PortMappingProtocol {
    if is_udp {
        igd_next::PortMappingProtocol::UDP
    } else {
        igd_next::PortMappingProtocol::TCP
    }
}

async fn try_crab_nat(
    gateway: Ipv4Addr,
    local_ip: Ipv4Addr,
    port: u16,
    is_udp: bool,
) -> Result<crab_nat::PortMapping, String> {
    let Some(port_nz) = NonZeroU16::new(port) else {
        return Err("invalid port".to_string());
    };
    let protocol = if is_udp {
        crab_nat::InternetProtocol::Udp
    } else {
        crab_nat::InternetProtocol::Tcp
    };
    let options = crab_nat::PortMappingOptions {
        external_port: Some(port_nz),
        lifetime_seconds: Some(DEFAULT_LEASE_SECS),
        timeout_config: Some(crab_nat::TimeoutConfig {
            initial_timeout: Duration::from_millis(400),
            max_retries: 1,
            max_retry_timeout: Some(Duration::from_millis(800)),
        }),
    };
    let request = crab_nat::PortMapping::new(
        crab_nat::GatewayAddress::IpV4(gateway),
        IpAddr::V4(local_ip),
        protocol,
        port_nz,
        options,
    );
    match tokio::time::timeout(Duration::from_secs(4), request).await {
        Ok(Ok(mapping)) => Ok(mapping),
        Ok(Err(error)) => Err(format!("{error}")),
        Err(_) => Err("timed out".to_string()),
    }
}

struct UpnpMapping {
    gateway: igd_next::aio::Gateway<igd_next::aio::tokio::Tokio>,
    external_port: u16,
    external_ip: Option<Ipv4Addr>,
    verified: bool,
}

async fn try_upnp(local_ip: Ipv4Addr, port: u16, is_udp: bool) -> Result<UpnpMapping, String> {
    let mut search = igd_next::SearchOptions::default();
    search.timeout = Some(Duration::from_millis(2500));
    search.single_search_timeout = Some(Duration::from_millis(1000));
    search.gateway_ip_version = igd_next::GatewayIpVersion::V4;
    let gateway = tokio::time::timeout(
        Duration::from_secs(4),
        igd_next::aio::tokio::search_gateway(search),
    )
    .await
    .map_err(|_| "discovery timed out".to_string())?
    .map_err(|error| format!("{error}"))?;

    let protocol = protocol_for(is_udp);
    let local = SocketAddr::new(IpAddr::V4(local_ip), port);
    let external_ip = tokio::time::timeout(Duration::from_secs(2), gateway.get_external_ip())
        .await
        .ok()
        .and_then(|result| result.ok())
        .and_then(|ip| match ip {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        });

    match tokio::time::timeout(
        Duration::from_secs(3),
        gateway.add_port(
            protocol,
            port,
            local,
            DEFAULT_LEASE_SECS,
            "SuperCopy share code",
        ),
    )
    .await
    {
        Ok(Ok(())) => {
            let verified = verify_upnp_mapping(&gateway, protocol, port, local_ip).await;
            Ok(UpnpMapping {
                gateway,
                external_port: port,
                external_ip,
                verified,
            })
        }
        Ok(Err(error)) => {
            // The port may already be mapped (e.g. a previous session): adopt our own entry.
            if let Some(entry) = find_upnp_mapping(&gateway, protocol, port).await {
                if entry_points_to_us(&entry, port, local_ip) {
                    return Ok(UpnpMapping {
                        gateway,
                        external_port: entry.external_port,
                        external_ip,
                        verified: true,
                    });
                }
            }
            Err(format!("{error}"))
        }
        Err(_) => Err("mapping request timed out".to_string()),
    }
}

async fn find_upnp_mapping(
    gateway: &igd_next::aio::Gateway<igd_next::aio::tokio::Tokio>,
    protocol: igd_next::PortMappingProtocol,
    port: u16,
) -> Option<igd_next::PortMappingEntry> {
    tokio::time::timeout(Duration::from_secs(2), async {
        for index in 0..32u32 {
            match gateway.get_generic_port_mapping_entry(index).await {
                Ok(entry) => {
                    if entry.external_port == port
                        && entry.protocol == protocol
                        && entry.internal_port == port
                    {
                        return Some(entry);
                    }
                }
                Err(_) => break,
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

fn entry_points_to_us(
    entry: &igd_next::PortMappingEntry,
    port: u16,
    local_ip: Ipv4Addr,
) -> bool {
    entry.external_port == port
        && entry.internal_port == port
        && entry
            .internal_client
            .parse::<Ipv4Addr>()
            .map(|client| client == local_ip)
            .unwrap_or(false)
}

async fn verify_upnp_mapping(
    gateway: &igd_next::aio::Gateway<igd_next::aio::tokio::Tokio>,
    protocol: igd_next::PortMappingProtocol,
    port: u16,
    local_ip: Ipv4Addr,
) -> bool {
    find_upnp_mapping(gateway, protocol, port)
        .await
        .map(|entry| entry_points_to_us(&entry, port, local_ip))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------------------------
// Tier 2: STUN
// ---------------------------------------------------------------------------------------------

async fn stun_same_port(port: u16, server: &str) -> Option<SocketAddrV4> {
    let socket = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .ok()?;
    stun_query(&socket, server).await
}

async fn stun_public_ip(server: &str) -> Option<Ipv4Addr> {
    let socket = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .ok()?;
    stun_query(&socket, server)
        .await
        .map(|endpoint| *endpoint.ip())
}

async fn stun_query(socket: &tokio::net::UdpSocket, server: &str) -> Option<SocketAddrV4> {
    let mut addrs = tokio::net::lookup_host(server).await.ok()?;
    let target = addrs.find(|addr| addr.is_ipv4())?;
    socket.send_to(&build_stun_binding_request(), target).await.ok()?;
    let mut buffer = [0u8; 512];
    let (n, _) = tokio::time::timeout(
        Duration::from_millis(1500),
        socket.recv_from(&mut buffer),
    )
    .await
    .ok()?
    .ok()?;
    parse_stun_mapped_endpoint(&buffer[..n])
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_prioritise_inbound_then_lan_then_stun() {
        let wan = SocketAddrV4::new(Ipv4Addr::new(203, 211, 5, 7), 53319);
        let tunnel = SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 44321);
        let lan = [
            Ipv4Addr::new(192, 168, 5, 10),
            Ipv4Addr::new(100, 101, 102, 103),
        ];
        let stun = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 53319);
        let candidates = assemble_candidates(&[tunnel, wan], &lan, Some(stun), 53319, 3);
        assert_eq!(candidates.len(), 3);
        assert_eq!(candidates[0], tunnel);
        assert_eq!(candidates[1], wan);
        assert_eq!(candidates[2], SocketAddrV4::new(lan[0], 53319));

        // Without an inbound path, LAN stays first and STUN fills the last slot.
        let candidates = assemble_candidates(&[], &lan, Some(stun), 53319, 3);
        assert_eq!(candidates[0], SocketAddrV4::new(lan[0], 53319));
        assert_eq!(candidates[1], SocketAddrV4::new(lan[1], 53319));
        assert_eq!(candidates[2], stun);
    }

    #[test]
    fn candidates_are_deduplicated() {
        let same = SocketAddrV4::new(Ipv4Addr::new(192, 168, 5, 10), 53319);
        let candidates = assemble_candidates(
            &[same],
            &[Ipv4Addr::new(192, 168, 5, 10)],
            Some(same),
            53319,
            3,
        );
        assert_eq!(candidates, vec![same]);
    }

    #[test]
    fn nat_options_default_is_disabled() {
        let options = NatOptions::default();
        assert!(!options.enable);
        assert!(options.advertise_ips.is_empty());
        assert!(!options.enable_tunnel);
    }

    #[test]
    fn production_options_enable_the_native_tunnel_by_default() {
        let options = NatOptions::from_env(Vec::new());
        assert!(options.enable);
        assert!(options.enable_tunnel);
    }

    #[test]
    fn lan_only_session_encodes_the_override_endpoints() {
        let session = NatSession::lan_only(53319, &[Ipv4Addr::LOCALHOST]);
        assert_eq!(
            session.outcome().candidates,
            vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, 53319)]
        );
        assert!(session.outcome().warnings.is_empty());
    }

}
