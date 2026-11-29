# Running the licence server as a Windows service

The server is a plain console binary with no installer. Two supported options:
`sc.exe` (built into Windows) or [NSSM](https://nssm.cc/). Both run it under a
dedicated service account; the service account needs write access **only** to
the data and key directories.

The examples assume:

| Thing | Path |
|---|---|
| Binary | `C:\Program Files\SuperCopy License\supercopy-license.exe` |
| Data | `C:\ProgramData\SuperCopyLicense\data` |
| Keys | `C:\ProgramData\SuperCopyLicense\keys` |
| Account | `NT SERVICE\SuperCopyLicense` (virtual account) |

TLS is **not** provided by this binary. Put Caddy, nginx, IIS ARR or a cloud
load balancer in front of it, bind the server to `127.0.0.1:8080`, and let the
proxy publish port 443. Never expose `LICENSE_LISTEN=0.0.0.0:8080` to the
internet.

---

## Option A: `sc.exe`

```powershell
$binary = "C:\Program Files\SuperCopy License\supercopy-license.exe"
$root   = "C:\ProgramData\SuperCopyLicense"

# 1. Directory layout, locked down to the service account + Administrators.
New-Item -ItemType Directory -Force "$root\data", "$root\keys" | Out-Null
icacls $root /inheritance:r /grant:r "Administrators:(OI)(CI)F" | Out-Null
icacls $root /grant:r "SYSTEM:(OI)(CI)F" | Out-Null
# Replace <ACCOUNT> with the real service account (see step 3); the virtual
# account below cannot be granted access before the service exists.
icacls "$root\data" /grant:r "NT SERVICE\SuperCopyLicense:(OI)(CI)M" | Out-Null
icacls "$root\keys" /grant:r "NT SERVICE\SuperCopyLicense:(OI)(CI)M" | Out-Null
# Keys must stay private even from other local users.
icacls "$root\keys" /inheritance:r /grant:r "Administrators:(OI)(CI)F" "SYSTEM:(OI)(CI)F" "NT SERVICE\SuperCopyLicense:(OI)(CI)M" | Out-Null

# 2. Create the service (manual start so we can set the environment first).
sc.exe create SuperCopyLicense binPath= "`"$binary`" serve" start= demand DisplayName= "SuperCopy Licence Server"
sc.exe description SuperCopyLicense "SuperCopy licence/activation and update-entitlement server"

# 3. Service environment. sc.exe cannot set environment variables, so use the
#    registry value that the Service Control Manager reads at start.
$env = @(
  "LICENSE_LISTEN=127.0.0.1:8080",
  "LICENSE_DATA_DIR=$root\data",
  "LICENSE_KEY_DIR=$root\keys",
  "LICENSE_ADMIN_TOKEN=<32+ random chars>",
  "LICENSE_EMAIL_PEPPER=<32+ random chars>",
  "LICENSE_LOG_LEVEL=info",
  "LICENSE_TRUST_PROXY=1"
)
New-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Services\SuperCopyLicense" `
  -Name Environment -PropertyType MultiString -Value $env -Force

# 4. Grant the virtual service account access AFTER the service exists, then
#    restart so the account token picks up the ACL.
icacls "$root" /grant:r "NT SERVICE\SuperCopyLicense:(OI)(CI)RX" | Out-Null
sc.exe start SuperCopyLicense

# 5. Verify.
Invoke-WebRequest http://127.0.0.1:8080/healthz -UseBasicParsing | Select-Object StatusCode, Content
```

Notes:

* Store secrets in the registry value above only if the machine's registry is
  appropriately protected. A secret manager (DPAPI-protected file read at
  startup, or a vault) is better; the server reads env vars only.
* `LICENSE_DATA_DIR` and `LICENSE_KEY_DIR` must be writable by the account:
  `M` (modify) on `data`, and on `keys` if you rotate keys via the API.
* The server exits with code 2 on configuration errors and code 1 on startup
  failures; both are visible in Event Viewer → Windows Logs → Application.

---

## Option B: NSSM (easier env + log handling)

```powershell
nssm install SuperCopyLicense "C:\Program Files\SuperCopy License\supercopy-license.exe" serve
nssm set SuperCopyLicense AppDirectory "C:\Program Files\SuperCopy License"
nssm set SuperCopyLicense AppStdout "C:\ProgramData\SuperCopyLicense\logs\service.log"
nssm set SuperCopyLicense AppStderr "C:\ProgramData\SuperCopyLicense\logs\service.log"
nssm set SuperCopyLicense AppRotateFiles 1
nssm set SuperCopyLicense AppRotateBytes 10485760
nssm set SuperCopyLicense Start SERVICE_AUTO_START

# Environment (multi-string, KEY=VALUE per line)
nssm set SuperCopyLicense AppEnvironmentExtra `
  LICENSE_LISTEN=127.0.0.1:8080 `
  LICENSE_DATA_DIR=C:\ProgramData\SuperCopyLicense\data `
  LICENSE_KEY_DIR=C:\ProgramData\SuperCopyLicense\keys `
  LICENSE_ADMIN_TOKEN=<32+ random chars> `
  LICENSE_EMAIL_PEPPER=<32+ random chars> `
  LICENSE_LOG_LEVEL=info `
  LICENSE_TRUST_PROXY=1

nssm start SuperCopyLicense
nssm status SuperCopyLicense
```

NSSM's `AppExit Default Restart` gives restart-on-failure. Use
`nssm set SuperCopyLicense ObjectName "NT AUTHORITY\NetworkService"` (or a
dedicated local user) if you do not want LocalSystem.

---

## Upgrades

```powershell
sc.exe stop SuperCopyLicense
Copy-Item .\supercopy-license.exe "C:\Program Files\SuperCopy License\supercopy-license.exe" -Force
sc.exe start SuperCopyLicense
Invoke-WebRequest http://127.0.0.1:8080/healthz -UseBasicParsing
```

The process holds an exclusive lock on the data directory, so the old instance
must be stopped before the new one starts. Ctrl-C / service stop drains
connections and releases the lock; if a run is force-killed, the Windows share
lock disappears with the process, so there is no stale lock file to delete.

## Backup

Stop the service (or accept a point-in-time copy of the append-only files) and
copy `data\` **and** `keys\` together. A store without its signing keys cannot
issue licences and `/healthz` will report `degraded`. See the main README for the
restore drill.
