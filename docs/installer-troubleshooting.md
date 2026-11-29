# Installer, permission, and firewall troubleshooting

This page explains the four installation/permission symptoms that can appear on a *single* PC while
other PCs behave normally, how to tell the causes apart, and what to do about each one.

The application itself is `asInvoker`: it never asks for administrator rights to run, copy files, or
open its UI. Only two operations need elevation:

- writing into a protected directory (`C:\Program Files`, `C:\Windows`, `C:\ProgramData`), and
- changing Windows Defender Firewall inbound rules.

Everything else is a per-user operation under `%LOCALAPPDATA%` / `%APPDATA%` and must work without
UAC. A failure there is **not** an elevation problem, even when the message says "access denied".

## Where the evidence lives

| File | Written by | Contents |
|---|---|---|
| `%TEMP%\SuperCopySetup.log` | `SuperCopySetup.exe` / `SuperCopyUninstall.exe` | Every install/uninstall attempt: target path, elevation state, directory state, `create_dir_all` errors with `raw_os_error`, payload/uninstaller copy results, firewall rule result, ownership normalisation |
| `%TEMP%\SuperCopySetup.log` (append) | `SuperCopyUninstall.exe` | Uninstall steps and self-delete scheduling |
| `%TEMP%\SuperCopy-<timestamp>.txt` | `SuperCopy.exe --check-firewall` | Firewall verdict, per-step `HRESULT`, every SuperCopy rule, rule counts |
| `%TEMP%\SuperCopySelfCheck-<timestamp>.txt` | `SuperCopy.exe --self-check` | OS build/edition, elevation, UAC policy, Smart App Control / WDAC state, install-directory state and `icacls` output, firewall dump, LAN addresses |

All three are also printed to the console when the process has a usable stdout handle (for example
from PowerShell). Only a windowed launch with no console falls back to a message box. If `%TEMP%` is
not writable for the running process, the logs fall back to
`%LOCALAPPDATA%\SuperCopy\logs`, then `<exe_dir>\SuperCopyData\logs`.

## Root cause found on this PC: the executable ran at low integrity (Low IL)

A directory can carry a **mandatory integrity label**. Every executable launched from a
low-integrity-labelled folder runs at **Low IL**, even for an administrator account. A low-integrity
process cannot write to `%LOCALAPPDATA%`, `%APPDATA%`, or `%TEMP%` (all medium integrity), and cannot
read Windows Defender Firewall rules reliably.

That single condition explains all three confusing symptoms at once:

- `SuperCopySetup.exe` → `無法建立安裝資料夾 … 存取被拒 (os error 5)` although the folder is
  writable by the user and the account is an administrator;
- `SuperCopy.exe --check-firewall` → `allowed: false` although `Get-NetFirewallRule` shows the rules
  exist (and the *installed* copy, running from `%LOCALAPPDATA%`, reports them fine);
- settings or logs silently failing to save.

Sandbox and launcher tools label their working directories this way. The **folder holding the
executable** decides the level — not the account, the ACL, Defender, or the UAC settings.

Detect it:

```powershell
& .\dist\SuperCopy.exe --self-check
#   integrity: low (0x1000) — low integrity cannot write the user profile; copy the exe to a normal folder
```

Fix: **copy the executable out of the labelled folder** (Desktop, Downloads, `%TEMP%`) and run it
there. Copying does not preserve the integrity label (it lives in the security descriptor, not the
file body), so the copy runs at medium integrity:

```powershell
Copy-Item .\dist\SuperCopySetup.exe "$env:USERPROFILE\Desktop\" -Force
& "$env:USERPROFILE\Desktop\SuperCopySetup.exe"
```

Alternatively, relabel the delivered executable in place — ownership is enough, no elevation:

```powershell
icacls .\dist\SuperCopySetup.exe /setintegritylevel M
```

`build.ps1` now performs that relabel for every `dist\` binary, so a normal build is directly
runnable even from a labelled workspace.

The installer now detects this case and says so instead of suggesting UAC, and both `--self-check`
and `--check-firewall` print the integrity level.

## Symptom 1 — `SuperCopyUninstall.exe` opened the installer

This was the historical behaviour: the installer copied **itself** to `SuperCopyUninstall.exe`, so the
"uninstaller" was the 4 MB installer under another name. The installed uninstaller is now a small
standalone binary (`dist\SuperCopyUninstall.exe`, embedded into the installer at build time); it has
no application payload and always uninstalls, whether it is double-clicked, invoked by the registry
`UninstallString`, or called with `--uninstall`.

- Uninstall from **Settings → Apps → Installed apps**, double-click the uninstaller, or run
  `"%LOCALAPPDATA%\Programs\SuperCopy\SuperCopyUninstall.exe"`.
- After uninstalling, a detached PowerShell child deletes the uninstaller and then the empty
  folder, retrying for up to ten seconds (image release, AV, Explorer handles).
- `--silent` suppresses both confirmation and completion dialogs (useful for scripts);
  `--no-desktop`, `--no-start-menu`, `--no-explorer`, and `--no-register` skip the corresponding
  shell integration / per-user uninstall entry (the verify script below uses all four).
- A copy that is **not** the registered installation (a scratch or portable copy) removes only its
  own files and leaves the shared shortcuts, uninstall entry, and firewall rules alone.

## Symptom 2 — non-elevated install fails with `os error 5` (`存取被拒`)

Check the integrity level first (see the section above): a Low IL launch fails here even though the
folder, ACL, and account are fine.

If the level is medium or higher, `Windows error 5` (`ERROR_ACCESS_DENIED`) can still mean three very
different things. The installer classifies them instead of always suggesting UAC:

| Classification | Meaning | Correct response |
|---|---|---|
| `low_integrity` | The process runs at Low IL, so the user profile is unwritable | Copy the exe to a normal folder and run it there |
| `protected_location` | The target is under `Program Files` / `Windows` / `ProgramData` | UAC relaunch is appropriate |
| `user_location_denied` | A per-user path (`%LOCALAPPDATA%\Programs\…`) is visibly present but refuses writes | Do **not** elevate — repair the folder or pick the default path |
| `transient_lock` | The path is queued for deletion (`STATUS_DELETE_PENDING`), held open, or a file occupies it | Close the holding process and retry; elevation would not help |

A directory whose attributes cannot be read while `create_dir_all` returns 5 is treated as
`transient_lock`, because that is the signature of a pending-delete directory — for example the
folder was just deleted by an uninstall or by hand while Explorer or a running copy still held a
handle.

### Machine-local artefact: an elevated install leaves an administrator-owned folder

`%LOCALAPPDATA%\Programs\SuperCopy` created by an **elevated** install is owned by
`BUILTIN\Administrators` (the inherited DACL still grants the user full control, which is why writes
usually succeed). That ownership is the difference from a PC where the folder was created by the
user's own install. The installer now sets the owner back to the installing user when it runs
elevated (`icacls "<dir>" /setowner "<domain>\<user>"`).

Check the current state:

```powershell
(Get-Acl "$env:LOCALAPPDATA\Programs\SuperCopy") | Select-Object Owner, AreAccessRulesProtected
icacls "$env:LOCALAPPDATA\Programs\SuperCopy"
```

If a non-elevated install still fails there, prefer recreating the folder with normal rights instead
of escalating:

```powershell
# 1. Uninstall first, or delete the folder (it only holds SuperCopy.exe + the uninstaller).
Remove-Item "$env:LOCALAPPDATA\Programs\SuperCopy" -Recurse -Force
# 2. Prove the parent is writable without elevation:
New-Item -ItemType Directory "$env:LOCALAPPDATA\Programs\supercopy-probe" | Out-Null
Remove-Item "$env:LOCALAPPDATA\Programs\supercopy-probe"
# 3. Reinstall non-elevated from a normal (non-admin) prompt.
& .\dist\SuperCopySetup.exe --install-dir "$env:LOCALAPPDATA\Programs\SuperCopy"
```

## Symptom 3 — an administrator-installed copy runs as a standard user and still passes the firewall

That is by design: the firewall rules are machine-wide and persistent, so once they exist, every
later standard-user launch inherits them. The rules are written during an elevated step, never at run
time.

`SuperCopySetup.exe` now adds the **program-agnostic port rules**
(`SuperCopy LAN P2P Ports 53318-53350`, TCP and UDP) whenever it runs elevated, so a normal install
grants the allowance once and later standard-user or portable launches never prompt again.

## Symptom 4 — portable copy cannot pass the firewall even after "fix firewall"

Two independent reasons:

1. **The per-executable rule is path-bound.** `SuperCopy LAN P2P Inbound` names the exact
   `SuperCopy.exe` path that existed when the rule was written. Moving, re-extracting, or copying the
   portable build invalidates it. The program-agnostic port rules are what keep working across paths.
2. **Changing the firewall requires elevation.** A non-admin account, a dismissed UAC prompt, or a
   policy that blocks UAC means no rule can be written — the app can only *ask*.

The one-click fix now reports which of those happened (cancelled, unavailable, or failed with a
code) and prints the manual commands. Manual allow (elevated Command Prompt):

```powershell
netsh advfirewall firewall add rule name="SuperCopy LAN P2P Ports 53318-53350 (TCP)" dir=in action=allow protocol=TCP localport=53318-53350 profile=any
netsh advfirewall firewall add rule name="SuperCopy LAN P2P Ports 53318-53350 (UDP)" dir=in action=allow protocol=UDP localport=53318-53350 profile=any
```

Ground truth (works without elevation):

```powershell
Get-NetFirewallRule | Where-Object DisplayName -like '*SuperCopy*' |
  ForEach-Object {
    $app = ($_ | Get-NetFirewallApplicationFilter).Program
    $port = $_ | Get-NetFirewallPortFilter
    "{0,-46} enabled={1} prof={2} prog='{3}' proto={4} lport='{5}'" -f `
      $_.DisplayName, $_.Enabled, $_.Profile, $app, $port.Protocol, $port.LocalPort
  }
```

`SuperCopy.exe --check-firewall` prints the same verdict through the application's own COM check,
defaults to the configured `lanTcpPort` (override with `--port N`), and writes the log.
`--self-check` adds the machine environment around it.

`scripts\verify-install-firewall.ps1` runs the whole acceptance path without touching the real
install: it copies the setup out of the workspace, silently installs into a scratch folder, checks
both diagnostics, uninstalls through the bare uninstaller file name, and asserts that the folder and
the uninstaller disappear.

```powershell
.\scripts\verify-install-firewall.ps1
.\scripts\verify-install-firewall.ps1 -Keep   # keep the scratch folder and its logs
```

## Machine triage checklist

Run these (read-only) on the PC that misbehaves, then compare with a healthy PC.

```powershell
# OS edition/build and install date
Get-CimInstance Win32_OperatingSystem | Select-Object Caption, Version, BuildNumber, InstallDate

# Security controls that can look like "access denied"
Get-MpComputerStatus | Select-Object RealTimeProtectionEnabled, IsTamperProtected
Get-MpPreference | Select-Object EnableControlledFolderAccess, AttackSurfaceReductionRules_Ids
Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\CI\Policy' |
  Select-Object VerifiedAndReputablePolicyState   # 0 = Smart App Control off

# UAC configuration
Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' |
  Select-Object EnableLUA, ConsentPromptBehaviorAdmin, ConsentPromptBehaviorUser, PromptOnSecureDesktop

# Directory ownership / ACL and the full app report
(Get-Acl "$env:LOCALAPPDATA\Programs\SuperCopy") | Select-Object Owner
& "$env:LOCALAPPDATA\Programs\SuperCopy\SuperCopy.exe" --self-check
```

Interpretation notes:

- **Integrity level first.** `integrity: low (0x1000)` in `--self-check` or `--check-firewall`
  explains most "access denied" reports on this class of machine: the executable was launched from a
  low-integrity-labelled folder. Copy it out and rerun.
- **Smart App Control** (`VerifiedAndReputablePolicyState = 1`) blocks unsigned binaries on freshly
  installed Windows 11. It cannot be turned back on once disabled.
- **Controlled Folder Access** (`EnableControlledFolderAccess = 1`) blocks *untrusted* programs from
  writing to protected folders and is machine-specific by nature.
- A non-default `PromptOnSecureDesktop` / `ConsentPromptBehaviorUser` pair can make elevation prompts
  unusable on a kiosk or locked-down profile.
- WDAC policies under `C:\Windows\System32\CodeIntegrity\CiPolicies\Active` signed by
  `Microsoft Windows` are the default VBS/HVCI set, not a custom block list.

## Code signing and SmartScreen

`dist\` binaries are unsigned unless you sign them:

```powershell
.\sign.ps1          # signs dist\SuperCopy.exe, SuperCopySetup.exe, SuperCopyUninstall.exe, SuperCopyKeyGen.exe
.\build.ps1 -Sign   # build + tests + sign payload, rebuild the installer, sign the installer
```

`build.ps1 -Sign` signs the payload **before** the installer embeds it, then rebuilds and signs the
installer, so both the shipped `SuperCopy.exe` and the copy installed into
`%LOCALAPPDATA%\Programs\SuperCopy` carry a signature.

The repository ships `SuperCopy.pfx`, a **self-signed** certificate (`CN=SuperCopy Open Source`,
password in `sign.ps1`). Signing with it adds an Authenticode signature and, after
`.\install-cert.ps1` on a machine, removes warnings **there**; it does **not** satisfy SmartScreen
elsewhere because the certificate is not publicly trusted. For distribution, sign with a public CA
(preferably EV) code-signing certificate, or publish checksums and accept the "unknown publisher"
prompt.

## Log rotation

`SuperCopySetup.log` rotates to `SuperCopySetup.1.log` once it passes 1 MiB (one previous generation
kept). Timestamped snapshots (`SuperCopy-<stamp>.txt`, `SuperCopySelfCheck-<stamp>.txt`) keep the
newest 20 per name.

## What changed in the installer / CLI

- The installer and both diagnostics report the process **integrity level**, and a low-integrity
  launch gets its own explanation instead of a bare "access denied" or a UAC suggestion.
- The installed uninstaller is a small standalone binary, not a copy of the installer; it removes
  itself and the folder with delayed retries, and leaves shared state alone when it is not the
  registered installation.
- Install failures are classified; only protected locations offer UAC.
- The writability probe runs before `create_dir_all` when the directory already exists, so a locked
  or pending-delete directory is never misreported as "needs administrator".
- Installing elevated adds the firewall port rules and normalises the install-directory owner.
- `SuperCopyUninstall.exe` uninstalls by file name and removes itself afterwards.
- `--check-firewall` never blocks an automated caller; it logs, prints, and only falls back to a
  message box for a windowed launch.
- `netsh` rule names are quoted, so `--remove-firewall` no longer leaves
  `SuperCopy LAN P2P Ports 53318-53350 (TCP)` behind.
- `--self-check` captures the machine environment in one file.
- Diagnostic logs fall back to a writable location when `%TEMP%` is denied.
