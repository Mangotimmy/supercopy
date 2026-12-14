# SuperCopy P2P Data Streaming Architecture (Single Full-Duplex Multiplexed Stream)

This document specifies the **true single full-duplex data streaming protocol** used by SuperCopy for both **P2P WAN** (`Share Code v3`) and **P2P LAN** transfers.

---

## 1. Overview & Transport Modes

SuperCopy defaults to **Single Full-Duplex Stream** (`lan_transport_mode = "duplex"`), replacing the legacy half-duplex / multi-socket (`SCW2` + control) model while remaining backward-compatible with older SuperCopy builds.

| Setting Value (`lanTransportMode`) | UI Label | Wire Architecture | Notes |
|---|---|---|---|
| `"duplex"` *(Default)* | Single Full-Duplex Stream | **1 TCP socket** split into concurrent Tx/Rx via `TcpStream::try_clone()` with 18-byte `MuxFrame` multiplexing | Full symmetric P2P: **both PCs** can send & receive files simultaneously + sync clipboard over the same connection. |
| `"auto"` | Smart Auto (UDP RUDP) | UDP RUDP preferred on LAN with automatic TCP fallback; legacy `v3` multi-stream on WAN | Kept selectable for users on high-loss Wi-Fi or testing legacy RUDP. |
| `"udp"` | UDP High-Speed (RUDP) | Custom SACK sliding-window RUDP (`SU`/`SA` datagrams) | LAN-only high-throughput UDP mode. |
| `"tcp"` | TCP Multi-Stream | Legacy `4..=16` parallel TCP worker sockets (`ManifestOffer` + `HelloHandshake`, or `SCW2` on WAN) | Legacy multi-socket mode; also used automatically as fallback when connecting to older SuperCopy peers. |

---

## 2. Capability Negotiation & Backward Compatibility

Both WAN and LAN negotiate full-duplex support during the initial handshake without changing any existing Share Code format or port bindings:

### 2.1 P2P WAN (`Share Code v3`, AES-256-GCM E2EE)
1. Peer dials Host (or Cloudflare Quick Tunnel / Bore relay) and completes the mutual HMAC-SHA256 authentication handshake (`SCW3` magic, `wan_crypto.rs`).
2. Both sides exchange an encrypted `V3PeerHello` control frame (`HELLO:{...}`):
   ```json
   {"hostname":"DESKTOP-A","transport_mode":"duplex","relay_mode":"v3","duplex":1}
   ```
3. **Upgrade**: When both sides advertise `"duplex":1` and local mode is `"duplex"`, `EncryptedFrameCodec::into_split()` splits the single `TcpStream` into independent `EncryptedFrameWriter` and `EncryptedFrameReader` halves and enters `duplex_session::run_duplex_session(...)`.
4. **Fallback**: If either peer is an older build (`"duplex":0` or absent) or local mode is not `"duplex"`, the session transparently falls back to `serve_v3_encrypted_peer_inner` / `receive_v3_encrypted_stream` (`SCW2` multi-stream dual-lane).

### 2.2 P2P LAN (`engine.rs`, Plain TCP)
1. Initiator connects a single TCP socket to the target peer's LAN listener port (`53318..=53350`) and sends a `PacketHeader` with `MsgType::DuplexStreamOpen (0x0F)` followed by `DuplexStreamHello` JSON:
   ```json
   {"session_token":"dpx-...","hostname":"DESKTOP-A","pin":"1234","duplex":1,"transport_mode":"duplex"}
   ```
2. A duplex-capable peer replies with `MsgType::DuplexStreamReady (0x10)` and its own `DuplexStreamHello` (`"duplex":1`), then both sides enter `duplex_session::run_duplex_session(..., DuplexTransport::Plain, ...)`.
3. **Fallback**: If an older SuperCopy peer closes the connection or does not return `DuplexStreamReady`, the initiator seamlessly falls back to legacy `run_outgoing_transfer` (`MsgType::ManifestOffer`).
4. **Receive Confirmation**: Incoming batches on a LAN duplex stream still enforce `lan_receive_confirm` (`"ask"`, `"trusted"`, `"auto"`) and `trusted_peers.json` before writing any file.

---

## 3. Split Full-Duplex Cryptography (`wan_crypto.rs`)

Because TCP is inherently full-duplex, a single socket can saturate both upload and download directions simultaneously only when Tx and Rx do not share a mutex or mutable codec borrow:

- `EncryptedFrameCodec::into_split()` splits the codec into:
  - `EncryptedFrameWriter`: owns the Tx `BCRYPT_KEY_HANDLE` (CNG AES-256-GCM), `tx_dir`, and `tx_seq: u64` (strictly monotonic per direction).
  - `EncryptedFrameReader`: owns an independent Rx `BCRYPT_KEY_HANDLE`, `rx_dir`, and `rx_seq: u64` (replay-checked).
- All multiplexed duplex payloads on WAN are carried inside `EncryptedFrameKind::DuplexMux (0x05)` with full AEAD authentication over `(frame_kind || seq || length || ciphertext)`.
- Because Host→Peer and Peer→Host use distinct directional nonce prefixes (`FrameDirection::HostToPeer` vs `FrameDirection::PeerToHost`) and independent sequence counters, concurrent bidirectional encryption is nonce-safe and lock-free.

---

## 4. Multiplexed Wire Framing (`duplex_session.rs`)

### 4.1 18-Byte `MuxFrame` Envelope

Every frame on the single full-duplex stream (encrypted inside `EncryptedFrameKind::DuplexMux` on WAN, or prefixed with `[u32 BE total_len]` on LAN) carries an 18-byte header:

```text
Offset  Size  Field      Description
------  ----  ---------  ------------------------------------------------------
0       1     channel    0x01 = CH_CTRL, 0x02 = CH_CLIP, 0x03 = CH_DATA
1       1     op         Operation code (disjoint for outbound replies vs inbound data)
2       4     batch_id   Big-endian u32 (independent counter per sender direction: 1, 2, ...)
6       4     file_id    Big-endian u32 (per-file identifier within a batch)
10      8     param      Big-endian u64 (seek offset, uncompressed length, mtime, or file count)
18      N     body       Operation payload
```

### 4.2 Disjoint Operation Codes (Symmetric Bidirectional Safety)

Each endpoint runs **4 concurrent OS threads** on the same TCP socket:
1. **Writer Thread**: Drains `FairMuxSender` into `tx_stream` (`TcpStream::try_clone()`).
2. **Reader Thread**: Continuously reads frames from `rx_stream` and demultiplexes by `op`:
   - `CH_CTRL` (`OP_PING`, `OP_PONG`, `OP_CLOSE`): keepalive & clean shutdown.
   - `CH_CLIP` (`OP_CLIPBOARD`): instant bidirectional UTF-8 / lossless PNG Clipboard Portal.
   - **Outbound Reply Ops** (`OP_BATCH_ACCEPT`, `OP_BATCH_DECLINE`, `OP_BATCH_DONE_ACK`, `OP_SMALL_BATCH_ACK`, `OP_FILE_VERIFY_ACK`) → routed to the local **Outbound Worker**'s `reply_rx`.
   - **Inbound Data Ops** (`OP_BATCH_OFFER`, `OP_SMALL_BATCH`, `OP_DUP_ENTRY`, `OP_FILE_SEEK`, `OP_FILE_CHUNK`, `OP_FILE_END`, `OP_WAVE_DONE`) → routed to the local **Inbound Worker**'s `in_rx`.
3. **Outbound Worker**: Consumes `outbound_batch_rx` and streams files to the remote peer while awaiting `reply_rx` acknowledgements.
4. **Inbound Worker**: Receives offers, verifies trust/confirmation, writes `.scpart` / `SmallFileBatchReceiver`, validates SHA-256, and sends `ACK`s back through `FairMuxSender`.

Because the reply opcodes and data opcodes are strictly disjoint, **PC A → PC B** and **PC B → PC A** can transfer different batches at the exact same instant with zero deadlock or batch-ID collision.

---

## 5. Fair Priority Scheduler & Streaming Optimizations

`FairMuxSender` prevents large bulk file transfers from starving control ACKs, heartbeats, or clipboard sync:

- **Priority Queue**:
  - **High-priority queue** (`CH_CTRL`, `CH_CLIP`, and all `*_ACK` / `BATCH_ACCEPT` / `BATCH_DECLINE` control replies) is always drained first.
  - **Data queue** (`CH_DATA` file chunks & packed small-file batches) is bounded (`DATA_QUEUE_CAP = 16` frames) to provide natural backpressure without unbounded RAM growth.
- **Small-File Solid Packing**: Files `<= SMALL_FILE_THRESHOLD_BYTES` (256 KiB) are packed by `SmallFilePacker` into solid `SmallFileBatchPacket` arenas, compressed with `ntdll.dll` (`RtlCompressBuffer`), and unpacked in parallel on the receiver via `SmallFileBatchReceiver` + `DirCache`.
- **Smart-Skip Compression**: Large files stream in `128 KiB` (`DUPLEX_CHUNK_BYTES`) chunks with `NtdllCompressor::compress_smart` (64 KiB sample probe + already-compressed extension skip list).
- **Content Deduplication (`DuplicateOf`)**: `SessionDedupeTracker` detects identical files within a session and emits `OP_DUP_ENTRY`, instructing the receiver to clone locally via Win32 `CopyFileW` instead of retransmitting bytes.
- **Integrity & Resume**:
  - Large files write to `<target>.scpart` with Win32 preallocation (`preallocate_file_win32`), fast incremental skip (`GetFileAttributesExW`), and end-to-end Win32 CNG SHA-256 verification (`OP_FILE_END` → `OP_FILE_VERIFY_ACK`) before atomic rename with AV-lock backoff.
- **High-BDP Socket Tuning**: Both sides configure `TCP_NODELAY`, `SO_KEEPALIVE`, and up to `8 MiB` `SO_SNDBUF`/`SO_RCVBUF` (`configure_high_bdp_tcp_stream`), plus `AutoCloseWatchdog` (180s unconnected / 600s connected idle on WAN).

---

## 6. Key Source Files

- [wan_crypto.rs](../src/net_transfer/wan_crypto.rs) — `EncryptedFrameKind::DuplexMux`, `EncryptedFrameWriter`, `EncryptedFrameReader`, `EncryptedFrameCodec::into_split`.
- [protocol.rs](../src/net_transfer/protocol.rs) — `MsgType::DuplexStreamOpen (0x0F)`, `MsgType::DuplexStreamReady (0x10)`, `DuplexStreamHello`.
- [duplex_session.rs](../src/net_transfer/duplex_session.rs) — `run_duplex_session`, `FairMuxSender`, 4-thread symmetric streaming engine.
- [v3_session.rs](../src/net_transfer/v3_session.rs) — WAN `V3PeerHello` `"duplex":1` negotiation & legacy `SCW2` fallback.
- [share_code.rs](../src/net_transfer/share_code.rs) — WAN Host/Peer persistent session wiring & `receive_via_share_code_persistent_full`.
- [engine.rs](../src/net_transfer/engine.rs) — LAN `DuplexStreamOpen`/`DuplexStreamReady` negotiation, session reuse, and legacy fallback.
