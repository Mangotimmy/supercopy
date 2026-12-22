//! Persistent cross-platform device identity (`device_id`, `hostname`, `PeerOs`).

use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeerOs {
    Windows,
    Linux,
    MacOs,
    Android,
    Ios,
    Unknown,
}

impl PeerOs {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            Self::Unknown
        }
    }

    pub fn as_tag(self) -> &'static str {
        match self {
            Self::Windows => "win",
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Android => "android",
            Self::Ios => "ios",
            Self::Unknown => "other",
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Linux => "Linux",
            Self::MacOs => "macOS",
            Self::Android => "Android",
            Self::Ios => "iOS / iPadOS",
            Self::Unknown => "PC",
        }
    }

    pub fn from_tag(tag: &str) -> Self {
        match tag.trim().to_ascii_lowercase().as_str() {
            "win" | "windows" => Self::Windows,
            "linux" => Self::Linux,
            "macos" | "darwin" | "osx" => Self::MacOs,
            "android" => Self::Android,
            "ios" | "ipad" | "ipados" | "iphone" => Self::Ios,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    /// Stable 16-byte device UUID rendered as 32 lowercase hex chars.
    pub device_id: String,
    pub hostname: String,
    pub os: PeerOs,
}

impl DeviceIdentity {
    /// Loads or creates a persistent identity under SuperCopy's config directory.
    pub fn load_or_create() -> Self {
        let dir = config_dir();
        let path = dir.join("device_id");
        let device_id = fs::read_to_string(&path)
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or_else(|| {
                let id = generate_device_id();
                let _ = fs::create_dir_all(&dir);
                let _ = fs::write(&path, &id);
                id
            });
        Self {
            device_id,
            hostname: detect_hostname(),
            os: PeerOs::current(),
        }
    }

    /// Raw 16-byte device ID for compact Wi-Fi Direct Information Elements.
    pub fn device_id_bytes(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        let b = self.device_id.as_bytes();
        if b.len() == 32 {
            for i in 0..16 {
                let hi = (b[i * 2] as char).to_digit(16).unwrap_or(0) as u8;
                let lo = (b[i * 2 + 1] as char).to_digit(16).unwrap_or(0) as u8;
                out[i] = (hi << 4) | lo;
            }
        }
        out
    }
}

pub fn generate_device_id() -> String {
    let bytes = crate::random_bytes::<16>().unwrap_or([0x53; 16]);
    crate::hex_encode(&bytes)
}

pub fn config_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("SuperCopy");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("SuperCopy");
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("supercopy");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("supercopy");
        }
    }
    std::env::temp_dir().join("supercopy")
}

pub fn detect_hostname() -> String {
    for var in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(name) = std::env::var(var) {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(out) = std::process::Command::new("hostname").output() {
            if out.status.success() {
                let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                if !name.is_empty() {
                    return name;
                }
            }
        }
    }
    "SuperCopy-PC".to_owned()
}
