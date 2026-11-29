# SuperCopy Native P2P LAN TCP Frame Format (`v1`)

> Zero-overhead, little-endian binary framing over raw `std::net::TcpStream` (`src/net_transfer/protocol.rs`).  
> Eliminates HTTP header bloat, handles arbitrary TCP packet coalescing/fragmentation via `read_exact`, supports files > 4 GiB, `.scpart` resume offsets, and on-the-fly CNG SHA-256 verification.

---

## 1. Fixed 16-Byte `PacketHeader` Layout

Every frame on both **Control** and **Data Worker** TCP streams begins with an exact **16-byte** header in **Little-Endian** byte order:

```text
 0                   1                   2                   3
 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|      magic[0] (0x53 'S')      |      magic[1] (0x43 'C')      | ... (bytes 0..1)
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
| version (0x01)| msg_type (u8) |         reserved / file_id    | ... (bytes 2..3)
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                   file_id (u32, Little-Endian)                |     (bytes 4..7)
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                                                               |
|                 payload_len (u64, Little-Endian)              |     (bytes 8..15)
|                                                               |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
|                  Payload (payload_len bytes)                  |
+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+-+
```

### Byte Offsets Table

| Offset | Size (Bytes) | Field | Encoding / Value | Notes |
| :---: | :---: | :--- | :--- | :--- |
| `0..2` | `2` | `magic` | `[0x53, 0x43]` (`"SC"`) | Invalid magic immediately aborts connection |
| `2` | `1` | `version` | `u8` = `0x01` | Protocol major version (`1`) |
| `3` | `1` | `msg_type` | `u8` (`MsgType` enum) | Frame opcode (`0x01`..=`0x08`) |
| `4..8` | `4` | `file_id` | `u32` (Little-Endian) | `0` for control frames; `>= 1` for file worker frames |
| `8..16` | `8` | `payload_len` | `u64` (Little-Endian) | Exact payload byte count following this 16-byte header |

---

## 2. Message Types (`MsgType`)

| Opcode | Variant | Stream | `file_id` | Payload Format |
| :---: | :--- | :--- | :---: | :--- |
| `0x01` | `HelloHandshake` | Control & Workers | `0` (or worker ID) | UTF-8 JSON `{ "sessionToken": "...", "workerId": u32 }` |
| `0x02` | `ManifestOffer` | Control (Sender → Receiver) | `0` | UTF-8 JSON manifest (files, dirs, sizes, mtimes, 4-digit PIN, session token, peer name) |
| `0x03` | `ManifestAccept` | Control (Receiver → Sender) | `0` | UTF-8 JSON `{ "sessionToken": "...", "offsets": [ { "fileId": u32, "offset": u64 }, ... ] }` |
| `0x04` | `ManifestReject` | Control (Receiver → Sender) | `0` | Empty (`0` bytes) or UTF-8 reason string |
| `0x05` | `FileSeekStart` | Worker (Sender → Receiver) | `file_id` | `8` bytes `u64` Little-Endian byte `offset` to seek `.scpart` before streaming |
| `0x06` | `FileDataChunk` | Worker (Sender → Receiver) | `file_id` | Raw binary file bytes (`64 KiB`–`256 KiB` typical; **streamed directly, zero heap alloc**) |
| `0x07` | `FileVerifyEnd` | Worker (Sender → Receiver) | `file_id` | `32` bytes raw SHA-256 digest computed from offset `0..file_size` |
| `0x08` | `FileVerifyAck` | Worker (Receiver → Sender) | `file_id` | `1` byte status (`0x01` = SHA-256 matched & `.scpart` finalized, `0x00` = mismatch/error) |

---

## 3. Session Lifecycle & Parallel Multi-Stream Flow

```mermaid
sequenceDiagram
    participant S as Sender (4–8 Workers)
    participant R as Receiver (Listener :53318..53350)

    Note over S,R: UDP Multicast 224.0.0.167:53318 or Manual IP:Port
    S->>R: TCP Control Connect
    S->>R: 0x01 HelloHandshake (session_token, worker_id=0)
    S->>R: 0x02 ManifestOffer (files[], dirs[], PIN, host, token)
    Note over R: Auto-accept if Trusted PC, else UI displays PIN (Accept/Decline/Trust)
    R->>S: 0x03 ManifestAccept (resume offsets[] from existing .scpart files)

    par Parallel TCP Worker Connections (Streams 1..N)
        S->>R: 0x01 HelloHandshake (session_token, worker_id=k)
        loop For each queued file assigned to worker k
            S->>R: 0x05 FileSeekStart (file_id, offset)
            loop File chunks (offset .. size)
                S->>R: 0x06 FileDataChunk (raw bytes, streamed with 64 KiB fixed buffer)
                Note over S,R: On-the-fly CNG BCrypt SHA-256 hashing
            end
            S->>R: 0x07 FileVerifyEnd (32-byte raw SHA-256)
            Note over R: Flush BufWriter -> Verify SHA-256 -> AV-retry rename(.scpart, final) + SetFileTime
            R->>S: 0x08 FileVerifyAck (0x01 = OK, 0x00 = Mismatch)
        end
    end
```

---

## 4. Payload Details & Resumable Semantics

### 4.1 `ManifestOffer` JSON Schema (`0x02`)
Control frames cap JSON payloads at `16 MiB` (`MAX_CONTROL_PAYLOAD_BYTES`) to prevent unbounded allocations from malformed peers:
```json
{
  "sessionToken": "a1b2c3d4e5f6...",
  "senderName": "DESKTOP-WORK",
  "senderPort": 53318,
  "pin": "4829",
  "totalBytes": 1073741824,
  "dirs": ["photos/2026"],
  "files": [
    {
      "id": 1,
      "relPath": "photos/2026/IMG_0001.HEIC",
      "size": 4194304,
      "mtimeNs": 1795298000000000000
    }
  ]
}
```

### 4.2 Zero-Allocation `FileDataChunk` (`0x06`) Streaming Rule
1. When `PacketHeader.msg_type == 0x06`, **do NOT allocate `vec![0u8; payload_len]` on the heap**.
2. Read `payload_len` bytes in bounded slices (`<= 65,536` bytes) using a fixed stack/reusable `[u8; 65536]` buffer, writing sequentially into `BufWriter<File>` (`<target>.scpart`) and updating `CngSha256` in a single pass.
3. Resumable Verification: If `FileSeekStart` specifies `offset > 0` (matching `<target>.scpart` length), the receiver hashes the existing `0..offset` prefix of `<target>.scpart` first (or resumes checksum stream), appends `offset..size` chunks, and checks the complete `0..size` SHA-256 digest against `FileVerifyEnd`.

### 4.3 Security & Resilience Rules
- **Path Traversal Guard (`sanitize_relative_path`)**: All `dirs` and `files[].relPath` values are rejected if they contain `\0`, `..`, Windows drive prefixes (`C:`), UNC prefixes (`\\`), leading `/` or `\`, or reserved DOS device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`).
- **AV-Safe Rename Backoff**: Final `rename(<name>.scpart -> <name>)` and `SetFileTime` retry up to 5 times (`10ms, 25ms, 50ms, 100ms, 250ms`) on `ERROR_SHARING_VIOLATION` / `PermissionDenied` caused by Windows Defender Real-Time Protection scanning the closed `.scpart` file.
- **Discovery Beacon (UDP `224.0.0.167:53318`)**:
  JSON beacon bounded `< 1 KiB`:
  ```json
  { "scLan": 1, "instanceId": "...", "host": "DESKTOP-WORK", "ip": "192.168.1.42", "port": 53318 }
  ```
