# SuperCopy — Feature Specification & FastCopy Parity Reference

This document provides a comprehensive breakdown of FastCopy (ver5.12.0) feature parity, UI structure, transfer modes, job management, scheduler integration, and system options incorporated into SuperCopy.

---

## 1. User Interface Structure & Layout

Based on FastCopy's native UI hierarchy (as referenced in system screenshots), the interface is organized into distinct functional zones:

```
+-------------------------------------------------------------------------+
| [Icon] FastCopy / SuperCopy                     [-] [O] [X] (Elevate)   |
+-------------------------------------------------------------------------+
| File   JobMng   Option   Help                                           |
+-------------------------------------------------------------------------+
| [Source]   | Path multi-line input box (drop target)          | [^] [v] |
| [DestDir]  | Destination directory combobox with MRU dropdown | [Browse]|
+-------------------------------------------------------------------------+
| [ Mode Dropdown: Diff (Size/Date)                  [v] ]                |
| [ ] ACL    [ ] AltStream                                                |
| Include: [                                                            ] |
| Exclude: [                                                            ] |
+-------------------------------------------------------------------------+
| Main Log / File Status Virtualized Grid                                 |
| (Name, Size, State, Progress, Speed, Remaining Time)                    |
|                                                                         |
+-------------------------------------------------------------------------+
| [File Progress Bar: ===================== 75%                          ] |
| [Total Progress Bar: ================================== 92%            ] |
| Status: Copying (142.5 MB/s) - 2.1 GB / 2.3 GB                          |
| [Listing]  [Execute / Copy]  [Pause]  [Cancel]                          |
+-------------------------------------------------------------------------+
```

### 1.1 Top Controls
- **Source Selection**:
  - `[Source]` button launches folder/file picker dialog.
  - Multi-line text field allows specifying multiple paths (separated by semicolons or newlines).
  - Drag-and-drop (`WM_DROPFILES` / OLE) directly populates source paths.
- **Destination Selection**:
  - `[DestDir]` button launches folder picker dialog.
  - Editable combobox with Most-Recently-Used (MRU) destination history.
  - Trailing backslash convention:
    - With trailing `\` (`D:\Backup\`): copies inside target directory.
    - Without trailing `\` (`D:\Backup`): copies as target directory.

### 1.2 Menus Breakdown

#### `File` Menu
- **Launch New SuperCopy**: Opens a new independent instance of the application.
- **Log Settings**: Opens log file location, auto-rotation, and CSV logging settings.
- **Save Init Pos/Size**: Remembers current window dimensions and screen coordinates.
- **Always on Top**: Toggles topmost window attribute (`HWND_TOPMOST`).
- **Exit**: Closes the application.

#### `JobMng` Menu
- **Job Register/Modify & Delete**:
  - Opens Job Management dialog.
  - Register active paths, transfer mode, and filters as a named job (e.g., `DailyBackup`).
  - Modify existing saved jobs.
  - Delete obsolete jobs.
- **Task Scheduler Integration**:
  - Registers Windows Scheduled Tasks (`schtasks.exe`) targeting the selected job.
  - The Job Manager also lists and removes the registered `SuperCopy_*` tasks in its Scheduled
    Tasks section; `JobMng > Scheduler` opens that dialog.

#### `Option` Menu
- **Main Settings**: Opens the tabbed Settings dialog (Workers, Buffer size, I/O limits, Network timeouts).
- **Post-Process**: Configures post-transfer automation (Normal, Standby, Hibernate, Shutdown).
- **Theme**: Switches between Light Mode, Dark Mode, and System Default.
- **Auto-Clamping**: Automatically clamps out-of-range numerical input to maximum valid values.
- **Swap Source/Dest**: Inverts source and destination paths.

#### `Help` Menu
- **Check Update**: Checks online GitHub repository / update server for latest version.
- **Documentation**: Opens local or web documentation.
- **About SuperCopy**: Displays version, build date, static runtime status, and license.

---

## 2. Transfer Modes Specification

SuperCopy implements the 12 core transfer modes from FastCopy:

| Mode | Name | Logic & Behavior |
|---|---|---|
| 1 | **Diff (No overwrite)** | Copies files only if they do not exist in the destination. Never overwrites existing destination files. |
| 2 | **Diff (Size/Date)** | Copies files if they do not exist in destination, or if file size or last-modified timestamp differs. Default mode. |
| 3 | **Diff (Newer)** | Copies files if they do not exist in destination, or if source last-modified timestamp is newer than destination. |
| 4 | **Copy (Overwrite)** | Always copies all files, overwriting any existing destination files unconditionally. |
| 5 | **Exist (Size/Date)** | Only copies if file already exists in destination AND size/date differs. Never copies files that are absent from destination. |
| 6 | **Exist (Newer)** | Only copies if file already exists in destination AND source timestamp is newer. |
| 7 | **Sync (Size/Date)** | Performs `Diff (Size/Date)` AND deletes any files or folders from destination that do not exist in source. |
| 8 | **Sync (Newer)** | Performs `Diff (Newer)` AND deletes any files or folders from destination that do not exist in source. |
| 9 | **Move (Overwrite)** | Moves files to destination, overwriting existing files, and deletes source files upon successful verification. |
| 10 | **Move (No overwrite)** | Moves files to destination only if they do not exist at destination, deleting transferred source files. |
| 11 | **Delete all** | Recursively deletes all files and directories specified in Source. Destination field is disabled. |
| 12 | **Verify** | Computes cryptographic checksums (SHA-256) of files in source and destination to confirm data integrity without altering files. |

### 2.1 Serverless share code (`分享碼` / `COPY-…`)

The LAN page can hand a one-line `COPY-…` code to a peer. The code embeds the transport mode and
up to three `IPv4:port` endpoints, protected by a CRC-8 checksum. No account or server is involved:
the receiver races all endpoints in parallel and keeps the connection until the sender closes it.

- **LAN / VPN**: the code always contains the physical LAN and VPN-mesh addresses
  (Radmin `26/8`, Hamachi `25/8`, Tailscale/ZeroTier `100.64/10`), so discovering the peer over
  multicast is not required — a code works even when the two PCs are on different subnets.
- **Internet (WAN)**: the session listens on the **fixed share-code port** configured in
  Settings › LAN (default `53319`), so a router forward created once stays valid. The app opens that
  port automatically — NAT-PMP and PCP first (UDP gateway control on `5351`), then UPnP — and
  verifies the result (UPnP `GetSpecificPortMappingEntry`; NAT-PMP/PCP responses are authoritative).
  A mapping is refreshed before its lease expires and removed when sharing stops. WAN sessions
  always use TCP. If the router assigns a different external port, the code's WAN endpoint carries
  that external port while the LAN/VPN endpoints keep the internal one.
- **Why a remote PC cannot be told to open a port**: a NAT only opens a port from its own LAN side
  (UPnP / NAT-PMP / PCP) or by a manual forward; unsolicited internet packets to a closed port are
  dropped and no router accepts remote instructions to open one. The **receiving** PC never needs an
  open port in this model — it connects outbound to the host.
- **When a router cannot be opened automatically** the share dialog shows the exact
  `TCP <port> → <local-ip>:<port>` forward to create; the Windows Firewall "Fix" action authorizes
  both the LAN port and the share-code port. If the router's own WAN address is private or CGNAT is
  detected, direct WAN transfer is impossible and the dialog says so: use a VPN mesh or the same LAN.
- **Persistence & honesty**: the host may open the code before adding files; the peer connects,
  waits ("已連線，等待對方加入檔案…"), and receives the batch once it is queued. Every receive
  attempt, retry and failure is reported with the endpoints that were tried, and an invalid code is
  rejected in the dialog instead of starting a session.
- **Single Full-Duplex Multiplexed Stream (default `lanTransportMode = "duplex"`)**: both P2P WAN
  (`Share Code v3` with AES-256-GCM E2EE) and P2P LAN negotiate `"duplex":1` during handshake and
  multiplex control, bidirectional file transfers, and Clipboard Portal over **one** full-duplex TCP
  socket (`TcpStream::try_clone()` Tx/Rx split). Both PCs can send and receive files simultaneously
  without opening secondary sockets, while older SuperCopy peers automatically fall back to legacy
  multi-stream TCP / `SCW2` or RUDP. See [p2p-streaming-protocol.md](p2p-streaming-protocol.md) for
  the complete wire specification.
- **Mobile Hotspot Easy Password & Wi-Fi Join QR**: Windows Mobile Hotspot generates a typeable
  8-character unambiguous lowercase alphanumeric password (excluding `0/O/1/l/I`, ~40 bits entropy)
  or uses the user's custom 8–63 char ASCII passphrase (`hotspotCustomPassword`), displays a
  standard `WIFI:T:WPA;S:<ssid>;P:<pass>;;` QR code for one-scan phone joining, and automatically
  exposes Quick Share, LocalSend v2, and iPhone Web Drop on the hotspot subnet (`192.168.137.1`).
- **Cross-Platform Mobile Sharing (Android Quick Share, LocalSend v2 & iPhone Share Sheet Bridge)**:
  - **Android Quick Share (Bidirectional)**: Clean-room mDNS (`_FC9F5ED42C8A._tcp.local.`), Win10+
    BLE `0xFE2C` fast-initiation wake, compact Protobuf framing, and UKEY2 P-256 ECDH + AES-256-GCM/CBC
    + HMAC-SHA256 via Windows CNG with 4-digit PIN verification.
  - **LocalSend v2 (Bidirectional — iPhone / iPad / Mac / Android / Linux)**: UDP multicast
    (`224.0.0.167:53317`) + same-port auto-detected self-signed Schannel HTTPS / HTTP `/api/localsend/v2/*`.
  - **Zero-Install iPhone / iPad Share Sheet Bridge**: Token-protected `/api/airdrop-bridge/upload`
    and `/airdrop-setup` Apple Shortcuts guide for one-tap native iOS Share Sheet uploads.
  - **Safe Receive Policy**: Defaults to a Fluent confirmation dialog (with optional "Remember this
    device"), supports an opt-in **Quick Save** toggle (`mobileShareQuickSave`), and never overwrites
    existing files (atomic `.sc_part` staging + unique auto-rename). Native Apple AWDL is intentionally
    excluded because it requires hardware-specific UMDF/WinUSB Wi-Fi chipset drivers.

---

## 3. Filters & Advanced Attributes

- **`[x] ACL` (Access Control Lists)**:
  - Preserves Windows security descriptors (DACLs, owner, group) using `BACKUP_SECURITY_INFORMATION`.
- **`[x] AltStream` (Alternate Data Streams)**:
  - Copies NTFS alternate data streams (e.g. `Zone.Identifier` download origins).
- **Include Filter**:
  - Wildcard (`*.docx;*.xlsx;*.pdf`), regex (`re:<pattern>`), or category (`cat:images`, `cat:videos`, `cat:audio`, `cat:documents`, `cat:archives`, `cat:code`) filter for matching files.
- **Exclude Filter**:
  - Wildcard, regex (`re:<pattern>`), or category (`cat:<category>`) filter to omit paths (e.g. `*.tmp;thumbs.db;.git\*;re:_draft\.pdf$`).
- **Sparse File Preservation & Advanced Copy Engines**:
  - NTFS/ReFS sparse files preserve allocated extents (`FSCTL_QUERY_ALLOCATED_RANGES` + `FSCTL_SET_SPARSE`) without inflating holes.
  - Engine options also support chunked AES-256-GCM destination encryption (`encrypt_passphrase`), rolling rsync-style delta block copy (`enable_delta_copy`), and time-of-day bandwidth schedules (`bandwidth_schedule`).
- **Pre-Transfer Preflight & Destructive Safety**:
  - Automatic post-scan preflight blocks FAT32 >4 GiB overflows, NT >32,767 UTF-16 paths, illegal Windows filenames, and case collisions, and warns before SMART-failing targets or OneDrive online-only file hydration.
  - Interactive conflict resolution (`ConflictPolicy::Ask`) presents source vs. destination size and timestamp comparison with an "Apply to all remaining conflicts" option.
  - Delete, Sync, and Move confirmations default keyboard focus to **Cancel**, display post-scan item counts and byte totals, offer a Windows **Recycle Bin** option for local deletions (enabled by default), and require explicit per-job `allow_sync_delete` opt-in for unattended scheduled Sync deletions.
  - GUI transfers write a crash-safe resume journal (`active_resume.journal`), auto-pause/resume on UNC/remote network drop, offer UAC elevation on sharing/access-denied failures, and expose **Pack SFX**, **Pack ISO**, and **WebDAV Loopback Mount** under Tools.

---

## 4. Progress Indicators & Stepper Controls

- **Dual Progress Bar**:
  - **Current File Progress**: Displays streaming progress for the file currently in flight.
  - **Total Progress**: Displays overall transfer percentage across all items and bytes.
  - **Metrics Display**: Current speed (MB/s), elapsed time, estimated remaining time, and file count.
- **Workers Stepper Control (`[-] [ N ] [+]`)**:
  - Click decrements/increments thread count (0 = Auto).
  - Mouse long-press auto-repeats stepping rapidly until release.
- **Numeric Text Boxes**:
  - Keyboard Arrow Up/Down adjusts value by 1.
  - Mouse wheel over control steps value.
  - Out-of-bounds or invalid input (e.g. `0000000`, `9999999`) automatically clamps to allowable `max_value`.

---

## 5. Remote Storage & Protocols

The site manager (`File > Remote Site Manager`) handles every protocol below; sites are persisted in
`%APPDATA%\SuperCopy\sites.json` with per-site advanced options (timeouts, keepalive, TLS range,
charset, buffer size). SFTP and WebDAV are Pro features checked at connect/transfer time (their
fields remain editable without a licence); FTP/FTPS and NFSv3 are free.

- **Windows Native NFS (UNC)**:
  - Supports UNC paths (`\\server\nfs_share\...`) and local mounted drives.
  - Long path support via `\\?\UNC\` prefix up to 32,767 characters.
- **Native NFSv3 (`nfs://`)**:
  - ONC RPC v2 over TCP, MOUNTv3 plus NFSv3 LOOKUP/GETATTR/READ/WRITE/CREATE/MKDIR/REMOVE/RMDIR/
    RENAME/READDIRPLUS, `AUTH_UNIX`/`AUTH_NULL`.
  - URL form: `nfs://host[:port]/export/path?mountport=&uid=&gid=`; the first path component is the
    export unless `?export=` overrides it. Default ports 2049 (NFS) and 2048/20048 (MOUNT via the
    portmapper). Writes are `FILE_SYNC`.
- **FTP / FTPS (Explicit & Implicit TLS)**:
  - RFC 959 File Transfer Protocol.
  - RFC 4217 FTPS (TLS/SSL encryption via Windows SChannel).
  - Passive mode (`PASV`/`EPSV`) and Active mode (`PORT`/`EPRT`).
  - Binary transfer (`TYPE I`), file resume (`REST`), timestamp preservation (`MDTM`), UTF-8 paths
    (`OPTS UTF8 ON`).
- **SFTP (SSH2, protocol v3)**:
  - SSH2 transport with host-key verification: on first contact the UI shows the host, key type and
    `SHA256:` fingerprint and offers Trust & Save / Trust Once / Abort (the WinSCP-style
    first-connection prompt). The per-site policy is Ask (default), Accept-new or Strict; keys are
    stored in `%LOCALAPPDATA%\SuperCopy\known_hosts` (optional `SUPERCOPY_SFTP_KNOWN_HOSTS`
    override), password authentication, remote browsing, and streaming upload/download with
    progress, pause and cancel.
- **WebDAV / WebDAVS**:
  - Native WinHTTP client: PROPFIND listing plus GET/PUT/MKCOL/DELETE/MOVE; HTTP basic auth over TLS
    for WebDAVS.

**Scoped Windows system sounds**: when the user enables `play_sounds` in Settings, SuperCopy plays
standard Windows system tones (`MessageBeep` for warning, error, and transfer-completion notifications)
on transfer notifications and Warning/Error/destructive confirmation dialogs; routine informational
dialogs stay silent (`AGENTS.md` invariant #3). Optional completion actions (notify / sleep /
shutdown), the post-command hook and the WebHook URL cover automation.

---

## 6. Packaging & Deployment

- **Native Fluent installer (`src/bin/setup.rs` → `dist\SuperCopySetup.exe`)**: the packaged
  installer used by `build.ps1`. Per-user, `asInvoker`; installs into
  `%LOCALAPPDATA%\Programs\SuperCopy`, writes the small embedded `SuperCopyUninstall.exe`
  (`src/bin/uninstaller.rs` → `dist\SuperCopyUninstall.exe`), registers the per-user uninstall
  entry, and — when it runs elevated — adds the program-agnostic firewall port rules and normalises
  the install directory owner. Failures are classified (protected location / user-location denial /
  transient lock / low integrity) and logged to `%TEMP%\SuperCopySetup.log` (rotated at 1 MiB).
- **Inno Setup Installer (`installer/SuperCopy.iss`)**: retained design reference only; `build.ps1`
  does not build it.
- **CLI Self-Installation**:
  - `supercopy.exe --install`: Copies executable to `%LOCALAPPDATA%\Programs\SuperCopy`, registers shell context menus, and creates shortcuts.
  - `supercopy.exe --uninstall`: Cleanly deregisters shell context menus, deletes shortcuts, and cleans up settings.
  - `supercopy.exe --self-check`: Writes an environment report (OS build, elevation, UAC policy,
    Smart App Control / WDAC state, install-directory ACL and writability, firewall verdict, LAN
    addresses) to `%TEMP%\SuperCopySelfCheck-<timestamp>.txt`.
  - `supercopy.exe --check-firewall [--port N]`: prints the firewall verdict and rule dump, defaulting
    to the configured `lanTcpPort`; the text is always persisted to a log file first.

## 7. Known limitations

These are deliberate, documented limits — not silently ignored switches. The UI states them where a
user can hit them (the related Settings controls are disabled with a translated reason).

- **FTP/FTPS minimum TLS version.** The unified `SCH_CREDENTIALS` (v5) Schannel path rejects
  `TLS_PARAMETERS` for this acquisition (`SEC_E_UNSUPPORTED_FUNCTION`), so the client falls back to
  `SCHANNEL_CRED` v4 where `grbitProtocol` enforces the version range. Capping the *maximum* at
  TLS 1.2 works; a *minimum* of 1.2 with a maximum of 1.3 cannot be enforced below 1.3. TLS
  verification itself is on by default; accepting an untrusted certificate is an explicit per-site
  opt-out.
- **SFTP host-key trust is explicit.** The default policy (*Advanced → Connection → SSH Host Key*)
  is **Ask**: an unknown host key is never trusted silently, the user sees the SHA-256 fingerprint
  and must choose Trust & Save, Trust Once or Abort. Accept-new stores a new key without asking;
  Strict refuses any key missing from `known_hosts`. A **changed** key is always a hard failure
  naming both fingerprints (possible man-in-the-middle) — SuperCopy never overwrites an existing
  entry. Headless `/job=` runs have no prompt, so a scheduled job against a new host must set
  Accept-new or pre-populate `known_hosts`; the error message says so.
- **NFSv3 transport scope.** The native client is TCP-only, uses `AUTH_UNIX`/`AUTH_NULL`, and
  defaults UID/GID to 0 (override with `SUPERCOPY_NFS_UID`/`SUPERCOPY_NFS_GID` or the `?uid=&gid=`
  URL query). Writes are `FILE_SYNC`. Windows UNC paths still use the OS redirector, not this
  client.
- **Explorer default drag & drop / Windows 11 compact menu.** A registry-only integration cannot
  take over Explorer's default drop handling (that needs the shell-extension DLL's `IDropTarget`),
  and unpackaged registry verbs cannot join the Windows 11 compact menu. The install report says
  so and the "Hook default D&D" checkbox is disabled with that reason; `shell_no_top_win11`
  controls the classic menu's top level, which is the level this build can place entries on.

Per-field settings/CLI evidence (zero unexplained rows) lives in
[`settings-inert-inventory.md`](settings-inert-inventory.md).
