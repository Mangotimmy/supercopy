# supercopy-license

A self-contained licence/activation and update-entitlement server for SuperCopy — and for any
number of sibling apps from the same publisher. **One process, one data directory, one admin token;
every product is a row.** Each product has its own ECDSA P-256 signing key, and clients verify signed
licence blobs with a public key compiled into that app.

This crate is standalone: its own `Cargo.toml`, its own `Cargo.lock`, its own `server/target/`. It is
never part of the app's root Cargo package, so the app stays dependency-free.

> **This README was rewritten after an accidental overwrite** (this repository has no version
> control). Every command, environment variable and endpoint below was re-checked against
> `server/src/`. If something here disagrees with the code, the code wins — please fix the README.

## Contents

1. [Security model in one paragraph](#security-model-in-one-paragraph)
2. [Build and test](#build-and-test)
3. [Run locally](#run-locally)
4. [Configuration](#configuration)
5. [First-run walkthrough](#first-run-walkthrough)
6. [Admin CLI (the backend "cmd UI")](#admin-cli-the-backend-cmd-ui)
7. [Public key format and what the app embeds](#public-key-format-and-what-the-app-embeds)
8. [HTTP API](#http-api)
9. [Data layout, backup and restore](#data-layout-backup-and-restore)
10. [Key rotation](#key-rotation)
11. [Publishing an update](#publishing-an-update)
12. [Revocation, re-seat and erasure](#revocation-re-seat-and-erasure)
13. [Adding a second app](#adding-a-second-app)
14. [Deployment](#deployment)
15. [Limitations](#limitations)

## Security model in one paragraph

The server holds a **private** signing key per product and never ships it. It answers an activation
with a small **signed licence blob**; the app rebuilds a documented canonical string from the blob
and verifies the ECDSA P-256 signature with the matching **public** key compiled into it. TLS
protects the transport, the signature protects the truth: a fake server, a hosts-file redirect, a
proxy, a replayed packet or a hand-edited blob cannot produce something the app accepts. What this
cannot do is stop someone patching the client binary — no licence system can — which is why the
server also exposes `/v1/refresh` for revocation.

## Build and test

```powershell
cd server
cargo build --release      # -> server/target/release/supercopy-license.exe
cargo test --release       # 68 tests: 48 unit + 6 contract + 14 HTTP end-to-end
cargo clippy --all-targets # clean
```

Nothing outside `server/` is touched by these commands, and the app's root build is unaffected
(`cargo metadata --no-deps` at the repo root still lists only `supercopy`).

## Run locally

```powershell
$env:LICENSE_LISTEN        = "127.0.0.1:8080"
$env:LICENSE_DATA_DIR      = ".\data"
$env:LICENSE_KEY_DIR       = ".\keys"
$env:LICENSE_ADMIN_TOKEN   = "dev-admin-token-0123456789"   # >= 16 characters
$env:LICENSE_EMAIL_PEPPER  = "dev-email-pepper-0123456789"  # >= 16 characters
.\target\release\supercopy-license.exe serve
```

The process fails fast with a clear message when a required secret is missing or too short:

```text
supercopy-license: configuration error: LICENSE_ADMIN_TOKEN must be at least 16 characters; …
```

Health check (also used by the container):

```powershell
.\target\release\supercopy-license.exe healthcheck   # exit 0 when /healthz answers 200
```

## Configuration

Environment only; there is no config file. Values are validated at startup.

| Variable | Required | Default | Meaning |
|---|---|---|---|
| `LICENSE_LISTEN` | no | `127.0.0.1:8080` | `host:port` to bind |
| `LICENSE_DATA_DIR` | no | `./data` | JSON-lines store directory |
| `LICENSE_KEY_DIR` | no | `./keys` | per-product signing keys (private files mode 0600) |
| `LICENSE_ADMIN_TOKEN` | **yes** | — | bearer token for `/v1/admin/*`, **at least 16 characters** |
| `LICENSE_EMAIL_PEPPER` | **yes** | — | pepper for email hashing, **at least 16 characters**; changing it breaks existing email lookups |
| `LICENSE_LOG_LEVEL` | no | `info` | `error` \| `warn` \| `info` \| `debug` |
| `LICENSE_TRUST_PROXY` | no | `0` | `1` to trust `X-Forwarded-For` from a reverse proxy |
| `LICENSE_ADMIN_IP_ALLOWLIST` | no | empty | comma-separated IPs allowed to call `/v1/admin/*` |
| `LICENSE_RATE_IP_PER_MIN` | no | `10` | activation attempts per IP per minute |
| `LICENSE_RATE_EMAIL_PER_HOUR` | no | `5` | activation attempts per email hash per hour |

`deploy/env.example` lists the same keys as a starting point.

## First-run walkthrough

1. **Start the server** with the four required variables above.
2. **Create the product** (this generates its key pair and prints the public key):

   ```powershell
   .\target\release\supercopy-license.exe admin products create supercopy --display-name SuperCopy --max-devices 2
   ```

   Keep `public_key` (base64url DER) — it goes into the app build.
3. **Embed the public key** in the app: `src/platform/activation.rs` →
   `LICENSE_PUBLIC_KEY_B64URL`, replacing the placeholder. Rebuild and sign the app.
4. **Issue a licence** for a customer:

   ```powershell
   .\target\release\supercopy-license.exe admin keys issue --product supercopy --email buyer@example.com --tier pro --max-devices 2
   ```

   The response contains `license_uuid` and the sellable `license_key` (`SC-XXXXX-…`). The key is
   printed **once** — only its SHA-256 is stored.
5. **Verify the chain**: the customer runs the app, enters the email, presses *Activate online*, and
   the app stores a verified signed blob (DPAPI-protected). `admin keys list --product supercopy`
   should then show the device under that licence.

## Admin CLI (the backend "cmd UI")

Day-to-day backend work does not need `curl`. The same binary has an `admin` command that talks to
the running server through `/v1/admin/*` using your admin token:

```powershell
$env:LICENSE_ADMIN_TOKEN = "…16+ characters…"
$env:LICENSE_URL         = "http://127.0.0.1:8080"   # loopback; see the note below

.\supercopy-license.exe admin status
.\supercopy-license.exe admin products create supercopy --display-name SuperCopy --max-devices 2
.\supercopy-license.exe admin products list
.\supercopy-license.exe admin keys issue --product supercopy --email buyer@example.com --tier pro --max-devices 2
.\supercopy-license.exe admin keys list --product supercopy
.\supercopy-license.exe admin keys list --email buyer@example.com
.\supercopy-license.exe admin keys revoke  <license_uuid> --reason "chargeback"
.\supercopy-license.exe admin keys reseat  <license_uuid> [--device-uuid <uuid>]
.\supercopy-license.exe admin keys erase   <license_uuid>
.\supercopy-license.exe admin releases add --product supercopy --version 1.0.8 `
    --url https://cdn.example.com/SuperCopy-1.0.8.exe --sha256 <64 hex> --channel stable
```

Behaviour worth knowing:

- `admin status` calls `/healthz` and prints the JSON counters (products, licences, active seats,
  signing keys, releases, uptime).
- `keys issue` prints the **sellable key exactly once**; record it or forward it to the customer.
- `keys revoke` takes `--reason`, which is stored and shown on the next `/v1/refresh`.
- `keys reseat` clears the device bindings so a customer can move the licence to a new PC.
- `keys erase` is the GDPR deletion path: the licence row and its activations are removed.
- Every subcommand prints the server's JSON verbatim (pretty-printed), so it composes with `jq`.
- **Transport:** the CLI speaks plain HTTP because the binary has no TLS stack (that is the reverse
  proxy's job). Run it on the server host, or reach the loopback port through a tunnel:

  ```bash
  ssh -L 8080:127.0.0.1:8080 admin@license-host
  # then: LICENSE_URL=http://127.0.0.1:8080
  ```

  Pointing `LICENSE_URL` at an `https://` address is rejected with an explicit message rather than a
  confusing socket error.

## Public key format and what the app embeds

- `public_key`: base64url (no padding) of the DER `SubjectPublicKeyInfo`.
- `public_key_pem`: the same DER as PEM (use this if the client prefers PEM).
- `public_key_fingerprint`: short, stable identifier for support tickets.
- Signature: base64url DER ECDSA over
  `canon_v1|<product>|<license_uuid>|<device_uuid>|<machine_id>|<tier>|<issued_at>|<expires_at>|<grace_days>|<nonce>`
  with SHA-256. The client may also accept raw `r||s`.

The app verifies with Windows CNG (`bcrypt.dll`, ECDSA P-256) — see
`src/platform/activation.rs` in the app and `server/src/client_verify.rs` here for the reference
verification order.

## HTTP API

All endpoints are JSON under `/v1`. Success and *licence refusals* both return `200` with
`valid`/`entitled`; transport problems use the standard codes (`400`, `401`, `404`, `429`, `5xx`).

| Method | Path | Purpose |
|---|---|---|
| GET | `/healthz` | liveness (200 only when the store loaded and a signing key is present) |
| POST | `/v1/activate` | email + device → signed licence blob, or a refusal reason |
| POST | `/v1/refresh` | re-validate a cached `license_uuid` (revocation, expiry, seat re-bind) |
| POST | `/v1/deactivate` | release this device's seat (idempotent) |
| GET | `/v1/update/check` | version + url + sha256, **only** for an entitled licence |
| GET | `/v1/admin/products` | list products (public keys included) |
| POST | `/v1/admin/products` | create a product and its key pair |
| GET | `/v1/admin/keys` | list licences (`?product=`/`?email=` filters) with their activations |
| POST | `/v1/admin/keys` | issue a licence (returns `license_uuid` + sellable key once) |
| POST | `/v1/admin/keys/revoke` | revoke with a stored reason |
| POST | `/v1/admin/keys/reseat` | clear device bindings |
| POST | `/v1/admin/keys/erase` | delete the licence and its activations (GDPR) |
| POST | `/v1/admin/products/rotate-key` | issue a new key pair, keep the old one valid |
| POST | `/v1/admin/releases` | publish an update for `/v1/update/check` |

Refusal reasons: `not_found`, `not_activated`, `revoked`, `expired`, `seat_limit`,
`product_mismatch`, `bad_request`, `rate_limited`, `server_error`. `email_unverified` is reserved —
there is no email-verification flow yet.

`/v1/activate` and `/v1/update/check` are rate limited (`LICENSE_RATE_IP_PER_MIN`,
`LICENSE_RATE_EMAIL_PER_HOUR`) and answer `429` with `Retry-After` when exceeded.

## Data layout, backup and restore

```text
data/
  products.jsonl     one row per product (id, display name, public keys, defaults)
  licenses.jsonl     one row per licence (uuid, email + email_hash, tier, seats, expiry, revocation)
  activations.jsonl  one row per (licence, device) binding with first/last seen
  releases.jsonl     one row per published update (version, channel, url, sha256)
keys/
  <product>/<key_id>.key   private signing key, mode 0600
  <product>/<key_id>.pub   public key (PEM + base64url)
```

- The store is append-only JSON lines with an in-memory index, fsync on write, atomic full rewrite
  (temp + rename) for compaction, and an **exclusive lock** on the data directory so a second
  instance cannot corrupt it.
- Back up `data/` **and** `keys/` together — a restored database without the matching signing key
  cannot answer activations.
- Restore: stop the server, replace both directories, start it, then `admin status` and one test
  activation. Rehearse this before the first sale; an untested backup is a rumour.

## Key rotation

1. `POST /v1/admin/products/rotate-key` (or the CLI equivalent) issues a new key pair for the product.
2. Ship an app release that embeds the **new** public key; the server accepts the previous key during
   the overlap window.
3. Once adoption is high, retire the old key (`retired_at`) and keep a note of when it was retired.

Never regenerate a product's first key without shipping a client update: existing installs would stop
verifying.

## Publishing an update

```powershell
.\supercopy-license.exe admin releases add --product supercopy --version 1.0.8 `
    --url https://cdn.example.com/SuperCopy-1.0.8.exe --sha256 <64 hex> --channel stable
```

`/v1/update/check` validates the licence **before** returning the URL, so only entitled customers can
discover a build. The client verifies `sha256` and the executable is Authenticode-signed as well.
Keep previous versions downloadable for a rollback window.

## Revocation, re-seat and erasure

- **Revoke** (`keys revoke`): the next `/v1/refresh` answers `revoked`; the app keeps working offline
  until its `grace_days` run out, then locks paid features. Refund/chargeback path.
- **Re-seat** (`keys reseat`): the customer replaced a PC; bindings are cleared and the next
  activation on the new machine succeeds without buying another seat.
- **Erase** (`keys erase`): removes the licence and its activations. Support it for data-deletion
  requests; the append-only log keeps no copy beyond what compaction retains.

## Adding a second app

1. `admin products create <new-product> --display-name "…" --max-devices N`.
2. Embed that product's public key in the new app and send `product: "<new-product>"` from it.
3. No new server, no new database: the same process serves both, and a licence for one product is
   rejected by the other (the product id is inside the signed string).

## Deployment

### Docker (recommended)

```bash
cp deploy/env.example .env      # fill in the secrets
docker compose up -d            # server + Caddy TLS in front
docker compose logs -f license
```

`Dockerfile` is multi-stage (Rust build → slim runtime, non-root). `Caddyfile` terminates TLS for
`LICENSE_DOMAIN`; **never expose the plain-HTTP port** of the server itself.

### Linux (systemd)

`deploy/supercopy-license.service` runs the binary as a dedicated user with a hardened unit
(`ProtectSystem=strict`, `ReadWritePaths=` the data directory only). Install paths and the env file
are documented in that unit.

### Windows

`deploy/WINDOWS-SERVICE.md` covers `sc.exe create` and NSSM, including the account permissions the
service needs on `LICENSE_DATA_DIR` and `LICENSE_KEY_DIR`.

## Limitations

- **No TLS in-process.** Terminate it with Caddy/nginx or a cloud load balancer.
- **Single writer.** One instance per data directory (enforced by a lock). No HA, no SQL backend.
- **No email verification** (`email_unverified` is reserved). Anyone who knows a customer's email can
  attempt activation; seat limits and rate limiting are the mitigation. Add verification if abuse
  appears.
- **No admin web UI.** The `admin` CLI covers operations; a browser panel would be a thin wrapper over
  the same `/v1/admin/*` endpoints.
- **Sellable key cannot be re-displayed** (hash only). Reissue instead.
- **Existence oracle.** For an email that has a licence, activation reveals `revoked`/`expired`/
  `seat_limit` (rate limited). Email verification is the real fix.
- Docker and systemd artefacts are reviewed but were not executed on the machine this crate was
  developed on (no Docker/systemd there); the binary itself and its 68 tests run.

## Docs

- `AGENTS.md` — how to build/extend the app this server licenses.
- The app's `docs/function.md` — what the client does and does not implement.
- The `multi-app-license-server` agent skill — the design rationale, threat model and client
  checklist that this crate implements.
