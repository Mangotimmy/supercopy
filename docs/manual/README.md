# SuperCopy end-user manual

This folder contains the print-ready end-user manual for SuperCopy 1.0.0 in two
editions:

| File | Edition |
|---|---|
| `SuperCopy-Manual-en.pdf` | English |
| `SuperCopy-Manual-zh-HK.pdf` | Traditional Chinese (Hong Kong) |

Both are A4, have a cover, a table of contents, chapter page breaks, and a running
footer with page numbers. The PDFs are generated from the two HTML sources with a
shared `manual.css`; there are no external images or web fonts.

## Regenerate both PDFs

Requirements on this machine:

- Microsoft Edge at `C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe`
  (Google Chrome is used as a fallback if Edge is absent).
- PowerShell 7 (`pwsh`). The bundled Python is used for the optional PDF check.

Run one command from the repository root:

```powershell
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\manual\make-manual.ps1
```

If your PowerShell execution policy already allows local scripts, this is enough:

```powershell
.\scripts\manual\make-manual.ps1
```

The script:

1. renders each HTML file with headless Edge using
   `--headless=new --disable-gpu --no-pdf-header-footer --print-to-pdf`;
2. deletes a stale PDF first, then waits for a stable, non-empty output;
3. rejects anything that is not a real PDF or is smaller than 60 KiB;
4. runs `scripts/manual/verify-manual.py` to check the page count, the PDF header,
   the running footer on every page, and the absence of raw HTML markers.

The script writes the PDFs next to the HTML sources and prints their sizes and page
counts. It does not touch `src/`, `tests/`, `Cargo.toml`, `build.ps1`, or `dist/`.

## Files

```
docs/manual/
  manual.css                     shared A4 print stylesheet
  SuperCopy-Manual-en.html       English source
  SuperCopy-Manual-zh-HK.html    Traditional Chinese source
  SuperCopy-Manual-en.pdf        generated
  SuperCopy-Manual-zh-HK.pdf     generated
  README.md                      this file

scripts/manual/
  make-manual.ps1                one-command render + verify
  verify-manual.py               page count / footer / text-layer check
```

## Page footers and print settings

The footer is CSS paged-media, not Edge's own header/footer:

```css
@page {
  size: A4;
  margin: 18mm 16mm 20mm;
  @bottom-left  { content: "SuperCopy 1.0.0 · User Manual"; }
  @bottom-right { content: counter(page) " / " counter(pages); }
}
```

`--no-pdf-header-footer` is passed so Edge does not add a second, browser-generated
header. The margin boxes are supported by the Edge build on this machine and were
verified by extracting the text layer from every page (pages 2..N carry the edition
name and `n / N`; the cover intentionally has no footer).

## Editing

- Change the English text in `SuperCopy-Manual-en.html` and the Chinese text in
  `SuperCopy-Manual-zh-HK.html`. Keep the same chapter order and headings so the two
  editions stay parallel.
- Change shared layout, colours, table style, diagrams, or page margins in
  `manual.css`.
- Use the UI wording from `src/ui/i18n.rs` (for example `目標目錄`,
  `檔案已存在時`, `工作線程`, `差異 (大小/日期)`), not a free translation, so the
  manual matches what users see.
- Re-run `make-manual.ps1` after every edit. Do not hand-edit the PDFs.

## Scope and known gaps

The authoritative feature list and limitations for the shipping build are in
[`../function.md`](../function.md) (§5 protocols, §7 known limitations) and
[`../settings-inert-inventory.md`](../settings-inert-inventory.md). If a rendered PDF still
disagrees with those files, `docs/function.md` wins until the manual is regenerated.

The gap-closure cycle landed after the current PDFs were rendered, so the PDFs may still contain
older statements about SFTP/NFSv3, remote-to-remote transfers, the shell verbs/CLI switches or the
settings marked `†`. Re-run `make-manual.ps1` after editing the HTML sources; do not hand-edit the
PDFs. The known limitations that remain are deliberate:

- **FTP/FTPS minimum TLS version.** Capping the maximum at TLS 1.2 works; a minimum of 1.2 with a
  maximum of 1.3 cannot be enforced below 1.3 (Schannel v5 `TLS_PARAMETERS` limitation; the client
  falls back to `SCHANNEL_CRED` v4). Certificate verification is on by default.
- **SFTP host keys are strict.** An unknown host key is refused instead of trusted on first use;
  `SUPERCOPY_SFTP_KNOWN_HOSTS` supplies a known-hosts file. Intended security behaviour.
- **NFSv3 scope.** The native client is TCP-only, uses `AUTH_UNIX`/`AUTH_NULL`, and UID/GID default
  to 0 (`SUPERCOPY_NFS_UID`/`SUPERCOPY_NFS_GID` or `?uid=&gid=` override). Writes are `FILE_SYNC`.
  Mounted NFS shares and SMB/UNC paths keep using the Windows redirector.
- **Explorer default drag & drop / Windows 11 compact menu.** A registry-only integration cannot
  take over Explorer's default drop handling or join the Windows 11 compact menu (that needs the
  shell-extension DLL); the Settings checkbox is disabled with that reason.


## Verification performed

- Both PDFs: `%PDF-` header, larger than 60 KiB (English 40 pages, Chinese 39 pages).
- Running footer present on every page after the cover in both editions.
- Text layer contains the chapter headings and no `<div`/`</div>`/`&amp;`/`&lt;`/`<!--`
  markers.
- `make-manual.ps1` was run after deleting both PDFs, and both were recreated and
  verified.

Last updated: 11 November 2026.
