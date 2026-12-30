// Zero-dependency zh-Hant / English language switcher with localStorage persistence.
// Static HTML ships in zh-Hant so SEO and no-JS environments render complete copy immediately.
(() => {
  const STORAGE_KEY = 'supercopy.site.lang';

  const EN = {
    'nav.skip': 'Skip to main content',
    'nav.features': 'Features',
    'nav.requirements': 'Requirements',
    'nav.troubleshooting': 'Troubleshooting',
    'nav.donate': 'Donate',
    'nav.download': 'Download ↓',
    'footer.tagline': 'Native Windows & Cross-Device File Transfer Utility',
    'footer.downloads': 'Downloads & SHA-256 ↗',
    'back.home': '← SuperCopy Home',

    // index.html
    'idx.title': 'SuperCopy v1.0.39 — High-Speed Windows & Cross-Device File Transfer',
    'idx.desc': 'Native Windows 7–11 Direct2D file copy, 128-connection TCP+UDP hybrid P2P transfer, Mobile Share, seasonal themes, and cross-platform builds.',
    'idx.eyebrow': 'SuperCopy for Windows · macOS · Linux',
    'idx.hero_h1': 'From this PC,<br><em>straight to the next stop.</em>',
    'idx.hero_lead': 'Copy 100,000+ small files, stream across LAN or WAN with 128-connection TCP+UDP Hybrid P2P, send to phones via Quick Share or LocalSend, and manage remote sites in one native Liquid Glass workspace.',
    'idx.cta_dl': 'Download v1.0.39 ↓',
    'idx.cta_explore': 'Explore features',
    'idx.badge_win': 'Win 7 SP1 → Win 11 Native',
    'idx.badge_p2p': '128-Conn TCP+UDP Hybrid',
    'idx.badge_daily': 'Autostart · Tray · Hotkey',
    'idx.badge_xplat': 'Windows · macOS · Linux',

    'idx.story1_eye': 'Local & Remote Queue',
    'idx.story1_h2': 'Whole folders,<br>queued in one drop.',
    'idx.story1_p': 'Drop folders, press Ctrl+V anywhere to paste Explorer files, or pick from pinned destinations. Track per-file progress, auto-open the destination on finish, and verify integrity with BLAKE3 or SHA-256.',

    'idx.story2_eye': '128-Connection P2P & Mobile Share',
    'idx.story2_h2': 'LAN, WAN & phone,<br>full-duplex at wire speed.',
    'idx.story2_p': 'TCP + UDP Hybrid parallel streaming dynamically steals work across up to 128 connections with automatic TCP fallback. Pair nearby PCs, exchange WAN share codes, or receive from phones via Quick Share, LocalSend v2, and browser ZIP/7z.',

    'idx.story3_eye': 'Liquid Glass & 6 Seasonal Themes',
    'idx.story3_h2': 'Clear progress,<br>translucent Fluent craft.',
    'idx.story3_p': 'Switch between Liquid Glass, Win11 Mica, Mica Alt, and Acrylic with live blur controls and touch/pen inertial scrolling. Celebrate 6 seasonal themes with interactive mascots — click the snowman to strike and roll a snowball across the dropzone.',

    'idx.story4_eye': 'Appearance & Controls',
    'idx.story4_h2': 'Tailored to your desktop,<br>ready at sign-in.',
    'idx.story4_p': 'Launch with Windows minimized to the system tray, summon or hide from any app with a global hotkey (Ctrl+Alt+S), and export or import your entire configuration in a single JSON file.',

    'idx.feat_h2': 'Built for daily speed and reliability',
    'idx.feat_lead': 'Every feature in v1.0.39 is engineered for zero-dependency reliability — from massive small-file workloads to everyday Windows ergonomics.',

    'idx.f1_h3': '100,000+ Small Files',
    'idx.f1_p': 'Dual-lane batching, buffered logs, and ReFS/Dev Drive block cloning keep tiny-file copies fast and responsive.',
    'idx.f1_sum': 'How it works',
    'idx.f1_det': 'Skip unchanged files by size and date in Diff mode, queue new batches while a run is active, and optionally auto-clear completed items or open the destination folder when finished.',

    'idx.f2_h3': 'TCP + UDP Hybrid P2P',
    'idx.f2_p': 'Stream bidirectionally over LAN or WAN Share Codes with up to 128 parallel work-stealing connections.',
    'idx.f2_sum': 'How it works',
    'idx.f2_det': 'Combines TCP reliability with UDP throughput and falls back seamlessly to TCP if UDP is blocked. Includes optional ZIP packing on send, auto-extract on receive, and end-to-end SHA-256 verification.',

    'idx.f3_h3': 'Windows Startup & Daily Flow',
    'idx.f3_p': 'Auto-start on sign-in, start minimized to tray, single-click tray toggle, global summon hotkey, and JSON settings backup.',
    'idx.f3_sum': 'How it works',
    'idx.f3_det': 'Enable per-user HKCU Run startup in Settings or the installer, summon SuperCopy from any app with Ctrl+Alt+S, paste copied Explorer files with Ctrl+V, and remember your last workspace tab automatically.',

    'idx.f4_h3': 'Phone Quick Share & Web Remote',
    'idx.f4_p': 'Send and receive files with Android Quick Share, LocalSend v2, or any phone browser without installing a mobile app.',
    'idx.f4_sum': 'How it works',
    'idx.f4_det': 'Turn on Mobile Share Standby in Settings so your PC stays ready to receive, or open a browser share link to download multiple files packed as ZIP or 7-Zip.',

    'idx.f5_h3': '6 Interactive Seasonal Themes',
    'idx.f5_p': 'CNY, Easter, Sakura, Mid-Autumn, Halloween, and Christmas themes with 3D artwork and clickable mascots.',
    'idx.f5_sum': 'How it works',
    'idx.f5_det': 'Click the empty-state mascot (like the Christmas Snowman) to strike it into a rolling snowball or holiday orb that rebounds and pops back. Click the title logo 5 times to unlock the Easter Egg preview mode.',

    'idx.f6_h3': 'Remote Sites, Shell & Diagnostics',
    'idx.f6_p': 'Dual-pane SMB, FTP/FTPS, SFTP, WebDAV, and NFS with path autocorrect, Explorer right-drag, and built-in Crash Guard.',
    'idx.f6_sum': 'How it works',
    'idx.f6_det': 'Right-drag in Windows Explorer to use "Copy here with SuperCopy", mount or relay between remote sites, and run the built-in Windows Diagnostics Troubleshooter if a network rule or login needs attention.',

    'idx.dl_h2': 'Download SuperCopy v1.0.39',
    'idx.dl_note': 'Official multi-platform builds are published on GitHub Releases with matching SHA-256 checksums.',
    'idx.dl_win_h3': 'Windows (Recommended)',
    'idx.dl_win_meta': 'Windows 7 SP1 → Windows 11 · x64, x86 & ARM64 · Includes Explorer Shell Extension & Autostart option.',
    'idx.dl_win_btn': 'Windows x64 Installer ↓',
    'idx.dl_win_inno': 'Inno Setup (x64)',
    'idx.dl_win_port': 'Portable (x64)',
    'idx.dl_win_x86': 'x86 Setup',
    'idx.dl_win_arm': 'ARM64 Setup',
    'idx.dl_mac_h3': 'macOS Companion',
    'idx.dl_mac_meta': 'Universal P2P & fast copy companion app packaged as signed-ready .dmg for Apple Silicon and Intel Macs.',
    'idx.dl_mac_arm': 'macOS Apple Silicon (.dmg) ↓',
    'idx.dl_mac_x64': 'macOS Intel x64 (.dmg)',
    'idx.dl_lin_h3': 'Linux Companion',
    'idx.dl_lin_meta': 'Native x64 desktop binary with .desktop launcher for fast local & LAN P2P file transfers.',
    'idx.dl_lin_btn': 'Linux x64 (.tar.gz) ↓',
    'idx.dl_sha': 'Download SHA256SUMS.txt',
    'idx.dl_verify_sum': 'How do I verify my download checksum?',
    'idx.dl_verify_p': 'Download SHA256SUMS.txt alongside your installer and run the matching command in your Downloads folder:',
    'idx.rel_notes': 'v1.0.39 Release Notes on GitHub ↗',
    'idx.rel_all': 'All Releases & Changelogs ↗',

    // requirements.html
    'req.title': 'System Requirements｜SuperCopy',
    'req.h1': 'System Requirements',
    'req.lead': 'SuperCopy v1.0.39 ships native Windows builds (x64, x86, ARM64) plus macOS and Linux companion apps.',
    'req.dt1': 'Windows (Primary Desktop App)',
    'req.dd1': 'Windows 7 SP1 through Windows 11 (x64, x86, or ARM64). Zero runtime installer required — ships as a standalone native Win32 + Direct2D binary.',
    'req.dt2': 'Windows 7 SP1 Compatibility',
    'req.dd2': 'Windows x64 builds target Win7 SP1 with dynamic loading for Win8+/Win11 APIs (`d3d11`, `dcomp`, `DwmSetWindowAttribute`) and strict CPU-only isolation when selected.',
    'req.dt3': 'macOS & Linux Companion Apps',
    'req.dd3': 'macOS 13+ (Apple Silicon arm64 or Intel x64 `.dmg`) and 64-bit Linux (GTK3 / XCB `.tar.gz`) for cross-platform LAN/WAN P2P and local transfers.',
    'req.dt4': 'Network, Explorer Shell & Glass Materials',
    'req.dd4': 'Local copy is 100% offline. LAN/WAN P2P requires network reachability (built-in Firewall fixer included). Explorer right-drag DLL is bundled in Windows x64 installers; Mica/Acrylic depend on Windows 11 transparency settings.',
    'req.cta': 'Go to Downloads ↓',

    // troubleshooting.html
    'trb.title': 'Troubleshooting｜SuperCopy',
    'trb.h1': 'Troubleshooting',
    'trb.lead': 'Start from the symptom you see and follow the matching checklist.',
    'trb.q1': 'Explorer right-drag does not show SuperCopy after install',
    'trb.a1': 'Ensure you ran the v1.0.39 x64 installer with Explorer integration enabled. Hold the right mouse button, drag files onto another folder, and check for "Copy here with SuperCopy". If Explorer cached the old menu, sign out and back in to Windows.',
    'trb.q2': 'Cannot discover another PC on LAN Transfer',
    'trb.a2': 'Open SuperCopy on both devices on the same private network and click Refresh. Use the built-in Windows Diagnostics Troubleshooter (or `--fix-firewall`) to authorize ports 53318–53350, and check whether Guest Wi-Fi client isolation is enabled.',
    'trb.q3': 'Global summon hotkey (Ctrl+Alt+S) says it is already in use',
    'trb.a3': 'Another running Windows app has already registered that key combination. Open Settings → General → Global Summon Hotkey, click the shortcut field, and press a different modifier chord (such as Ctrl+Alt+F9 or Ctrl+Shift+Space).',
    'trb.q4': 'Acrylic or Mica desktop transparency is not visible',
    'trb.a4': 'Open Settings → Appearance & Font, choose Acrylic or Mica, and move the window over a patterned wallpaper. Check Windows Personalization → Transparency effects, disable High Contrast, and ensure Render Mode is Hybrid or GPU (CPU Only uses software rendering).',
    'trb.q5': 'How do I back up or move my settings to another PC?',
    'trb.a5': 'Open Settings → General → Settings Backup & Reset and click "Export settings (.json)...". On your new PC, click "Import settings (.json)..." to restore all preferences safely while keeping each device’s license intact.',

    // donate.html
    'don.title': 'Support SuperCopy｜SuperCopy',
    'don.h1': 'Support SuperCopy',
    'don.lead': 'Thank you for supporting independent native Windows & cross-device tooling.',
    'don.h2': 'Sponsorship channels coming soon',
    'don.p': 'Public sponsorship links are being finalized and will be published here once live. Sharing feedback, testing releases, and starring the project on GitHub already helps tremendously.',
    'don.cta': 'Explore SuperCopy Features →',
  };

  const ZH_ORIG = new Map();

  function captureOriginals() {
    document.querySelectorAll('[data-i18n], [data-i18n-html]').forEach((el) => {
      const key = el.getAttribute('data-i18n') || el.getAttribute('data-i18n-html');
      if (key && !ZH_ORIG.has(el)) {
        ZH_ORIG.set(el, el.hasAttribute('data-i18n-html') ? el.innerHTML : el.textContent);
      }
    });
    ZH_ORIG.set(document, {
      title: document.title,
      desc: document.querySelector('meta[name="description"]')?.getAttribute('content') || '',
    });
  }

  function applyLang(lang) {
    const isEn = lang === 'en';
    document.documentElement.lang = isEn ? 'en' : 'zh-Hant';
    const pageKey = document.body.dataset.page || 'idx';

    if (isEn) {
      const t = EN[`${pageKey}.title`];
      if (t) document.title = t;
      const d = EN[`${pageKey}.desc`];
      if (d) document.querySelector('meta[name="description"]')?.setAttribute('content', d);
      document.querySelectorAll('[data-i18n]').forEach((el) => {
        const val = EN[el.getAttribute('data-i18n')];
        if (val !== undefined) el.textContent = val;
      });
      document.querySelectorAll('[data-i18n-html]').forEach((el) => {
        const val = EN[el.getAttribute('data-i18n-html')];
        if (val !== undefined) el.innerHTML = val;
      });
    } else {
      const origDoc = ZH_ORIG.get(document);
      if (origDoc) {
        document.title = origDoc.title;
        if (origDoc.desc) {
          document.querySelector('meta[name="description"]')?.setAttribute('content', origDoc.desc);
        }
      }
      document.querySelectorAll('[data-i18n]').forEach((el) => {
        const orig = ZH_ORIG.get(el);
        if (orig !== undefined) el.textContent = orig;
      });
      document.querySelectorAll('[data-i18n-html]').forEach((el) => {
        const orig = ZH_ORIG.get(el);
        if (orig !== undefined) el.innerHTML = orig;
      });
    }

    const btn = document.getElementById('lang-toggle');
    if (btn) {
      btn.textContent = isEn ? '繁體中文' : 'English';
      btn.setAttribute('aria-label', isEn ? '切換為繁體中文' : 'Switch to English');
    }
    try {
      localStorage.setItem(STORAGE_KEY, isEn ? 'en' : 'zh-Hant');
    } catch {
      // Ignore storage failures in restricted browsing contexts.
    }
  }

  captureOriginals();

  let saved = 'zh-Hant';
  try {
    const stored = localStorage.getItem(STORAGE_KEY);
    if (stored === 'en' || stored === 'zh-Hant') saved = stored;
  } catch {
    // Default to zh-Hant.
  }
  if (saved === 'en') {
    applyLang('en');
  }

  // Ensure cross-document View Transitions capture the already-translated DOM snapshot cleanly.
  if ('onpagereveal' in window) {
    window.addEventListener('pagereveal', () => {
      try {
        if (localStorage.getItem(STORAGE_KEY) === 'en' && document.documentElement.lang !== 'en') {
          applyLang('en');
        }
      } catch {
        // Ignore storage errors.
      }
    });
  }

  document.getElementById('lang-toggle')?.addEventListener('click', () => {
    const next = document.documentElement.lang === 'en' ? 'zh-Hant' : 'en';
    applyLang(next);
  });
})();
