# SSH2 / SFTP transport design (gated decision record)

**Task:** t23 — GATED DESIGN: decide the SSH2/SFTP transport approach under the no-crate
invariant.
**Status:** design decision, no product code. No source file was modified; `Cargo.toml` /
`Cargo.lock` are unchanged (only the `windows` crate, as today).
**Scope owner:** protocol-dev (SSH2/SFTP, NFSv3, TLS).
**Downstream tasks:** t30 (SSH2 transport), t31 (SFTP v3 client + engine/browser wiring),
t33 (site-manager UI), t34 (adversarial review), t29 (TLS work, unaffected).

---

## 0. Decision

> **Option (A) — a CNG-only SSH2 client written in this repo — is viable and is the
> recommendation.**
>
> * Every algorithm the required matrix names is available from Windows CNG
>   (`bcrypt.dll`) on Windows 8.1+ (P-256 KEX) and Windows 10+ (Curve25519 KEX).
> * AES-CTR is **not** a CNG chaining mode, but it is fully implementable as a keystream
>   built from AES-ECB — an SSH-level construction, not new cryptography.
> * Nothing in the required matrix needs Ed25519, and CNG cannot do Ed25519 at all. That is
>   the one hard capability gap; it is documented, detected and reported honestly, and it
>   is out of the matrix the product asked for.
> * The alternative (B) does not buy the missing algorithm support cheaply: the only
>   self-contained, statically linked, permissively licensed crate path (`ssh2` →
>   `libssh2` with the WinCNG backend) has exactly the same CNG algorithm ceiling **and** a
>   C tool-chain dependency that this build machine cannot currently satisfy (measured,
>   §8.2); the capable paths (`ssh2` + vendored OpenSSL, or `russh` + `tokio`) either add a
>   second TLS stack or a general-purpose async runtime, both against the single-exe /
>   no-runtime invariant.
>
> **Conditions recorded with the decision**
>
> 1. **Platform floor:** SFTP requires **Windows 8.1+** (raw shared-secret KDF,
>    `BCRYPT_KDF_RAW_SECRET`, is unsupported on Windows 8 and earlier per Microsoft docs,
>    §1.3). On Windows 7 SP1 the UI must say so — the rest of SuperCopy stays Win7-capable.
> 2. **No Ed25519, ever, under (A):** host keys `ssh-ed25519` and Ed25519 user keys are
>    refused with an actionable message (add an RSA/ECDSA host key to the server, or use
>    password auth). Ed25519 **is not in the required matrix** (§1.1).
> 3. Curve25519 KEX is **opportunistic**: CNG named curves are Windows 10+, so on 8.1 the
>    client negotiates `ecdh-sha2-nistp256` and on 10+ prefers `curve25519-sha256`.
> 4. If a customer later requires Win7 SFTP or Ed25519, revisit (B) with the exact data in
>    §8 — the decision can be reversed cheaply: the transport sits behind one module boundary
>    (§6) and everything that is not CNG-specific (§3 host keys, §4 options/keepalive, §5
>    SFTP) is reused unchanged by any crate.

Option (C) — shelling out to the system `ssh.exe` — remains **rejected**: it breaks
one-exe/no-runtime and adds an external process, a config surface and a prompt channel we
do not control.

---

## 1. Algorithm matrix achievable with Windows CNG only

### 1.1 The required matrix (from the task) and the verdict

| SSH algorithm | Family | Needed by | CNG primitive | Verdict |
|---|---|---|---|---|
| `ecdh-sha2-nistp256` | KEX | required | `BCRYPT_ECDH_P256_ALGORITHM` (or generic `ECDH` + curve `nistP256`) + `BCryptSecretAgreement` + `BCryptDeriveKey("TRUNCATE")` | **Supported** (Win 8.1+) |
| `curve25519-sha256` | KEX | required (either/or) | generic `BCRYPT_ECDH_ALGORITHM` + `BCRYPT_ECC_CURVE_NAME = "curve25519"` | **Supported on Windows 10+** (named curves are Win10) |
| `aes256-gcm@openssh.com` | cipher | required (either/or) | `BCRYPT_AES_ALGORITHM` + `BCRYPT_CHAIN_MODE_GCM` + `BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO` | **Supported** (Vista SP1+ ⇒ Win7 SP1 ok) |
| `aes128-ctr` | cipher | required (either/or) | **no CTR chaining mode**; build the keystream with AES-ECB (`BCRYPT_CHAIN_MODE_ECB`, multi-block, no padding) + 128-bit counter | **Supported by construction** (§2.4) |
| `hmac-sha2-256` | MAC | required with CTR | `BCRYPT_SHA256_ALGORITHM` + `BCRYPT_ALG_HANDLE_HMAC_FLAG` + `BCryptCreateHash` | **Supported** |
| `rsa-sha2-256` (host key `ssh-rsa`) | host key sig | required | `BCRYPT_RSA_ALGORITHM`, `BCryptVerifySignature`, `BCRYPT_PAD_PKCS1` + SHA-256 padding info | **Supported** |
| `ecdsa-sha2-nistp256` | host key sig | required | `BCRYPT_ECDSA_P256_ALGORITHM`, `BCryptVerifySignature` (raw `r‖s` blob) | **Supported** |
| `password` userauth | userauth | required | none (protocol) | **Supported** |
| `publickey` userauth (RSA / ECDSA-P256 keys) | userauth | required | `BCryptSignHash` (RSA PKCS#1 v1.5 + SHA-256; ECDSA-P256) or `NCryptImportKey`/`NCryptSignHash` for PKCS#8 | **Supported** for RSA and ECDSA-P256 keys; unencrypted OpenSSH/PEM/PKCS#8 keys, encrypted PKCS#8 optional (§2.9) |

Everything else the transport needs is also native: `BCRYPT_SHA256_ALGORITHM` for the
exchange hash, `BCRYPT_SHA1_ALGORITHM` (HMAC-SHA1) only for `|1|` hashed `known_hosts`
lines, `BCryptGenRandom`/`BCRYPT_RNG_ALGORITHM` for cookie/IV/padding, `BCRYPT_PBKDF2_ALGORITHM`
for encrypted PKCS#8 keys.

### 1.2 What CNG does **not** support (hard limits, with evidence)

| Capability | Evidence |
|---|---|
| **AES-CTR chaining mode** | `BCryptSetProperty(hAes, L"ChainingMode", L"ChainingModeCTR")` → `0xC000000D` `STATUS_INVALID_PARAMETER` (probe, §1.4). Microsoft's chaining-mode list contains only CBC, CCM, CFB, ECB, GCM, N/A — no CTR: [CNG property identifiers](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-property-identifiers). |
| **Ed25519** (any use) | No Ed25519 identifier exists in [CNG algorithm identifiers](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-algorithm-identifiers); `BCryptOpenAlgorithmProvider(L"ED25519")`, `L"ECDSA_ED25519"` and `BCryptSetProperty(ECDSA, curve "ed25519")` all fail (`0xC0000225` / `0xC000000D`, probe §1.4). Consequence: no `ssh-ed25519` host keys, no Ed25519 user keys, no Ed25519 signatures of any kind. |
| **Named elliptic curves before Windows 10** | [CNG named elliptic curves](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-named-elliptic-curves): *"Minimum supported client: Windows 10"*. This is why Curve25519 is Win10+ while P-256 (dedicated `ECDH_P256` provider, Vista+) is not. |
| **Raw ECDH/DH shared secret before Windows 8.1** | `BCRYPT_KDF_RAW_SECRET` (`L"TRUNCATE"`) is documented as unsupported on "Windows 8, Windows Server 2008, Windows Vista, Windows Server 2003 and Windows XP" — i.e. supported from 8.1: [BCryptDeriveKey](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptderivekey). Without it CNG exposes only *hashed* agreement values, which SSH cannot use. |
| **Blowfish / bcrypt_pbkdf** | No Blowfish algorithm in CNG at all ⇒ OpenSSH-**encrypted** private keys (`-----BEGIN OPENSSH PRIVATE KEY-----` with a passphrase) cannot be decrypted. Unencrypted OpenSSH keys and (encrypted or not) PKCS#8 keys are fine. |
| **DH group parameters** | `BCRYPT_DH_ALGORITHM` accepts only fixed groups and gives no documented raw-secret path; not used by this design, and `diffie-hellman-group14-sha256` is therefore **not** advertised. |
| **Streaming AEAD** | CNG authenticated modes are one-buffer-per-call; SSH needs exactly that (one packet per call), so this is a fit, not a limit. |
| **Curve25519 as a *named algorithm*** | `BCryptOpenAlgorithmProvider(L"ECDH_CURVE25519")` fails; the supported route is generic `ECDH` + `BCRYPT_ECC_CURVE_NAME` (§1.3). |

### 1.3 The two CNG landmines this design must encode

Both were measured on this machine, not assumed.

**(a) `BCRYPT_KDF_RAW_SECRET` is spelled `L"TRUNCATE"`, not `L"RAW_SECRET"`.**
Microsoft documents `BCRYPT_KDF_RAW_SECRET` as *`L"TRUNCATE"`* — *"Returns the
little-endian representation of the raw secret"*
([BCryptDeriveKey](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptderivekey)).
Passing `"RAW_SECRET"` returns `0xC00000BB` `STATUS_NOT_SUPPORTED`; passing `"TRUNCATE"`
succeeds.

**(b) The raw secret comes back in opposite byte orders for the two curves.**
Probe §1.4 compared CNG's output against an independent big-integer ECDH/X25519
computation:

| Curve | CNG `TRUNCATE` output | Independent maths | Rule for SSH |
|---|---|---|---|
| P-256 | `b8 3d 41 cb … 22 ca` | x-coordinate big-endian = `ca 22 53 7e … 3d b8` | CNG is **little-endian** ⇒ reverse 32 bytes to get the x-coordinate for RFC 5656. |
| Curve25519 | `37 93 f7 b5 … f0 48` | RFC 7748 X25519 output (little-endian) = `48 f0 87 fd … 93 37` | CNG is **big-endian** of that byte string ⇒ it is *already* the fixed-length big-endian integer K that RFC 8731 §3.1 requires. Use `TRUNCATE` output **directly** as the mpint magnitude. *(t21 correction: live interop showed this is wrong — reverse it too; see the note below the table.)* |

Consequently: `K_p256 = mpint(reverse(truncate))`, `K_c25519 = mpint(reverse(truncate))`, and both
paths must be covered by known-answer tests, not by this note.

> **Implementation correction (t21, measured against OpenSSH 8.2).** The original analysis above
> said Curve25519's `TRUNCATE` output was already big-endian; live interop proved otherwise. CNG
> returns the raw agreement bytes little-endian for **both** curves, and the protocol `K` is the
> reversed (big-endian) value in both cases. `normalize_shared_secret` now reverses both, and
> `SshSession::connect` additionally tries both representations and keeps only the one whose
> exchange hash the server's host-key signature validates, so a different CNG build cannot
> silently produce a wrong `K`.

### 1.4 Probe evidence (this machine: Windows 11 26H2, build 26300, x64)

Reproduced with a throw-away PowerShell script under `%TEMP%` (no repo files touched); it
P/Invokes `bcrypt.dll` directly. Verbatim results:

```
open AES / RSA / SHA256 / SHA1 / SHA384 / SHA512     0x00000000
open ECDH_P256 / ECDH_P384 / ECDH_P521               0x00000000
open ECDSA_P256 / ECDSA_P384 / ECDSA_P521            0x00000000
open DH / PBKDF2 / RNG                               0x00000000
open ECDH_CURVE25519 / ECDSA_ED25519 / ED25519       0xC0000225   (STATUS_NOT_FOUND)
open ECDH  + curve "curve25519"                      0x00000000   (works)
open ECDSA + curve "curve25519"                      0xC00000BB   (not applicable)
open ECDSA + curve "ed25519"                         0xC000000D
AES set ChainingModeCBC/ECB/CFB/GCM/CCM              0x00000000
AES set ChainingModeOFB                              0xC000000D
AES set ChainingModeCTR                              0xC000000D   (no CTR: build it from ECB)
ECDSA_P256 BCryptSignHash 32-byte hash -> sigLen=64  (raw r||s, not DER, on this build)
AES-256-GCM one-shot (12-byte nonce, 4-byte AAD)     ctLen=32, tagLen=16
AES-128-ECB 64-byte input                            0x00000000, outLen=64 (keystream in bulk)
HMAC-SHA256 (BCRYPT_ALG_HANDLE_HMAC_FLAG)            0x00000000, macLen=32
ECDH P-256 two-party RAW_SECRET("TRUNCATE")          32 bytes, both sides match
curve25519 two-party RAW_SECRET("TRUNCATE")          32 bytes, both sides match
ECDH P-256 generic provider + keygen(256)            0xC000000D  (generic provider needs the
                                                                 ECCCurveName property)
ECDH_P256 / ECDSA_P256 keygen, dwLength 0 and 256    0x00000000  (named providers work)
```

Two implementation notes fall out of the probe:

* The **generic** `BCRYPT_ECDH_ALGORITHM` provider needs `BCRYPT_ECC_CURVE_NAME` set before
  key generation: `BCryptGenerateKeyPair` on the generic provider without a curve returns
  `0xC000000D`. The **named** providers (`ECDH_P256`, `ECDSA_P256`) generate keys directly
  (measured: `dwLength` 0 and 256 both succeed, §1.4). So P-256 uses the named provider and
  `curve25519` uses the generic provider + curve property. t30 must ship a **runtime
  self-test** at first use (`open + (set curve) + generate + agree + TRUNCATE`) and pick the
  first working path; this is also what gates Curve25519 to Win10+ and reports the 8.1 floor
  on Win7/8.
* CNG's curve25519 key blobs use their own magic (`ECKV`/`ECKP`, 104/72 bytes) with the
  scalar and u-coordinate in RFC 7748 little-endian order — only relevant for the imported
  *peer* key (we import `ECCPUBLICBLOB`) and for optional key-import diagnostics.

---

## 2. Transport design (RFC 4253 / 4252 / 5656 / 6668 / 8731)

### 2.1 Version exchange and identification

* Client identification: `SSH-2.0-SuperCopy_1.0` (≤255 bytes, CR LF, no NUL).
* Read server lines until one starts with `SSH-`; ignore (but record for the log) any
  pre-banner lines, cap their total size (e.g. 8 KiB) to avoid a memory DoS.
* Reject `SSH-1.x` with an explicit message; reject absent/garbage banners after
  `timeout_secs`.

### 2.2 `SSH_MSG_KEXINIT` — what the client advertises

| Name list | Advertised values (client preference order) |
|---|---|
| kex | `kex-strict-c-v00@openssh.com`, `curve25519-sha256` *(Win10+ only, otherwise omitted)*, `ecdh-sha2-nistp256` |
| server host key | `rsa-sha2-512`, `rsa-sha2-256`, `ecdsa-sha2-nistp256` |
| encryption c→s / s→c | `aes256-gcm@openssh.com`, `aes128-ctr` |
| MAC c→s / s→c | `hmac-sha2-256` (required with CTR; also advertised alongside GCM, where it is unused) |
| compression c→s / s→c | `none` |
| languages | empty |

Rules: `first_kex_packet_follows` is sent `false` and any guessed packet from the server is
skipped; unknown/extra names are ignored; the negotiated values are the first mutual entry
in **our** order (per RFC 4253 §7.1 as a client). If the server's kex or host-key list has
no intersection, disconnect with `SSH_DISCONNECT_KEY_EXCHANGE_FAILED` and a message that
names what the server offered (this is where "server only offers ssh-ed25519" becomes
actionable instead of cryptic).

`kex-strict-*-v00@openssh.com` is the OpenSSH *strict KEX* extension that mitigates the
Terrapin attack (CVE-2023-48795): when both sides list it, sequence numbers are reset and
only KEX messages are allowed between `KEXINIT` and `NEWKEYS`. We implement the client half
(see §2.7); it costs ~20 lines and removes a real class of prefix-truncation attack.

### 2.3 Binary packet framing

```
uint32  packet_length      // length of (padding_length || payload || padding)
byte    padding_length
byte[]  payload            // SSH_MSG_* (no compression: always "none")
byte[]  random padding     // padding_length bytes, such that
                           //   4 + packet_length = multiple of max(8, cipher block size)
                           //   padding_length >= 4, <= 255
byte[m] mac                // m = 0 for GCM (AEAD), 32 for hmac-sha2-256
```

* Limits enforced on receive: `packet_length ≤ 35000` (RFC 4253 §6.1; we actually accept
  up to 256 KiB only if a channel negotiated a larger window — not needed), and
  `padding_length` must be `< packet_length` and `≥ 4`. Anything else ⇒ protocol error and
  disconnect. This is the only place a hostile packet can reach our parser, so the parser is
  a pure function over `&[u8]` with explicit length checks (fuzz target, §10).
* Padding is random from `BCryptGenRandom`; size chosen to hit the block multiple, never
  fewer than 4 bytes.
* Two framing modes after `NEWKEYS`:
  * **`aes256-gcm@openssh.com` (RFC 5647)** — the `packet_length` field is transmitted in
    **clear** and is the AEAD **AAD**; everything after it is ciphertext; the 16-byte tag
    follows the ciphertext. No separate MAC.
  * **`aes128-ctr` + `hmac-sha2-256` (RFC 4344, RFC 6668)** — the whole packet including
    `packet_length` is encrypted; the MAC is computed over the *plaintext* packet and
    transmitted after the ciphertext (classic MAC-then-encrypt, not EtM).

### 2.4 Cipher/keying details

**`aes256-gcm@openssh.com`**
* Key: 32 bytes; fixed field: the first 4 bytes of KDF output `A` (c→s) / `B` (s→c).
* Nonce (12 bytes) = `fixed[4] ‖ invocation_counter[8]` big-endian, counter starts at 0 and
  increments per packet, never reused; if the counter would wrap, hard-fail (rekey first).
* `BCryptEncrypt` with `BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO`:
  `pbNonce = nonce`, `cbNonce = 12`, `pbAuthData = &packet_length`, `cbAuthData = 4`,
  `pbTag/cbTag = 16`, `dwFlags = 0`. One call per packet, ciphertext written in place,
  tag appended.
* Decrypt: read 4-byte length, then `length + 16` bytes, `BCryptDecrypt` with the same
  parameters; `STATUS_AUTH_TAG_MISMATCH` ⇒ `SSH_DISCONNECT_MAC_ERROR`.

**`aes128-ctr` (RFC 4344)**
* Key: 16 bytes; IV: 16 bytes from KDF output `A`/`B` (all 16 bytes used).
* CNG has no CTR mode (§1.2), so the design builds a **keystream** from AES-ECB:
  1. keep a 16-byte `counter` initialised to the session IV and a byte offset inside the
     current keystream block;
  2. when more keystream is needed, fill a scratch buffer with the next *N* counter blocks
     (counter incremented as a 128-bit big-endian integer, per RFC 4344 §4), encrypt all of
     them in **one** `BCryptEncrypt` call with `BCRYPT_CHAIN_MODE_ECB` and no padding
     (ECB is stateless, so a multi-block call is a vector of independent block
     encryptions — measured: 64-byte input ⇒ 64-byte output, §1.4);
  3. XOR the packet bytes with the keystream.
  The counter is **stateful across packets** (one stream per direction, per RFC 4344) — it
  is *not* re-derived per packet and never re-used.
* Speed note: one `BCryptEncrypt` per ~1 MiB of scratch keystream is cheap; a bulk
  keystream buffer (e.g. `buffer_size_kb`) keeps the per-packet cost to one XOR.

**`hmac-sha2-256`**
* Key: 32 bytes from KDF output `E`/`F`.
* `BCryptCreateHash` on `SHA256` opened with `BCRYPT_ALG_HANDLE_HMAC_FLAG`, key = MAC key.
* MAC input = `seqno[4] big-endian ‖ plaintext_packet` (length ‖ padding_length ‖ payload ‖
  padding), per RFC 4253 §6.4. The MAC is then sent unencrypted after the ciphertext.
* Comparison is constant-time (fold with XOR over the full 32 bytes) — a `memcmp` here is a
  timing oracle on the tag.

**Key derivation (RFC 4253 §7.2)**
`K1 = HASH(mpint K ‖ H ‖ "A" ‖ session_id)` for the IV, `"C"` for encryption keys, `"E"`
for integrity keys (`"B"`, `"D"`, `"F"` for the server→client direction); extension
`Ki+1 = HASH(mpint K ‖ H ‖ K1 ‖ … ‖ Ki)` when more bytes are needed. `H` is the exchange
hash, `session_id` is the exchange hash of the *first* KEX. All values are the CNG `TRUNCATE`
output after the byte-order normalisation of §1.3(b).

### 2.5 Key exchange messages and the exchange hash

For both kex methods the message flow is the RFC 5656 ECDH flow (RFC 8731 reuses it):

```
C→S  SSH_MSG_KEX_ECDH_INIT (30)   string Q_C
S→C  SSH_MSG_KEX_ECDH_REPLY (31)  string K_S, string Q_S, string signature
```

* P-256: `Q_C/Q_S` = 65-byte SEC1 uncompressed point (`04 ‖ X ‖ Y`).
  `H = SHA256( string V_C ‖ string V_S ‖ string I_C ‖ string I_R ‖ string K_S ‖ string Q_C ‖
  string Q_S ‖ mpint K )`, `K = reverse(TRUNCATE)` (§1.3(b)).
* Curve25519: `Q_C/Q_S` = 32-byte RFC 7748 u-coordinate; same `H` layout;
  `K = TRUNCATE` used as-is; **abort** if the shared secret is all-zero (RFC 7748 §6,
  RFC 8731 §3) or if a received public key is not 32 bytes.
* `K_S` is the server host-key blob; `signature` is `string algorithm` + `string sig` over
  `H` (§3.3 for the verification per type).
* Peer key validation: import `Q_S` with `BCryptImportKeyPair(ECCPUBLICBLOB)` — malformed or
  off-curve points are rejected there or at `BCryptSecretAgreement`; either failure is a
  `KEY_EXCHANGE_FAILED` and must never be retried with a "worse" algorithm exception.
* Server host keys that are *certificates* (`*-cert-v01@openssh.com`) are not advertised and
  are rejected with an explicit message.

### 2.6 `NEWKEYS` and ordering

`SSH_MSG_NEWKEYS` is sent with the old keys and takes effect on send; after receiving it,
the new inbound keys apply. Compression contexts and cipher counters reset per direction;
`session_id` never changes. Between `KEXINIT` and `NEWKEYS` only transport messages are
processed (strict-KEX rule); any other message in that window is a protocol error and
disconnects us — this is the part of Terrapin mitigation that actually matters.

### 2.7 Sequence numbers

* One 32-bit counter per direction, initialised to **0 for the first packet**, incremented
  after every packet regardless of cipher/MAC, wrapping modulo 2³².
* **Never reset on re-key** in normal mode (RFC 4253 §6.4). With negotiated **strict KEX**,
  both directions reset to 0 immediately after `NEWKEYS` is sent/received respectively —
  this differs from the RFC but is the negotiated extension's contract.
* The sequence number is not on the wire; it is hashed into the MAC (§2.4).
* Re-key policy: initiate a new KEX after 1 GiB or 1 hour per direction (RFC 4253 §9
  recommendation), always before the cipher invocation counter could wrap.

### 2.8 Service request and userauth (`SSH_MSG_USERAUTH_REQUEST`, RFC 4252)

1. `SSH_MSG_SERVICE_REQUEST "ssh-userauth"` → expect `SSH_MSG_SERVICE_ACCEPT`.
2. Probe with method `"none"` to collect `SSH_MSG_USERAUTH_FAILURE` methods.
3. `password`: `string user ‖ string "ssh-connection" ‖ string "password" ‖ boolean FALSE ‖
   string password`. `SSH_MSG_USERAUTH_PASSWD_CHANGEREQ (60)` is answered with an honest
   failure ("server demands a password change; change it with another client first").
4. `publickey`: sign directly (skip the unsigned probe round trip) —
   `string user ‖ string "ssh-connection" ‖ string "publickey" ‖ boolean TRUE ‖
   string key-format ‖ string key-blob ‖ string signature-algorithm ‖ string signature`,
   where the signed data is
   `string session_id ‖ byte 50 ‖ string user ‖ string "ssh-connection" ‖ string "publickey"
   ‖ boolean TRUE ‖ string key-format ‖ string key-blob`.
   * key-format `ssh-rsa` ⇒ signature-algorithm `rsa-sha2-256` (or `rsa-sha2-512`);
     CNG: `BCryptSignHash(BCRYPT_PAD_PKCS1, SHA-256/512 padding info)` — output is the
     modulus-sized big-endian signature, which is exactly the SSH signature blob.
   * key-format `ecdsa-sha2-nistp256` ⇒ signature blob = `string r ‖ string s`; CNG returns
     a 64-byte raw `r‖s` (§1.4, measured) → split, strip leading zeros, mpint-encode.
5. `SSH_MSG_USERAUTH_BANNER` is ignored (logged, control characters filtered).
6. Successful auth ⇒ `SSH_MSG_USERAUTH_SUCCESS`; `FAILURE` with `partial success` handled;
   keyboard-interactive is **not** advertised (would need a prompt UI we do not have in the
   worker thread; t31 keeps password + publickey only).

### 2.9 Private-key handling (what CNG can and cannot do)

| Key file form | Support | Mechanism |
|---|---|---|
| `-----BEGIN OPENSSH PRIVATE KEY-----`, cipher `none`, RSA / ECDSA-P256 | **yes** | parse `openssh-key-v1` container (base64, no crypto needed), build `BCRYPT_RSAFULLPRIVATE_BLOB` / `BCRYPT_ECCPRIVATEBLOB`, `BCryptImportKeyPair` + `BCryptSignHash` |
| Same, Ed25519 | **no** | no CNG Ed25519 — refuse with the exact reason |
| Same, passphrase (bcrypt_pbkdf + AES-CTR) | **no** | CNG has no Blowfish/bcrypt_pbkdf — refuse, suggest exporting an unencrypted key or a PKCS#8 file |
| PKCS#8 (`BEGIN PRIVATE KEY`), RSA / ECDSA-P256 | **yes** | `NCryptOpenStorageProvider("Microsoft Software Key Storage Provider")` + `NCryptImportKey(NCRYPT_PKCS8_PRIVATE_KEY_BLOB, NCRYPT_SILENT_FLAG)` + `NCryptSignHash` |
| PKCS#8 encrypted (`BEGIN ENCRYPTED PRIVATE KEY`) | **optional, phase 2** | PBES2 = PBKDF2 (`BCRYPT_PBKDF2_ALGORITHM`) + AES-CBC decrypt + parse; honest "not supported" until done |
| PEM `BEGIN RSA PRIVATE KEY` / `BEGIN EC PRIVATE KEY` (unencrypted) | **yes** | small ASN.1 reader → same CNG blobs as OpenSSH form |
| ssh-agent / Pageant | **no (v1)** | would need a named-pipe protocol; password auth is the primary path |

Private key material is held in a `Zeroize`-style wrapper (explicit `SecureZeroMemory` on
drop, and CNG handles are destroyed via `BCryptDestroyKey`/`NCryptFreeObject`), never
formatted into logs or error strings.

---

## 3. Host-key verification

### 3.1 Storage

* Primary file: `%LOCALAPPDATA%\SuperCopy\known_hosts` (same directory as
  `ftp_sites.json`, `credentials.rs::get_sites_path`), created with default user ACLs.
* Optional read-only merge of `%USERPROFILE%\.ssh\known_hosts` (field
  `use_user_known_hosts`, default **false** — opt-in, because reading a file we do not own
  surprises users and hashed entries make the merge less useful).
* Writes are atomic: write `known_hosts.tmp` in the same directory, flush, then
  `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)`. A single process-wide `Mutex` serialises
  read-modify-write so two concurrent sessions cannot drop each other's entries.

### 3.2 Format (OpenSSH `known_hosts`, sshd(8) §"SSH_KNOWN_HOSTS FILE FORMAT")

```
[marker] hostnames keytype base64-key [comment]
```

* `hostnames`: comma-separated; each element is `host`, `[host]:port` (non-default port),
  `*`/`?` wildcards, or `!pattern` negation (a match on a negated pattern means the *line
  does not match*). Port 22 (and the site's configured port when it is the default) uses the
  bare host form.
* `marker`: `@revoked` (key must never be accepted) and `@cert-authority` (CA for certs). We
  honour `@revoked`; `@cert-authority` lines are ignored because certificates are out of
  scope — and if the server only offers a cert host key, we fail with a specific message
  rather than silently trusting a CA line.
* `hostnames` may be hashed: `|1|base64(salt)|base64(HMAC-SHA1(salt, hostname))` — matched
  with CNG HMAC-SHA1 (SHA-1 is present on every target OS). We **write** plain names (readable
  and greppable), and **read** `|1|` entries so an imported file works.
* `keytype` is the *key blob* type (`ssh-rsa`, `ecdsa-sha2-nistp256`) — **not** the negotiated
  signature algorithm. An `ssh-rsa` line still authorises `rsa-sha2-256`: the negotiated
  algorithm only decides the signature format, and matching must compare the raw key blob
  bytes.
* Blank lines and `#` comments ignored; a malformed line is skipped for matching but reported
  once in the log with its line number (never abort the whole file).

### 3.3 Signature verification per host-key type

| Key blob type | Parse | Verify |
|---|---|---|
| `ssh-rsa` | `mpint e`, `mpint n` (reject `n` < 1024 bits, `e` not odd/≥3) | `BCRYPT_RSA_ALGORITHM` + `BCryptImportKeyPair(RSAPUBLICBLOB)` + `BCryptVerifySignature(BCRYPT_PAD_PKCS1, SHA-256/512)`; `rsa-sha2-512` selects SHA-512 |
| `ecdsa-sha2-nistp256` | `string curve-name == "nistp256"`, `string Q` (65-byte uncompressed) | `BCRYPT_ECDSA_P256_ALGORITHM` + `BCryptImportKeyPair(ECCPUBLICBLOB)` + `BCryptVerifySignature` with the 32-byte `H`; try the 64-byte raw `r‖s` blob (this build, measured) and, only if that returns `STATUS_INVALID_SIGNATURE`, retry with a DER-encoded `SEQUENCE{INTEGER r, INTEGER s}` for pre-8.1 CNG builds. Retrying cannot weaken anything: a signature that verifies under either encoding is still a valid signature by that key over `H`. |
| anything else | — | refused, with the algorithm name in the error |

Verification happens **before** any userauth packet is sent; a failed host-key signature is a
`KEY_EXCHANGE_FAILED`, never downgraded to "trust anyway".

### 3.4 TOFU prompt policy

> **Implementation status (2026-11-11): shipped.** The policy is persisted per site
> (`FtpSite::host_key_policy`, Advanced → Connection → SSH Host Key) and defaulted to `ask`, so an
> unknown key now raises the prompt instead of the old hard-coded `strict` refusal. The dialog
> (`src/ui/dialogs.rs::show_host_key_prompt`) shows host, key type, `SHA256:` fingerprint and the
> `known_hosts` path with **Trust & Save / Trust Once / Abort** (icon-less, so no sound). The
> site-manager Connect path prompts inline on the UI thread; worker-thread transfers use the
> `PostMessage` bridge in `src/ui/host_key.rs` (bounded wait, aborts on shutdown). The file formats
> and matching rules below are unchanged, and a **changed** key is still a hard failure (never a
> prompt, never an automatic overwrite).

`FtpConnectOptions.host_key_policy` (new field, §4.3):

| Value | Behaviour |
|---|---|
| `ask` (0, default) | unknown key ⇒ **prompt**; matching entry ⇒ silent; mismatch ⇒ hard fail |
| `accept-new` (1) | unknown key ⇒ add to `known_hosts` and continue (like `ssh -o StrictHostKeyChecking=accept-new`); mismatch ⇒ hard fail |
| `strict` (2) | unknown key ⇒ hard fail ("host key not in known_hosts"); mismatch ⇒ hard fail |

Prompt contract (worker thread must not touch UI):

* worker builds a `HostKeyPrompt { host, port, key_type, fingerprint_sha256, is_changed }`,
  `PostMessage`s it to the main window, and blocks on a manual-reset `HANDLE` with
  `timeout_secs` (default 30 s; no answer = abort, not "accept").
* The dialog shows host:port, key type and `SHA256:<base64-no-padding>` fingerprint (the
  same string `ssh-keygen -lf` prints), and offers **Trust and save**, **Trust once (this
  session only)**, **Abort**. No sound; keyboard accessible (t13 covers naming; t33 owns the
  dialog).
* "Trust once" records the key in a process-lifetime map keyed by `(host, port, key blob
  hash)` and never writes the file.
* On **mismatch** the error must contain both fingerprints, the file path and line number,
  and the words "the host key has changed — possible man-in-the-middle". We never update or
  delete automatically; replacing a key is an explicit user action in the site manager
  (t33), and the only automatic write is a *new* entry under `accept-new`/`ask`+Trust.

---

## 4. Keepalive / timeout integration with `FtpConnectOptions`

### 4.1 Existing fields → SSH semantics

| `FtpConnectOptions` field | FTP meaning today | SSH mapping |
|---|---|---|
| `timeout_secs` | connect / read / write socket timeouts | TCP `connect_timeout`; `set_read_timeout`/`set_write_timeout`; plus a **packet deadline** (§4.2) |
| `keepalive_enabled` / `keepalive_secs` | `NOOP` on idle control connection | `SSH_MSG_GLOBAL_REQUEST "keepalive@openssh.com"` with `want_reply = FALSE` when idle > `keepalive_secs`; if 3 consecutive periods pass with no inbound traffic, disconnect and report "connection lost" |
| `ip_version` | filter resolved addresses | unchanged code path (reuse the resolver helper extracted from `FtpClient::connect_with_options`) |
| `buffer_size_kb` | transfer buffer | SFTP `SSH_FXP_READ`/`WRITE` chunk size, clamped to `min(buffer, 32768 - header)` and to the channel window |
| `charset_encoding` | decode `MLSD`/`LIST` | SFTP v3 names are UTF-8 by contract; on invalid UTF-8 fall back to the same code-page decoder (`decode_ftp_text`) and log it |
| `cache_directory` | skip redundant `CWD` | cache the current SFTP directory so a repeated listing skips `REALPATH`/`STAT` |
| `passive`, `use_ssl`, `min/max_tls_version`, `reuse_tls_session`, `accept_untrusted_certs`, `transfer_mode` | FTP/TLS only | **not applicable** — must be inert for SFTP and say so in the UI, rather than silently changing meaning (the UI honesty rule, `docs/function.md` §5/§7) |

### 4.2 Deadlines, not "blocking read with a socket timeout"

SSH multiplexes channels over one byte stream; a socket-level timeout can fire mid-packet
and leave the framing buffer half-filled. The transport therefore implements a small
**read pump**:

* non-blocking socket (`ioctlsocket(FIONBIO)`) + `select`-style wait with a computed
  deadline, appending into a growable `Vec<u8>`;
* a deadline is applied at **packet granularity**: if a full packet cannot be assembled
  before the deadline, the session is declared dead (error `Timeout`) — we never try to
  "continue" a partial packet;
* during a transfer, `timeout_secs` bounds each request/response exchange; the keepalive
  timer covers idle periods (long file transfers are active, so they do not trip it);
* cancel (`&AtomicBool`) and pause (`HANDLE`) are checked between packets and between SFTP
  chunks, exactly like `FtpSession::download_file_streaming`/`upload_file_streaming`
  (`src/core/remote/ftp.rs:2314`, `:2387`) so the engine integration is a drop-in.

### 4.3 New fields to persist (implemented 2026-11-11, with defaults that keep old files valid)

Add to `FtpSite` + `FtpConnectOptions` (hand-written JSON in `credentials.rs` must gain
matching reader/writer keys; older files without them get the default):

| Field | Default | Meaning |
|---|---|---|
| `host_key_policy: u8` | `0` (`ask`) | §3.4 |
| `use_user_known_hosts: bool` | `false` | also read `%USERPROFILE%\.ssh\known_hosts` |
| `preferred_kex: u8` | `0` (`auto`) | `0` auto (curve25519 then P-256), `1` force P-256 (diagnostics; never "none") |
| `public_key_path: String` | `""` | optional key file; empty = password only |
| `public_key_user: String` | `""` | user name the key belongs to (defaults to `user`) |

`passive`, `use_ssl` and the TLS range fields stay in the struct for FTP compatibility and
are documented as ignored for SFTP.

---

## 5. SFTP v3 operation set

### 5.1 Channel and subsystem

* `SSH_MSG_CHANNEL_OPEN "session"` → `CHANNEL_OPEN_CONFIRMATION`; then
  `SSH_MSG_CHANNEL_REQUEST "subsystem" = "sftp"` (want_reply true) → `CHANNEL_SUCCESS`.
* Flow control: initial window 2 MiB, max packet 32 KiB; send `CHANNEL_WINDOW_ADJUST` as
  data is consumed. One SFTP channel per session; a second session per host is *not* created
  behind the engine's back (the engine already serialises per item).
* SFTP packets are length-prefixed (`uint32 length`) inside `SSH_MSG_CHANNEL_DATA`; a channel
  data packet that does not contain a whole SFTP frame is buffered until it does.

### 5.2 Operations required by browse / recursive listing / upload / download / rename / delete / mkdir / rmdir / stat

| SFTP v3 op | Used for | Notes |
|---|---|---|
| `SSH_FXP_INIT` / `SSH_FXP_VERSION` | handshake | send `SSH_FILEXFER_VERSION = 3`; store server extensions (`posix-rename@openssh.com`, `statvfs@openssh.com`, `fsync@openssh.com`) |
| `SSH_FXP_REALPATH` | resolve `.`/`..`, canonicalise the site's home path | server-dependent; used once per session for the base path |
| `SSH_FXP_OPENDIR` / `READDIR` / `CLOSE` | browse + recursive listing | `READDIR` returns `SSH_FXP_NAME` with attributes + `longname`; stop at `SSH_FX_EOF`; parse attributes when `SSH_FILEXFER_ATTR_*` flags are set and fall back to parsing `longname` (a `parse_listing_line`-style fallback) when a server omits them — the v3 reality that bites every client |
| `SSH_FXP_LSTAT` | listing entry type, link policy | distinguishes symlinks from files/dirs (t6's policy needs it) |
| `SSH_FXP_STAT` | stat with follow semantics | "stat" for the engine's size/time checks |
| `SSH_FXP_FSTAT` | post-upload size verification | optional |
| `SSH_FXP_OPEN` + `READ` + `CLOSE` | download | `SSH_FXF_READ`; `READ` at explicit 64-bit offsets (resume capable); `SSH_FX_EOF` ends the stream |
| `SSH_FXP_OPEN` + `WRITE` + `CLOSE` | upload | `SSH_FXF_WRITE\|CREAT\|TRUNC`; write 32 KiB chunks at explicit offsets; on failure the partial remote temp file is removed |
| `SSH_FXP_MKDIR` | "create folder" / replicate tree | `SSH_FXF_*` attrs carry mode (`0755` default); `SSH_FX_FAILURE` on existing dir is treated as success when a following `LSTAT` says directory (servers differ) |
| `SSH_FXP_RMDIR` | remove folder | |
| `SSH_FXP_REMOVE` | delete file (Move source deletion, delete job item) | |
| `SSH_FXP_RENAME` | rename/move | v3 `RENAME` is *not* guaranteed to overwrite; use `posix-rename@openssh.com` when the server advertises it (atomic replace), otherwise `RENAME` and treat `SSH_FX_FAILURE` as "destination exists" |
| `SSH_FXP_SETSTAT` | set mtime/permissions after upload | best effort; failures are logged, not fatal |
| `SSH_FXP_READLINK` | symlink policy "copy as link" | t6/t31 interface |

Attributes: `size`, `uid/gid`, `permissions`, `atime/mtime` (seconds; SFTP v3 has no
sub-second times — document that mtime preservation is second-granular). Error codes map to
the existing user-facing messages: `SSH_FX_NO_SUCH_FILE` → "not found", `PERMISSION_DENIED` →
401-style message, `FAILURE`/`BAD_MESSAGE`/`OP_UNSUPPORTED` → server-message text
(SFTP error strings are UTF-8, control characters filtered).

### 5.3 Failure and staging behaviour (must match the FTP path)

* Download: write into `<destination>.part` (engine's staging convention) and rename into
  place after `CLOSE` + size check; on cancel/error remove the `.part`.
* Upload: write into `<remote>.part` then rename; on cancel/error remove the partial remote
  file (best effort, logged).
* Move semantics stay in the engine (`engine.rs` deletes the source after a successful
  transfer only).

---

## 6. Requirement mapping (what each downstream task implements)

| Requirement | Where | Task |
|---|---|---|
| CNG self-test / provider selection, 8.1 floor | `src/core/remote/ssh/cng.rs` | t30 |
| Framing, GCM, CTR keystream, HMAC, KDF, sequence numbers | `ssh/transport.rs` | t30 |
| KEXINIT, ECDH P-256/Curve25519, exchange hash, NEWKEYS, strict KEX | `ssh/kex.rs` | t30 |
| Host-key parse/verify, `known_hosts`, TOFU prompt plumbing | `ssh/hostkey.rs`, `ssh/known_hosts.rs` | t30 (+ dialog in t33) |
| Userauth password/publickey, key-file parsing | `ssh/userauth.rs`, `ssh/keys.rs` | t30 |
| SFTP v3 client | `ssh/sftp.rs` | t31 |
| `RemoteEndpoint::Sftp` + `sftp://` parsing + engine dispatch | `core/remote/mod.rs`, `core/engine.rs` | t31 |
| Site-manager fields (`host_key_policy`, key path, …) and prompt dialog | `ui/ftp_dialog.rs`, `ui/ftp_advanced_dialog.rs`, `ui/dialogs.rs`, `ui/host_key.rs` | t33 — **shipped** (Ask default + TOFU prompt) |
| Adversarial review of the transport | — | t34 |
| Remove the "SFTP requires an SSH2 transport" honest-error strings | `ui/ftp_dialog.rs:690`, `:1175`, `:1433` | t33 |

`RemoteEndpoint` gains `Sftp { host, port, user, pass, path }` and `RemoteEndpoint::parse`
gains the `sftp://` scheme (default port 22). SFTP stays a **Pro** feature: the existing
`platform::license::is_pro_active()` gate in the site manager is authoritative; the
transport itself carries no licence logic.

---

## 7. Test and verification plan (t30 / t31 acceptance basis)

1. **Known-answer tests (in `tests/test_ssh2.rs`)** — no network:
   * CTR keystream against RFC 4344 style vectors computed from AES-ECB (and a
     cross-check: encrypting the same counter blocks twice must give identical output);
   * HMAC-SHA256 with RFC 4231 vectors; key derivation A..F with a fixed `K`, `H`,
     `session_id`;
   * the §1.3(b) byte-order rule with the probe's captured values (P-256 and curve25519),
     as regression tests — these two lines are what stops an interop bug that only shows
     up against a real server;
   * packet framing: padding arithmetic per block size, max-length rejects, truncation
     rejects;
   * GCM: encrypt/decrypt round trip with a 4-byte AAD, tag tamper ⇒ failure.
2. **`known_hosts` parser tests**: plain, wildcard, negation, `[host]:port`, `|1|` hashed,
   `@revoked`, malformed lines, CRLF, duplicate entries, IPv6 `[::1]:22`.
3. **Key parser tests**: RSA/ECDSA OpenSSH-format fixtures (generated once and committed
   under `tests/fixtures/ssh/`), Ed25519 and bcrypt_pbkdf files rejected with the right
   message.
4. **Unit-level protocol harness**: a scripted in-memory peer (no socket) that plays
   KEXINIT → ECDH reply → NEWKEYS → userauth → SFTP, and a second pass with hostile input
   (oversized packet, bad padding length, tag mismatch, out-of-order message, strict-KEX
   violation) — each must produce a specific error and a `DISCONNECT`, not a panic.
5. **Live interop** (manual, documented in the task output): against the reference NAS
   (`100.73.53.46:22` is the SSH port used for the live probe) and an
   OpenSSH 9.x server with host keys RSA + ECDSA + Ed25519 (to prove the "ed25519-only"
   error path), for: password auth, RSA key auth, ECDSA key auth, browse, recursive
   listing, upload/download (binary + > 4 GiB), rename, delete, mkdir/rmdir, stat.
6. **Fuzz targets** (nightly, not CI-blocking): the packet parser, the `known_hosts`
   parser, the SFTP frame parser, the key-file parser — all pure functions over bytes.
7. **No leak/regression**: `cargo test` must stay green, binary must stay static
   (`dumpbin /dependents` shows only OS DLLs), and the app must still start on Win7 SP1 with
   SFTP disabled and a clear message.

---

## 8. Option (B): third-party crate — analysis (rejected, recorded for the record)

### 8.1 The candidates, exact versions and licences (crates.io, checked 2026-11-10)

| Candidate | Version | Licence | Static/offline | Blocks |
|---|---|---|---|---|
| `ssh2` → `libssh2-sys` → `libssh2` | 0.9.7 (2026-11-05) / 0.3.4 / 1.11.x | MIT OR Apache-2.0 / MIT OR Apache-2.0 / **BSD-3-Clause** | yes, `cargo vendor` works | **C compiler** (`cc`), and on Windows libssh2 builds with the **WinCNG** backend by default → same algorithm ceiling as option (A), i.e. **no Ed25519, no Curve25519** |
| `ssh2` + `vendored-openssl` | 0.9.7 | + Apache-2.0 (OpenSSL 3) | yes, but builds OpenSSL | **Perl + NASM** for OpenSSL's assembly; +3–5 MB; a second TLS stack we otherwise do not need (we use Schannel) |
| `russh` (+ `russh-sftp`) | 0.65.1 (2026-11-03) | Apache-2.0 | yes | **async only**: requires `tokio` (a general-purpose runtime inside a blocking engine), `aws-lc-rs` (needs CMake + NASM) or `ring` (needs NASM); edition 2024 / rustc 1.89 (we have 1.99) |

Capability comparison at a glance:

| | (A) CNG-only | (B) `ssh2`/WinCNG | (B) `ssh2`+OpenSSL | (B) `russh` |
|---|---|---|---|---|
| P-256 KEX, GCM, CTR+HMAC, RSA/ECDSA host keys | yes | yes | yes | yes |
| Curve25519 KEX | yes (Win10+) | **no** | yes | yes |
| Ed25519 host/user keys | **no** | **no** | yes | yes |
| Win7 SP1 | **8.1+ only** (RAW_SECRET) | **8.1+ only** (same CNG KDF) | yes (Vista+) | likely (pure Rust) |
| Extra runtime | none | none | none | **tokio** |
| New build tools | **none** | cl.exe (present) + `dlltool` (absent) | cl + Perl + NASM (absent) | cl + CMake/NASM (absent) |
| Binary-size delta | ≈ +120–200 KB *(estimate: our code only)* | +350–600 KB *(estimate)* | +3–5 MB *(estimate)* | +1.5–3 MB *(estimate)* |
| Crypto audit surface | CNG + our protocol code | +3.7k lines of C we don't control | +OpenSSL | +russh/ring/aws-lc |

### 8.2 Measured build facts on this machine (not estimates)

* Baseline release binary of a hello-world crate with the project's exact profile
  (`opt-level=3, lto=true, codegen-units=1, panic="abort", strip=true`): **252,928 bytes**
  (the shipped `dist\SuperCopy.exe` is 1,590,024 bytes).
* Adding `ssh2 = "0.9.7"` and building the same profile **failed** before reaching libssh2:
  the transitive `parking_lot_core` step runs `dlltool.exe`, which is **not installed** on
  this machine (`error calling dlltool 'dlltool.exe': program not found`).
* `cl.exe` exists (`C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64\cl.exe`)
  but is not on `PATH`; **nasm** and **perl** are absent, so neither `ring`/`aws-lc-rs`
  (`russh`) nor vendored OpenSSL can be built here without installing more tooling.
* The size figures marked *estimate* above are therefore **not measured** — if (B) is ever
  chosen, the first task is to measure them (add the dependency, build the real exe, diff
  `dist\SuperCopy.exe`), not to trust this table.

### 8.3 Why (B) is not the recommendation

1. It does not fix the capability gap that actually matters to CNG (Ed25519) unless we take
   the expensive backend; the cheap, self-contained path has the *same* limits as (A).
2. The cheap path adds a C build dependency that currently fails on the build machine, plus
   a third-party audit surface three times the size of the code we would write.
3. The capable paths break the "one exe, no runtime" story that the whole project is built
   around: either a second TLS/crypto stack (OpenSSL) or a general async runtime (tokio) in
   a Win32/Direct2D app that is otherwise entirely manual-thread + `PostMessage`.
4. (A)'s extra cost is bounded and testable: protocol code over CNG primitives, with
   known-answer tests and live interop, and no new tooling.

---

## 9. If (B) is ever chosen instead: the minimal API surface

Recorded so the decision can be executed without re-designing. t30 would pin:

```toml
# Cargo.toml — NOT added by this task
ssh2 = { version = "=0.9.7", default-features = true }   # MIT OR Apache-2.0
# or, for Ed25519/Curve25519 support on Windows:
# ssh2 = { version = "=0.9.7", features = ["vendored-openssl"] }
```

and use only this surface (`src/core/remote/ssh/mod.rs` would wrap it):

```rust
// session
Session::new() -> Result<Session, Error>
Session::set_tcp_stream(TcpStream)
Session::set_timeout(u32)                     // milliseconds, honoured per libssh2 call
Session::handshake() -> Result<(), Error>
Session::host_key() -> Option<(&[u8], HostKeyType)>
Session::host_key_hash(HashType) -> Option<&[u8]>
Session::userauth_password(&str, &str) -> Result<(), Error>
Session::userauth_pubkey_file(&str, Option<&Path>, &Path, Option<&str>) -> Result<(), Error>
Session::sftp() -> Result<Sftp, Error>
Session::keepalive_set(bool, u32)             // seconds
Session::disconnect(Option<DisconnectCode>, &str, Option<&str>) -> Result<(), Error>
// sftp        (paths are &Path; flags are libssh2 OpenFlags/OpenType)
Sftp::opendir(&Path) -> Result<File, Error>;  File::readdir() -> Option<Result<(PathBuf, FileStat), Error>>
Sftp::stat(&Path) -> Result<FileStat, Error>; Sftp::lstat(&Path) -> Result<FileStat, Error>
Sftp::create(&Path) / open_mode(&Path, OpenFlags, i32, OpenType) -> Result<File, Error>
File::{read, write, close, stat, setstat}
Sftp::mkdir(&Path, i32) / rmdir(&Path) / unlink(&Path) / rename(&Path, &Path, Option<&Path>)
```

`known_hosts` parsing and the TOFU prompt stay **ours** in either case — libssh2 only hands
back the host-key blob and `known_host`/`known_hosts` helpers that do not implement OpenSSH
file semantics; most of this document (§2.9 key handling, §3 host keys, §4 options/keepalive,
§5 SFTP) is transport-independent and would be reused verbatim.

---

## 10. Risks and open questions

| Risk | Mitigation |
|---|---|
| Hand-written SSH is security-critical | Protocol code only; all crypto is CNG; KATs for every construction; t34 adversarial review; fuzzers; no `unsafe` outside the thin `cng.rs` FFI module |
| Byte-order of `TRUNCATE` differs per curve (§1.3b) | Two dedicated regression tests with the measured constants; live interop against two servers |
| 8.1 floor surprises Win7 users | Runtime self-test → SFTP disabled with an explicit message; the rest of the app unchanged |
| Server offers only `ssh-ed25519` | Error lists the server's offered algorithms and the fix ("add `HostKey /etc/ssh/ssh_host_rsa_key` or `ecdsa`"); documented in the manual (t28) |
| CTR keystream bug (counter not carried across packets) | Test that encrypting packet N+1 continues the stream, plus a live interop test with a server that only offers `aes128-ctr` |
| TOFU prompt blocks a worker thread | Bounded wait with timeout that *aborts*; prompt is modal to the main window only |
| Rekey bugs | Trigger rekey after 1 GiB in an integration test; strict-KEX resets covered by the harness |

Open questions for the captain / t30:

1. Does the project accept the **Windows 8.1+** floor for SFTP (Win7 keeps working, SFTP
   hidden with a message)? This design assumes **yes**.
2. Is `publickey` auth required in the **first** SFTP release, or can it follow in a second
   pass (password first)? The design specifies both; the key-file parser (RSA/ECDSA,
   unencrypted/PKCS#8) is the largest optional chunk.
3. Should the SFTP Pro gate also gate the *site-manager fields*, or only connecting?
   (Design assumes connect-time only, matching today's `is_pro_active()` check.)

---

## 11. Evidence index

* Microsoft Learn — [CNG algorithm identifiers](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-algorithm-identifiers)
  (no Ed25519; `BCRYPT_ECDH_*`, `BCRYPT_ECDSA_*`, `BCRYPT_AES_ALGORITHM`, `BCRYPT_RSA_ALGORITHM`).
* Microsoft Learn — [CNG named elliptic curves](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-named-elliptic-curves)
  ("Minimum supported client: Windows 10"; `curve25519` present).
* Microsoft Learn — [CNG property identifiers](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-property-identifiers)
  (chaining modes: CBC/CCM/CFB/ECB/GCM/N/A — **no CTR**; GCM/CCM "beginning with Windows Vista with SP1").
* Microsoft Learn — [`BCryptDeriveKey`](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptderivekey)
  (`BCRYPT_KDF_RAW_SECRET` = `L"TRUNCATE"`, little-endian, unsupported on Windows 8 and earlier).
* Microsoft Learn — [`BCryptSecretAgreement`](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptsecretagreement),
  [`BCryptSignHash`](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptsignhash),
  [`BCryptVerifySignature`](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptverifysignature).
* RFC 4253 (transport, packet framing §6, MAC/sequence numbers §6.4, KDF §7.2),
  RFC 4252 (userauth), RFC 4251 (mpint), RFC 5656 (ECDH + ECDSA in SSH),
  RFC 6668 (hmac-sha2-256/-512), RFC 4344 (AES-CTR), RFC 5647 (AES-GCM),
  RFC 8332 (rsa-sha2-256/-512), RFC 8731 (curve25519-sha256, §3.1 shared-secret encoding),
  RFC 7748 (X25519).
* OpenSSH — `sshd(8)` "SSH_KNOWN_HOSTS FILE FORMAT"; `PROTOCOL` (strict KEX /
  `kex-strict-*-v00@openssh.com`, Terrapin CVE-2023-48795).
* draft-ietf-secsh-filexfer-02 (SFTP v3) — all `SSH_FXP_*` operations and attributes.
* Repo evidence: `src/core/remote/mod.rs:142` (`FtpConnectOptions`),
  `src/core/remote/ftp.rs:1371` (connect options plumbing), `:2314`/`:2387` (streaming
  signatures the SFTP client mirrors), `src/core/remote/credentials.rs:159` (`FtpSite`
  hand-written JSON), `src/core/engine.rs:1698` (`execute_ftp_transfer` dispatch),
  `src/ui/ftp_dialog.rs:690` (the honest SFTP error this design replaces),
  `dist/SuperCopy.exe` = 1,590,024 bytes.
