//! Same-Port HTTP Browser Download Fallback & Pure-Rust QR Code Encoder
//! (`src/net_transfer/http_fallback.rs`).
//!
//! Zero external crates; 100% Windows 7 SP1+ compatible.
//!
//! 1. **Same-Port HTTP Fallback**: When a browser (iPhone / iPad / macOS / locked-down corporate
//!    PC) connects to SuperCopy's Share-Code / Cloudflare Tunnel TCP port and sends `GET ` or
//!    `HEAD`, SuperCopy peeks the first 4 bytes and serves an embedded `< 3 KB` HTML download
//!    page plus streaming `GET /download/<file_id>` with HTTP `Range` support (strictly read-only,
//!    file-ID indexed so path traversal is impossible).
//! 2. **Pure-Rust ISO/IEC 18004 QR Code Matrix Generator**: Byte-mode QR encoder (Versions 1–10,
//!    EC Level L, up to 271 bytes) producing a boolean [`QrMatrix`] ready for Direct2D
//!    `FillRectangle` rendering or inline SVG output.

use crate::net_transfer::protocol::ManifestFileEntry;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Live activity state of a browser or P2P visitor connected to a P2P Share session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareVisitorState {
    Viewing,
    Downloading(String),
    Completed(String),
    P2pPeer,
}

/// Snapshot of one connected browser/P2P visitor shown in the Desktop `ShareCodeShow` modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareVisitorInfo {
    pub ip: String,
    pub device: String,
    pub browser: String,
    pub state: ShareVisitorState,
    pub last_seen_epoch: u64,
    pub blocked: bool,
}

#[derive(Debug, Clone)]
struct VisitorRecord {
    ip: String,
    device: String,
    browser: String,
    state: ShareVisitorState,
    last_seen_epoch: u64,
    blocked: bool,
    kicked: bool,
    kick_gen: u64,
}

/// Thread-safe registry of live browser visitors & P2P peers connected to a Share session.
#[derive(Default)]
pub struct ShareVisitorRegistry {
    inner: Mutex<BTreeMap<String, VisitorRecord>>,
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl ShareVisitorRegistry {
    pub fn record(&self, ip: &str, user_agent: &str, state: ShareVisitorState) -> u64 {
        let (device, browser) = if matches!(state, ShareVisitorState::P2pPeer) && user_agent.is_empty() {
            ("SuperCopy".to_owned(), "P2P".to_owned())
        } else {
            crate::net_transfer::web_remote::parse_user_agent_device(user_agent)
        };
        let now = now_epoch_secs();
        let Ok(mut map) = self.inner.lock() else {
            return 0;
        };
        let rec = map.entry(ip.to_owned()).or_insert_with(|| VisitorRecord {
            ip: ip.to_owned(),
            device: device.clone(),
            browser: browser.clone(),
            state: state.clone(),
            last_seen_epoch: now,
            blocked: false,
            kicked: false,
            kick_gen: 0,
        });
        if !user_agent.trim().is_empty() || matches!(state, ShareVisitorState::P2pPeer) {
            rec.device = device;
            rec.browser = browser;
        }
        rec.state = state;
        rec.last_seen_epoch = now;
        rec.kick_gen
    }

    pub fn is_blocked(&self, ip: &str) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|m| m.get(ip).map(|r| r.blocked))
            .unwrap_or(false)
    }

    pub fn is_kicked(&self, ip: &str) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|m| m.get(ip).map(|r| r.kicked))
            .unwrap_or(false)
    }

    pub fn is_denied(&self, ip: &str) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|m| m.get(ip).map(|r| r.blocked || r.kicked))
            .unwrap_or(false)
    }

    pub fn is_kicked_or_blocked(&self, ip: &str, expected_gen: u64) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|m| m.get(ip).map(|r| r.blocked || r.kicked || r.kick_gen != expected_gen))
            .unwrap_or(false)
    }

    pub fn kick(&self, ip: &str) {
        if let Ok(mut map) = self.inner.lock() {
            if let Some(rec) = map.get_mut(ip) {
                rec.kicked = true;
                rec.kick_gen = rec.kick_gen.wrapping_add(1);
            }
        }
    }

    pub fn set_blocked(&self, ip: &str, blocked: bool) {
        if let Ok(mut map) = self.inner.lock() {
            let now = now_epoch_secs();
            let rec = map.entry(ip.to_owned()).or_insert_with(|| VisitorRecord {
                ip: ip.to_owned(),
                device: "Device".to_owned(),
                browser: "Browser".to_owned(),
                state: ShareVisitorState::Viewing,
                last_seen_epoch: now,
                blocked,
                kicked: false,
                kick_gen: 0,
            });
            rec.blocked = blocked;
            if blocked {
                rec.kick_gen = rec.kick_gen.wrapping_add(1);
            } else {
                rec.kicked = false;
            }
        }
    }

    pub fn snapshot(&self) -> Vec<ShareVisitorInfo> {
        let Ok(map) = self.inner.lock() else {
            return Vec::new();
        };
        let mut out: Vec<ShareVisitorInfo> = map
            .values()
            .map(|r| ShareVisitorInfo {
                ip: r.ip.clone(),
                device: r.device.clone(),
                browser: r.browser.clone(),
                state: r.state.clone(),
                last_seen_epoch: r.last_seen_epoch,
                blocked: r.blocked,
            })
            .collect();
        out.sort_by(|a, b| b.last_seen_epoch.cmp(&a.last_seen_epoch));
        out
    }
}

/// Maximum bytes read from an incoming HTTP request header (Anti-DoS cap).
pub const MAX_HTTP_HEADER_BYTES: usize = 8 * 1024;
/// Streaming buffer size for HTTP file downloads (`256 KiB`).
const HTTP_STREAM_BUF_BYTES: usize = 256 * 1024;

/// Returns `true` when the first 4 peeked bytes of an incoming TCP stream look like an HTTP
/// browser request (`GET `, `HEAD`, or `OPTI` for `OPTIONS`) rather than SuperCopy's binary frames.
#[inline]
pub fn is_http_request_prefix(prefix: &[u8; 4]) -> bool {
    prefix == b"GET " || prefix == b"HEAD" || prefix == b"OPTI"
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn sanitize_http_download_filename(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or("file.bin");
    let clean: String = leaf
        .chars()
        .filter(|&c| {
            !matches!(c, '"' | '\\' | '/' | '\r' | '\n' | ';') && (c as u32) >= 0x20
        })
        .collect();
    if clean.is_empty() {
        "file.bin".to_owned()
    } else {
        clean
    }
}

/// Formats an RFC 5987 `Content-Disposition` attachment header preserving UTF-8/CJK filenames
/// across Chrome, Safari, Edge, and Firefox while keeping an ASCII-safe fallback.
pub fn content_disposition_attachment(raw_name: &str) -> String {
    let clean = sanitize_http_download_filename(raw_name);
    let ascii_fallback: String = clean
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ascii_clean = if ascii_fallback.trim_matches('_').is_empty() {
        "file.bin".to_owned()
    } else {
        ascii_fallback
    };
    let mut pct = String::with_capacity(clean.len() * 3);
    for &b in clean.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            pct.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut pct, "%{b:02X}");
        }
    }
    format!("attachment; filename=\"{ascii_clean}\"; filename*=UTF-8''{pct}")
}

/// Extracts the real client IP from `CF-Connecting-IP` or `X-Forwarded-For` when traffic arrives
/// through a local proxy (`cloudflared` / Bore loopback), falling back to `socket_peer_ip`.
pub fn resolve_forwarded_client_ip(headers: &str, socket_peer_ip: &str) -> String {
    let is_loopback = socket_peer_ip == "127.0.0.1"
        || socket_peer_ip == "::1"
        || socket_peer_ip.starts_with("127.");
    if is_loopback {
        for target_hdr in ["cf-connecting-ip", "x-forwarded-for"] {
            for line in headers.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case(target_hdr) {
                        let first = v.split(',').next().unwrap_or("").trim();
                        if !first.is_empty() && first.len() <= 64 {
                            return first.to_owned();
                        }
                    }
                }
            }
        }
    }
    socket_peer_ip.to_owned()
}

fn json_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn format_human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Computes an integer module size and a standards-compliant quiet zone for a QR drawn inside
/// `card_w` pixels.
///
/// `cell = floor(card_w / (size + 8))` and the white margin is 4 modules on each side (ISO/IEC
/// 18004 quiet zone). The renderer previously used a fixed 6 px margin (≈2 modules) with a
/// fractional module size, which made phone scanners fail on screen.
pub fn qr_cell_and_quiet(card_w: f32, size: usize) -> (f32, f32) {
    if size == 0 || !card_w.is_finite() || card_w < 16.0 {
        return (1.0, 4.0);
    }
    let cell = (card_w / (size as f32 + 8.0)).floor().max(1.0);
    (cell, cell * 4.0)
}

/// Renders a modern dark/light-aware, 6-language localized HTML download index listing all
/// currently shared files.
pub fn render_download_index_html(files: &[(ManifestFileEntry, PathBuf)]) -> String {
    let default_lang = crate::ui::i18n::current_language().code();
    let mut rows = String::new();
    for (entry, _) in files {
        rows.push_str(&format!(
            "<tr><td class=\"n\">{}</td><td class=\"s\">{}</td><td class=\"a\"><a class=\"b\" data-i18n=\"dl\" href=\"/download/{}\">Download</a></td></tr>",
            html_escape(&entry.relative_path),
            format_human_size(entry.size),
            entry.file_id,
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"3\" class=\"e\" data-i18n=\"empty\">Waiting for sender to add files... Refresh in a moment.</td></tr>");
    }
    format!(
        r##"<!doctype html><html lang="{default_lang}" data-default-lang="{default_lang}"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>SuperCopy Direct Share</title><style>
:root{{color-scheme:dark light;--bg:#0b0d12;--card:#141821;--line:rgba(255,255,255,.10);--ink:#f2f5fa;--muted:#9aa4b5;--acc:#0ea5e9;--acc-h:#38bdf8;--surf:#1c2230;--thumb:rgba(255,255,255,.22)}}
@media(prefers-color-scheme:light){{:root{{--bg:#f4f6fa;--card:#ffffff;--line:rgba(15,23,42,.10);--ink:#111827;--muted:#64748b;--acc:#0284c7;--acc-h:#0369a1;--surf:#eef2f7;--thumb:rgba(15,23,42,.24)}}}}
*{{box-sizing:border-box;scrollbar-width:thin;scrollbar-color:var(--thumb) transparent}}
*::-webkit-scrollbar{{width:7px;height:7px}}*::-webkit-scrollbar-thumb{{background:var(--thumb);border-radius:999px}}
body{{margin:0;padding:24px 16px;font:14px/1.5 -apple-system,"Segoe UI","Microsoft JhengHei UI","Microsoft YaHei UI","Yu Gothic UI",sans-serif;background:var(--bg);color:var(--ink)}}
.c{{max-width:780px;margin:0 auto;background:var(--card);border:1px solid var(--line);border-radius:16px;padding:20px;box-shadow:0 10px 30px rgba(0,0,0,.18)}}
.top{{display:flex;justify-content:space-between;align-items:center;gap:12px;flex-wrap:wrap;margin-bottom:6px}}
h1{{margin:0;font-size:20px;font-weight:650}}p{{margin:0 0 16px;color:var(--muted);font-size:13px}}
select{{padding:5px 10px;border-radius:999px;border:1px solid var(--line);background:var(--surf);color:var(--ink);font:inherit;font-size:12px;cursor:pointer}}
select:hover{{border-color:var(--acc)}}
table{{width:100%;border-collapse:collapse}}td{{padding:11px 8px;border-top:1px solid var(--line)}}
.n{{word-break:break-all;font-weight:500}}.s{{white-space:nowrap;color:var(--muted);text-align:right;font-variant-numeric:tabular-nums}}.a{{text-align:right;white-space:nowrap}}
.b{{display:inline-block;padding:7px 14px;border-radius:9px;background:linear-gradient(180deg,var(--acc-h),var(--acc));color:#fff;text-decoration:none;font-weight:600;transition:filter .15s,transform .12s}}
.b:hover{{filter:brightness(1.08)}}.b:active{{transform:scale(.97)}}
.e{{text-align:center;color:var(--muted);padding:26px}}
</style></head><body><div class="c">
<div class="top"><h1 data-i18n="title">SuperCopy Direct Share</h1>
<select id="ls" aria-label="Language" onchange="setL(this.value)">
<option value="en">EN</option><option value="zh-TW">繁體 (台灣)</option><option value="zh-HK">繁體 (香港)</option><option value="zh-CN">简体中文</option><option value="ja">日本語</option><option value="de">Deutsch</option>
</select></div>
<p data-i18n="sub">Browser direct download mode (no app required). Click any file to download directly.</p>
<p><a class=b href=/archive/zip>ZIP</a> <a class=b href=/archive/7z>7-Zip</a></p>
<table>{rows}</table></div>
<script>
const D={{
en:{{title:'SuperCopy Direct Share',sub:'Browser direct download mode (no app required). Click any file to download directly.',dl:'Download',empty:'Waiting for sender to add files... Refresh in a moment.'}},
'zh-TW':{{title:'SuperCopy 直接分享',sub:'瀏覽器直連下載模式（無需安裝 App），點擊任一檔案即可開始下載。',dl:'下載',empty:'等待傳送端加入檔案中… 請稍後重新整理。'}},
'zh-HK':{{title:'SuperCopy 直接分享',sub:'瀏覽器直連下載模式（無需安裝 App），點擊任一檔案即可開始下載。',dl:'下載',empty:'等待傳送端加入檔案中… 請稍後重新整理。'}},
'zh-CN':{{title:'SuperCopy 直接分享',sub:'浏览器直连下载模式（无需安装应用），点击任意文件即可直接下载。',dl:'下载',empty:'等待发送端添加文件… 请稍后刷新。'}},
ja:{{title:'SuperCopy ダイレクト共有',sub:'ブラウザ直接ダウンロードモード（アプリ不要）。ファイルをクリックしてダウンロードできます。',dl:'ダウンロード',empty:'送信側のファイル追加を待機中… しばらくして更新してください。'}},
de:{{title:'SuperCopy Direktfreigabe',sub:'Browser-Direktdownload (keine App erforderlich). Zum Herunterladen auf eine Datei klicken.',dl:'Herunterladen',empty:'Warte auf Dateien vom Absender… Bitte kurz aktualisieren.'}}
}};
function nl(c){{c=String(c||'').toLowerCase();if(c.startsWith('zh-tw'))return'zh-TW';if(c.startsWith('zh-hk'))return'zh-HK';if(c.startsWith('zh'))return'zh-CN';if(c.startsWith('ja'))return'ja';if(c.startsWith('de'))return'de';return'en';}}
function esc(s){{return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');}}
function setL(c){{const l=nl(c);localStorage.setItem('sc_dl_lang',l);document.getElementById('ls').value=l;const m=D[l]||D.en;document.querySelectorAll('[data-i18n]').forEach(e=>{{const k=e.getAttribute('data-i18n');if(m[k])e.textContent=m[k];}});}}
setL(localStorage.getItem('sc_dl_lang')||document.documentElement.getAttribute('data-default-lang')||navigator.language||'en');
let lastSig='';
async function pollFiles(){{try{{const r=await fetch('/api/files',{{cache:'no-store'}});if(r.status===403){{document.body.innerHTML='<div class="c e"><h2>Access Denied</h2><p>Disconnected or blocked by host.</p></div>';return;}}if(!r.ok)return;const d=await r.json();const sig=JSON.stringify(d.files||[]);if(sig===lastSig)return;lastSig=sig;const tb=document.querySelector('tbody');if(!tb)return;const l=localStorage.getItem('sc_dl_lang')||'en';const m=D[l]||D.en;if(!d.files||!d.files.length){{tb.innerHTML='<tr><td colspan="3" class="e" data-i18n="empty">'+esc(m.empty)+'</td></tr>';return;}}tb.innerHTML=d.files.map(f=>'<tr><td class="n">'+esc(f.name)+'</td><td class="s">'+esc(f.size)+'</td><td class="a"><a class="b" data-i18n="dl" href="/download/'+f.id+'">'+esc(m.dl)+'</a></td></tr>').join('');}}catch(_e){{}}}}
setInterval(pollFiles,3000);
</script></body></html>"##
    )
}

/// Parses an optional HTTP `Range: bytes=start-end` header against `file_size`.
fn parse_byte_range(headers: &str, file_size: u64) -> Option<(u64, u64)> {
    if file_size == 0 {
        return None;
    }
    for line in headers.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("range:") {
            let spec = rest.trim().strip_prefix("bytes=")?;
            let first_range = spec.split(',').next()?.trim();
            let (start_s, end_s) = first_range.split_once('-')?;
            if start_s.is_empty() {
                // Suffix range: bytes=-500
                let suffix: u64 = end_s.parse().ok()?;
                if suffix == 0 {
                    return None;
                }
                let start = file_size.saturating_sub(suffix);
                return Some((start, file_size - 1));
            }
            let start: u64 = start_s.parse().ok()?;
            if start >= file_size {
                return None;
            }
            let end = if end_s.is_empty() {
                file_size - 1
            } else {
                end_s.parse::<u64>().ok()?.min(file_size - 1)
            };
            if start <= end {
                return Some((start, end));
            }
        }
    }
    None
}

/// Handles a single read-only HTTP/1.1 `GET` / `HEAD` browser request on the Share-Code port.
pub fn serve_http_fallback_request(
    stream: &mut TcpStream,
    files: &[(ManifestFileEntry, PathBuf)],
) -> Result<(), String> {
    serve_http_fallback_request_with_registry(stream, files, None, None)
}

/// Serves one HTTP/1.1 request while optionally tracking live browser visitors and honoring kicks/blocks.
pub fn serve_http_fallback_request_with_registry(
    stream: &mut TcpStream,
    files: &[(ManifestFileEntry, PathBuf)],
    peer_ip: Option<&str>,
    registry: Option<&ShareVisitorRegistry>,
) -> Result<(), String> {
    serve_http_fallback_request_full(stream, files, peer_ip, registry, None)
}

/// Serves one HTTP/1.1 request with visitor tracking, kick/block enforcement, real forwarded IP
/// resolution (`CF-Connecting-IP` / `X-Forwarded-For`), and cooperative cancellation.
pub fn serve_http_fallback_request_full(
    stream: &mut TcpStream,
    files: &[(ManifestFileEntry, PathBuf)],
    peer_ip: Option<&str>,
    registry: Option<&ShareVisitorRegistry>,
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let socket_ip = peer_ip
        .map(str::to_owned)
        .or_else(|| stream.peer_addr().ok().map(|a| a.ip().to_string()))
        .unwrap_or_else(|| "unknown".to_owned());
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));

    let mut req_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 512];
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Ok(());
        }
        let n = stream
            .read(&mut chunk)
            .map_err(|e| format!("HTTP fallback read error: {e}"))?;
        if n == 0 {
            return Ok(());
        }
        req_buf.extend_from_slice(&chunk[..n]);
        if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if req_buf.len() >= MAX_HTTP_HEADER_BYTES {
            let _ = stream.write_all(
                b"HTTP/1.1 431 Request Header Fields Too Large\r\nConnection: close\r\n\r\n",
            );
            return Ok(());
        }
    }

    let req_text = String::from_utf8_lossy(&req_buf);
    let resolved_ip = resolve_forwarded_client_ip(&req_text, &socket_ip);
    if let Some(reg) = registry {
        if reg.is_denied(&resolved_ip) || reg.is_denied(&socket_ip) {
            let body = if reg.is_blocked(&resolved_ip) || reg.is_blocked(&socket_ip) {
                "<!doctype html><html><body style=\"font-family:sans-serif;text-align:center;padding:48px\"><h2>403 Forbidden</h2><p>Access blocked by host.</p></body></html>"
            } else {
                "<!doctype html><html><body style=\"font-family:sans-serif;text-align:center;padding:48px\"><h2>403 Disconnected</h2><p>Disconnected by host.</p></body></html>"
            };
            let hdr = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
            return Ok(());
        }
    }
    let first_line = req_text.lines().next().unwrap_or("");
    let user_agent = req_text
        .lines()
        .skip(1)
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.eq_ignore_ascii_case("user-agent") {
                Some(v.trim())
            } else {
                None
            }
        })
        .unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path_only = raw_target.split('?').next().unwrap_or("/");

    if method == "OPTIONS" {
        let _ = stream.write_all(
            b"HTTP/1.1 204 No Content\r\nAllow: GET, HEAD, OPTIONS\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        );
        let _ = stream.flush();
        return Ok(());
    }
    if method != "GET" && method != "HEAD" {
        let _ = stream.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nAllow: GET, HEAD, OPTIONS\r\nConnection: close\r\n\r\n",
        );
        return Ok(());
    }
    let is_head = method == "HEAD";

    if path_only == "/api/files" {
        let mut items = Vec::with_capacity(files.len());
        for (entry, _) in files {
            items.push(format!(
                "{{\"id\":{},\"name\":\"{}\",\"size\":\"{}\"}}",
                entry.file_id,
                json_escape_str(&entry.relative_path),
                format_human_size(entry.size),
            ));
        }
        let json = format!("{{\"files\":[{}]}}", items.join(","));
        let hdr = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            json.len()
        );
        let _ = stream.write_all(hdr.as_bytes());
        if !is_head {
            let _ = stream.write_all(json.as_bytes());
        }
        let _ = stream.flush();
        return Ok(());
    }

    if path_only == "/" || path_only == "/index.html" {
        if let Some(reg) = registry {
            reg.record(&resolved_ip, user_agent, ShareVisitorState::Viewing);
        }
        let html = render_download_index_html(files);
        let hdr = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            html.len()
        );
        stream
            .write_all(hdr.as_bytes())
            .map_err(|e| format!("HTTP index header write: {e}"))?;
        if !is_head {
            stream
                .write_all(html.as_bytes())
                .map_err(|e| format!("HTTP index body write: {e}"))?;
        }
        let _ = stream.flush();
        return Ok(());
    }

    if let Some(format) = match path_only {
        "/archive/zip" => Some(super::transfer_archive::Format::Zip),
        "/archive/7z" => Some(super::transfer_archive::Format::SevenZip),
        _ => None,
    } {
        use std::sync::atomic::AtomicBool;
        static PACKING: AtomicBool = AtomicBool::new(false);
        let name = format!("SuperCopy.{}", format.extension());
        if is_head {
            let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                content_disposition_attachment(&name));
            return stream.write_all(response.as_bytes()).map_err(|e| e.to_string());
        }
        if PACKING.swap(true, Ordering::AcqRel) {
            let _ = stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 5\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return Ok(());
        }
        struct PackSlot;
        impl Drop for PackSlot {
            fn drop(&mut self) { PACKING.store(false, Ordering::Release); }
        }
        let slot = PackSlot;
        let generation = registry.map(|reg| reg.record(&resolved_ip, user_agent,
            ShareVisitorState::Downloading(name.clone()))).unwrap_or(0);
        let cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
            || registry.is_some_and(|reg| reg.is_kicked_or_blocked(&resolved_ip, generation));
        let archive = match super::transfer_archive::pack(files, &std::env::temp_dir(),
            "SuperCopy", format, &cancelled) {
            Ok(archive) => archive,
            Err(error) => {
                let _ = stream.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return Err(error);
            }
        };
        drop(slot);
        let mut file = File::open(&archive.path).map_err(|e| e.to_string())?;
        let length = file.metadata().map_err(|e| e.to_string())?.len();
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: {}\r\nContent-Length: {length}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            content_disposition_attachment(&name));
        stream.write_all(response.as_bytes()).map_err(|e| e.to_string())?;
        let mut buffer = vec![0; HTTP_STREAM_BUF_BYTES];
        let mut remaining = length;
        while remaining > 0 && !cancelled() {
            let want = remaining.min(buffer.len() as u64) as usize;
            let n = file.read(&mut buffer[..want]).map_err(|e| e.to_string())?;
            if n == 0 { return Err("Prepared archive was truncated".into()); }
            stream.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
            remaining -= n as u64;
        }
        if remaining == 0 {
            if let Some(reg) = registry {
                reg.record(&resolved_ip, user_agent, ShareVisitorState::Completed(name));
            }
        }
        return stream.flush().map_err(|e| e.to_string());
    }

    if let Some(id_str) = path_only.strip_prefix("/download/") {
        if let Ok(file_id) = id_str.parse::<u32>() {
            if let Some((entry, abs_path)) = files.iter().find(|(e, _)| e.file_id == file_id) {
                let mut file = File::open(abs_path)
                    .map_err(|e| format!("Open shared file {:?}: {e}", abs_path))?;
                let file_size = file.metadata().map(|m| m.len()).unwrap_or(entry.size);
                let safe_name = sanitize_http_download_filename(&entry.relative_path);
                let my_gen = registry
                    .map(|reg| {
                        reg.record(
                            &resolved_ip,
                            user_agent,
                            ShareVisitorState::Downloading(safe_name.clone()),
                        )
                    })
                    .unwrap_or(0);

                let (status_line, start, end, content_range_hdr) =
                    if let Some((s, e)) = parse_byte_range(&req_text, file_size) {
                        (
                            "HTTP/1.1 206 Partial Content",
                            s,
                            e,
                            format!("Content-Range: bytes {s}-{e}/{file_size}\r\n"),
                        )
                    } else {
                        (
                            "HTTP/1.1 200 OK",
                            0u64,
                            file_size.saturating_sub(1),
                            String::new(),
                        )
                    };
                let to_send = if file_size == 0 {
                    0
                } else {
                    end - start + 1
                };
                let disposition = content_disposition_attachment(&entry.relative_path);
                let hdr = format!(
                    "{status_line}\r\nContent-Type: application/octet-stream\r\nContent-Disposition: {disposition}\r\nAccept-Ranges: bytes\r\n{content_range_hdr}Content-Length: {to_send}\r\nConnection: close\r\n\r\n"
                );
                stream
                    .write_all(hdr.as_bytes())
                    .map_err(|e| format!("HTTP file header write: {e}"))?;
                if !is_head && to_send > 0 {
                    if start > 0 {
                        file.seek(SeekFrom::Start(start))
                            .map_err(|e| format!("Seek range start: {e}"))?;
                    }
                    let mut buf = vec![0u8; HTTP_STREAM_BUF_BYTES];
                    let mut remaining = to_send;
                    let mut aborted = false;
                    while remaining > 0 {
                        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            aborted = true;
                            break;
                        }
                        if let Some(reg) = registry {
                            if reg.is_kicked_or_blocked(&resolved_ip, my_gen) {
                                aborted = true;
                                break;
                            }
                        }
                        let want = (remaining as usize).min(buf.len());
                        let n = file
                            .read(&mut buf[..want])
                            .map_err(|e| format!("Read shared file: {e}"))?;
                        if n == 0 {
                            break;
                        }
                        stream
                            .write_all(&buf[..n])
                            .map_err(|e| format!("Write HTTP body: {e}"))?;
                        remaining -= n as u64;
                    }
                    if !aborted {
                        if let Some(reg) = registry {
                            reg.record(
                                &resolved_ip,
                                user_agent,
                                ShareVisitorState::Completed(safe_name),
                            );
                        }
                    }
                }
                let _ = stream.flush();
                return Ok(());
            }
        }
    }

    let _ = stream.write_all(
        b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found",
    );
    let _ = stream.flush();
    Ok(())
}

// =================================================================================================
// Pure-Rust ISO/IEC 18004 QR Code Matrix Generator (Byte Mode, Versions 1..=10, EC Level L)
// =================================================================================================

/// Square boolean QR matrix ready for Direct2D `FillRectangle` rendering or SVG export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub version: u8,
    pub size: usize,
    /// Row-major `size * size` modules (`true` = dark module, `false` = light module).
    pub modules: Vec<bool>,
}

impl QrMatrix {
    #[inline]
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }

    /// Renders this QR matrix as a crisp standalone SVG string (for HTML or preview export).
    pub fn to_svg(&self, module_px: usize, quiet_zone: usize) -> String {
        let total = (self.size + quiet_zone * 2) * module_px;
        let mut svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total} {total}\" shape-rendering=\"crispEdges\">\
<rect width=\"100%\" height=\"100%\" fill=\"#fff\"/><path fill=\"#000\" d=\""
        );
        for y in 0..self.size {
            for x in 0..self.size {
                if self.get(x, y) {
                    let px = (x + quiet_zone) * module_px;
                    let py = (y + quiet_zone) * module_px;
                    svg.push_str(&format!("M{px},{py}h{module_px}v{module_px}h-{module_px}z"));
                }
            }
        }
        svg.push_str("\"/></svg>");
        svg
    }
}

/// Version parameters for ISO/IEC 18004 EC Level L, Versions 1..=10:
/// `(total_codewords, ec_codewords_per_block, group1_blocks, group1_data_cw, group2_blocks, group2_data_cw)`
const QR_V1_10_LEVEL_L: [(usize, usize, usize, usize, usize, usize); 10] = [
    (26, 7, 1, 19, 0, 0),      // V1  (21x21, max 17 bytes)
    (44, 10, 1, 34, 0, 0),     // V2  (25x25, max 32 bytes)
    (70, 15, 1, 55, 0, 0),     // V3  (29x29, max 53 bytes)
    (100, 20, 1, 80, 0, 0),    // V4  (33x33, max 78 bytes)
    (134, 26, 1, 108, 0, 0),   // V5  (37x37, max 106 bytes)
    (172, 18, 2, 68, 0, 0),    // V6  (41x41, max 134 bytes)
    (196, 20, 2, 78, 0, 0),    // V7  (45x45, max 154 bytes)
    (242, 24, 2, 97, 0, 0),    // V8  (49x49, max 192 bytes)
    (292, 30, 2, 116, 0, 0),   // V9  (53x53, max 230 bytes)
    (346, 18, 2, 68, 2, 69),   // V10 (57x57, max 271 bytes)
];

const QR_ALIGNMENT_CENTERS: [&[usize]; 10] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
    &[6, 22, 38],
    &[6, 24, 42],
    &[6, 26, 46],
    &[6, 28, 50],
];

/// Precomputed 15-bit BCH format info strings for EC Level L (`01`), Masks `0..=7`.
const QR_FORMAT_BITS_L: [u16; 8] = [
    0x77C4, 0x72F3, 0x7DAA, 0x789D, 0x662F, 0x6318, 0x6C41, 0x6976,
];

/// Precomputed 18-bit BCH version info strings for Versions 7..=10.
const QR_VERSION_BITS_7_10: [u32; 4] = [0x07C94, 0x085BC, 0x09A99, 0x0A4D3];

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1D; // GF(2^8) primitive poly 0x11D
        }
        b >>= 1;
    }
    res
}

fn rs_generator_poly(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root = 1u8;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &coeff) in poly.iter().enumerate() {
            next[i] ^= coeff;
            next[i + 1] ^= gf_mul(coeff, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let gen = rs_generator_poly(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= gf_mul(gen[i + 1], factor);
        }
    }
    rem
}

/// Encodes UTF-8 `text` into a standard scannable ISO/IEC 18004 QR Code matrix (EC Level L).
pub fn encode_qr_code(text: &str) -> Result<QrMatrix, String> {
    let bytes = text.as_bytes();
    // Choose smallest version 1..=10 whose Byte-mode capacity fits `bytes.len()`.
    let mut chosen_ver = None;
    for v_idx in 0..QR_V1_10_LEVEL_L.len() {
        let (_, _, g1_b, g1_d, g2_b, g2_d) = QR_V1_10_LEVEL_L[v_idx];
        let total_data_cw = g1_b * g1_d + g2_b * g2_d;
        let char_count_bits = if v_idx + 1 <= 9 { 8 } else { 16 };
        let header_bits = 4 + char_count_bits;
        let max_bytes = (total_data_cw * 8 - header_bits) / 8;
        if bytes.len() <= max_bytes {
            chosen_ver = Some((v_idx + 1, total_data_cw));
            break;
        }
    }
    let Some((version, total_data_cw)) = chosen_ver else {
        return Err(format!(
            "QR payload too long ({} bytes; max 271 bytes for V10-L)",
            bytes.len()
        ));
    };

    // 1. Build bit stream: Mode 0100 (Byte), Char Count, Data Bytes, Terminator, Pad Bytes.
    let mut bits: Vec<bool> = Vec::with_capacity(total_data_cw * 8);
    let push_bits = |bits: &mut Vec<bool>, val: usize, count: usize| {
        for shift in (0..count).rev() {
            bits.push(((val >> shift) & 1) != 0);
        }
    };
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, bytes.len(), if version <= 9 { 8 } else { 16 });
    for &b in bytes {
        push_bits(&mut bits, b as usize, 8);
    }
    let max_bits = total_data_cw * 8;
    let term = (max_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut data_cw = Vec::with_capacity(total_data_cw);
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | (bit as u8);
        }
        data_cw.push(byte);
    }
    let pad_cycle = [0xECu8, 0x11u8];
    let mut pad_i = 0usize;
    while data_cw.len() < total_data_cw {
        data_cw.push(pad_cycle[pad_i & 1]);
        pad_i += 1;
    }

    // 2. Split into RS blocks, compute EC codewords, and interleave.
    let (_, ec_len, g1_b, g1_d, g2_b, g2_d) = QR_V1_10_LEVEL_L[version - 1];
    let mut blocks: Vec<&[u8]> = Vec::with_capacity(g1_b + g2_b);
    let mut offset = 0usize;
    for _ in 0..g1_b {
        blocks.push(&data_cw[offset..offset + g1_d]);
        offset += g1_d;
    }
    for _ in 0..g2_b {
        blocks.push(&data_cw[offset..offset + g2_d]);
        offset += g2_d;
    }
    let ecs: Vec<Vec<u8>> = blocks.iter().map(|b| rs_remainder(b, ec_len)).collect();
    let max_data_block = g1_d.max(g2_d);
    let mut final_cw = Vec::with_capacity(total_data_cw + (g1_b + g2_b) * ec_len);
    for i in 0..max_data_block {
        for blk in &blocks {
            if i < blk.len() {
                final_cw.push(blk[i]);
            }
        }
    }
    for i in 0..ec_len {
        for ec in &ecs {
            final_cw.push(ec[i]);
        }
    }

    // 3. Place function patterns on `size x size` grid.
    let size = version * 4 + 17;
    let mut modules = vec![false; size * size];
    let mut is_func = vec![false; size * size];

    let set_func = |modules: &mut [bool], is_func: &mut [bool], x: isize, y: isize, dark: bool| {
        if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
            let idx = (y as usize) * size + (x as usize);
            modules[idx] = dark;
            is_func[idx] = true;
        }
    };

    // Finder patterns + 1-module white separator
    for &(cx, cy) in &[
        (3isize, 3isize),
        (size as isize - 4, 3isize),
        (3isize, size as isize - 4),
    ] {
        for dy in -4isize..=4 {
            for dx in -4isize..=4 {
                let dist = dx.abs().max(dy.abs());
                let dark = dist != 2 && dist != 4;
                set_func(&mut modules, &mut is_func, cx + dx, cy + dy, dark);
            }
        }
    }

    // Timing patterns
    for i in 8..(size - 8) {
        let dark = i % 2 == 0;
        set_func(&mut modules, &mut is_func, i as isize, 6, dark);
        set_func(&mut modules, &mut is_func, 6, i as isize, dark);
    }

    // Alignment patterns (V2+)
    let centers = QR_ALIGNMENT_CENTERS[version - 1];
    for &cy in centers {
        for &cx in centers {
            let overlaps_finder = (cx <= 8 && cy <= 8)
                || (cx >= size - 9 && cy <= 8)
                || (cx <= 8 && cy >= size - 9);
            if overlaps_finder {
                continue;
            }
            for dy in -2isize..=2 {
                for dx in -2isize..=2 {
                    let dist = dx.abs().max(dy.abs());
                    set_func(
                        &mut modules,
                        &mut is_func,
                        cx as isize + dx,
                        cy as isize + dy,
                        dist != 1,
                    );
                }
            }
        }
    }

    // Reserve format info & dark module
    for i in 0..=8 {
        if i != 6 {
            set_func(&mut modules, &mut is_func, 8, i as isize, false);
            set_func(&mut modules, &mut is_func, i as isize, 8, false);
        }
    }
    for i in 0..8 {
        set_func(&mut modules, &mut is_func, (size - 1 - i) as isize, 8, false);
        set_func(&mut modules, &mut is_func, 8, (size - 1 - i) as isize, false);
    }
    set_func(&mut modules, &mut is_func, 8, (size - 8) as isize, true); // always-dark module

    // Version info (V7..=V10)
    if version >= 7 {
        let vbits = QR_VERSION_BITS_7_10[version - 7];
        for i in 0..18 {
            let dark = ((vbits >> i) & 1) != 0;
            let a = (size - 11 + (i % 3)) as isize;
            let b = (i / 3) as isize;
            set_func(&mut modules, &mut is_func, a, b, dark);
            set_func(&mut modules, &mut is_func, b, a, dark);
        }
    }

    // 4. Zig-zag data bit placement
    let mut bit_idx = 0usize;
    let total_bits = final_cw.len() * 8;
    let mut right = (size as isize) - 1;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        let upward = ((right + 1) & 2) == 0;
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let x = (right - dx) as usize;
                let idx = y * size + x;
                if !is_func[idx] {
                    let dark = if bit_idx < total_bits {
                        ((final_cw[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0
                    } else {
                        false
                    };
                    modules[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        right -= 2;
    }

    // 5. Evaluate masks 0..=7 and pick lowest penalty mask (balance + run-length heuristic).
    let mut best_mask = 0usize;
    let mut best_score = u32::MAX;
    let mut best_modules = modules.clone();
    for mask in 0..8usize {
        let mut cand = modules.clone();
        for y in 0..size {
            for x in 0..size {
                let idx = y * size + x;
                if is_func[idx] {
                    continue;
                }
                let invert = match mask {
                    0 => (x + y) % 2 == 0,
                    1 => y % 2 == 0,
                    2 => x % 3 == 0,
                    3 => (x + y) % 3 == 0,
                    4 => ((y / 2) + (x / 3)) % 2 == 0,
                    5 => ((x * y) % 2) + ((x * y) % 3) == 0,
                    6 => (((x * y) % 2) + ((x * y) % 3)) % 2 == 0,
                    _ => (((x + y) % 2) + ((x * y) % 3)) % 2 == 0,
                };
                if invert {
                    cand[idx] = !cand[idx];
                }
            }
        }
        write_format_bits(&mut cand, size, QR_FORMAT_BITS_L[mask]);
        let score = qr_penalty_score(&cand, size);
        if score < best_score {
            best_score = score;
            best_mask = mask;
            best_modules = cand;
        }
    }
    let _ = best_mask;

    Ok(QrMatrix {
        version: version as u8,
        size,
        modules: best_modules,
    })
}

fn write_format_bits(modules: &mut [bool], size: usize, bits: u16) {
    let bit = |i: usize| ((bits >> i) & 1) != 0;
    // Around top-left finder
    for i in 0..=5 {
        modules[i * size + 8] = bit(i);
    }
    modules[7 * size + 8] = bit(6);
    modules[8 * size + 8] = bit(7);
    modules[8 * size + 7] = bit(8);
    for i in 9..15 {
        modules[8 * size + (14 - i)] = bit(i);
    }
    // Split across top-right and bottom-left finders
    for i in 0..8 {
        modules[8 * size + (size - 1 - i)] = bit(i);
    }
    for i in 8..15 {
        modules[(size - 15 + i) * size + 8] = bit(i);
    }
}

fn qr_penalty_score(modules: &[bool], size: usize) -> u32 {
    let mut penalty = 0u32;
    let mut dark_count = 0usize;
    for y in 0..size {
        let mut run = 1u32;
        let mut prev = modules[y * size];
        if prev {
            dark_count += 1;
        }
        for x in 1..size {
            let cur = modules[y * size + x];
            if cur {
                dark_count += 1;
            }
            if cur == prev {
                run += 1;
            } else {
                if run >= 5 {
                    penalty += 3 + (run - 5);
                }
                prev = cur;
                run = 1;
            }
        }
        if run >= 5 {
            penalty += 3 + (run - 5);
        }
    }
    for x in 0..size {
        let mut run = 1u32;
        let mut prev = modules[x];
        for y in 1..size {
            let cur = modules[y * size + x];
            if cur == prev {
                run += 1;
            } else {
                if run >= 5 {
                    penalty += 3 + (run - 5);
                }
                prev = cur;
                run = 1;
            }
        }
        if run >= 5 {
            penalty += 3 + (run - 5);
        }
    }
    let total = size * size;
    let pct = (dark_count * 100) / total;
    penalty += (pct.abs_diff(50) as u32 / 5) * 10;
    penalty
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn http_fallback_serves_index_and_range_downloads() {
        let dir = std::env::temp_dir().join(format!("supercopy_http_fb_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fpath = dir.join("demo.txt");
        std::fs::write(&fpath, b"0123456789ABCDEF").unwrap();

        let files = vec![(
            ManifestFileEntry {
                file_id: 7,
                relative_path: "demo.txt".to_owned(),
                size: 16,
                last_write_time_100ns: 0,
            },
            fpath,
        )];

        // 1. GET / -> embedded HTML page (< 3 KB)
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let files_c = files.clone();
        let h = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            serve_http_fallback_request(&mut s, &files_c).unwrap();
        });
        let mut c = TcpStream::connect(addr).unwrap();
        c.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut resp = String::new();
        c.read_to_string(&mut resp).unwrap();
        h.join().unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        assert!(resp.contains("/download/7"));
        assert!(resp.contains("/archive/zip"));
        assert!(resp.contains("/archive/7z"));
        assert!(resp.len() < 6144);
        for (ext, magic) in [("zip", &b"PK\x03\x04"[..]), ("7z", &b"7z\xbc\xaf\x27\x1c"[..])] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let shared = files.clone();
            let worker = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                serve_http_fallback_request(&mut stream, &shared).unwrap();
            });
            let mut stream = TcpStream::connect(addr).unwrap();
            write!(stream, "GET /archive/{ext} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            worker.join().unwrap();
            let offset = response.windows(4).position(|part| part == b"\r\n\r\n").unwrap();
            assert!(response.starts_with(b"HTTP/1.1 200 OK"));
            assert!(response[offset + 4..].starts_with(magic));
        }

        // 2. GET /download/7 with Range: bytes=4-9 -> 206 Partial Content ("456789")
        let listener2 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let h2 = std::thread::spawn(move || {
            let (mut s, _) = listener2.accept().unwrap();
            serve_http_fallback_request(&mut s, &files).unwrap();
        });
        let mut c2 = TcpStream::connect(addr2).unwrap();
        c2.write_all(b"GET /download/7 HTTP/1.1\r\nHost: localhost\r\nRange: bytes=4-9\r\n\r\n")
            .unwrap();
        let mut resp2 = String::new();
        c2.read_to_string(&mut resp2).unwrap();
        h2.join().unwrap();
        assert!(resp2.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(resp2.ends_with("\r\n\r\n456789"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qr_encoder_generates_valid_finder_patterns_and_svg() {
        let qr = encode_qr_code("https://alpha-bravo-42.trycloudflare.com").unwrap();
        assert_eq!(qr.version, 3); // 40 bytes -> Version 3 (29x29)
        assert_eq!(qr.size, 29);
        // Verify top-left 7x7 finder outer border is dark and inner 5x5 ring is light
        for i in 0..7 {
            assert!(qr.get(i, 0));
            assert!(qr.get(i, 6));
            assert!(qr.get(0, i));
            assert!(qr.get(6, i));
        }
        assert!(!qr.get(1, 1));
        assert!(qr.get(3, 3)); // center 3x3 dark
        let svg = qr.to_svg(4, 2);
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
    }

    /// Regression: on-screen QR used a ~2-module margin and fractional modules, so phones failed
    /// to scan it. The layout must keep an ISO 18004 quiet zone (4 modules) and integer modules.
    #[test]
    fn qr_layout_keeps_four_module_quiet_zone_and_integer_cells() {
        for (size, card_w) in [(29usize, 134.0f32), (33, 134.0), (41, 134.0), (57, 134.0)] {
            let (cell, quiet) = qr_cell_and_quiet(card_w, size);
            assert!(
                cell.fract() == 0.0,
                "module size must be an integer for crisp rendering: {size} -> {cell}"
            );
            assert_eq!(quiet, cell * 4.0, "quiet zone must be exactly 4 modules");
            assert!(
                cell * size as f32 + quiet * 2.0 <= card_w + 0.01,
                "code + quiet zone must fit the card: {size} -> {cell}"
            );
        }
        // Degenerate inputs never divide by zero.
        assert_eq!(qr_cell_and_quiet(0.0, 29), (1.0, 4.0));
        assert_eq!(qr_cell_and_quiet(134.0, 0), (1.0, 4.0));
    }

    #[test]
    fn visitor_registry_and_localized_download_html() {
        let reg = ShareVisitorRegistry::default();
        let g = reg.record("10.0.0.5", "Mozilla/5.0 (Windows NT 10.0) Edg/124.0", ShareVisitorState::Viewing);
        assert!(!reg.is_kicked_or_blocked("10.0.0.5", g));
        reg.kick("10.0.0.5");
        assert!(reg.is_kicked_or_blocked("10.0.0.5", g));
        reg.set_blocked("10.0.0.5", true);
        assert!(reg.is_blocked("10.0.0.5"));
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].browser, "Edge");

        let html = render_download_index_html(&[]);
        assert!(html.contains("color-scheme:dark light"));
        assert!(html.contains("'zh-TW'"));
        assert!(html.contains("ja:"));
        assert!(html.contains("de:"));
    }
}
