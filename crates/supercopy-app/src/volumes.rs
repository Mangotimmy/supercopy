//! Cross-platform mounted disk / volume enumeration for macOS, Linux, and Windows.

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct VolumeInfo {
    pub label: String,
    #[allow(dead_code)]
    pub path: PathBuf,
    pub used_gb: f64,
    pub total_gb: f64,
}

impl VolumeInfo {
    pub fn ratio(&self) -> f32 {
        if self.total_gb > 0.01 {
            (self.used_gb / self.total_gb).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}

pub fn list_volumes() -> Vec<VolumeInfo> {
    #[cfg(unix)]
    {
        list_unix_volumes()
    }
    #[cfg(target_os = "windows")]
    {
        list_windows_volumes()
    }
}

#[cfg(unix)]
fn list_unix_volumes() -> Vec<VolumeInfo> {
    let mut out = Vec::new();
    if let Ok(output) = std::process::Command::new("df").args(["-kP"]).output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines().skip(1) {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() < 6 {
                    continue;
                }
                let mount = parts[5..].join(" ");
                let keep = mount == "/"
                    || mount.starts_with("/Volumes/")
                    || mount.starts_with("/mnt/")
                    || mount.starts_with("/media/")
                    || mount.starts_with("/run/media/");
                if !keep {
                    continue;
                }
                let total_kb: f64 = parts[1].parse().unwrap_or(0.0);
                let used_kb: f64 = parts[2].parse().unwrap_or(0.0);
                let label = if mount == "/" {
                    "System (/)".to_owned()
                } else {
                    std::path::Path::new(&mount)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| mount.clone())
                };
                out.push(VolumeInfo {
                    label,
                    path: PathBuf::from(mount),
                    used_gb: used_kb / (1024.0 * 1024.0),
                    total_gb: total_kb / (1024.0 * 1024.0),
                });
            }
        }
    }
    if out.is_empty() {
        out.push(VolumeInfo {
            label: "System (/)".to_owned(),
            path: PathBuf::from("/"),
            used_gb: 0.0,
            total_gb: 0.0,
        });
    }
    out
}

#[cfg(target_os = "windows")]
fn list_windows_volumes() -> Vec<VolumeInfo> {
    let mut out = Vec::new();
    for letter in b'C'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        let p = PathBuf::from(&root);
        if p.exists() {
            out.push(VolumeInfo {
                label: format!("{}:", letter as char),
                path: p,
                used_gb: 0.0,
                total_gb: 0.0,
            });
        }
    }
    out
}
