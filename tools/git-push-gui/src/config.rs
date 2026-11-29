use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub language: Option<String>,
    #[serde(default)]
    pub recent_repos: Vec<String>,
    #[serde(default = "default_true")]
    pub push_tags: bool,
    #[serde(default = "default_true")]
    pub auto_apply_gitignore: bool,
    #[serde(default = "default_true")]
    pub default_private_repo: bool,
}

fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            language: None,
            recent_repos: Vec::new(),
            push_tags: true,
            auto_apply_gitignore: true,
            default_private_repo: true,
        }
    }
}

impl AppConfig {
    pub fn config_dir() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(std::env::temp_dir);
        let dir = base.join("GitPushGUI");
        let _ = fs::create_dir_all(&dir);
        dir
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
                cfg.recent_repos
                    .retain(|p| !p.trim().is_empty() && Path::new(p).exists());
                return cfg;
            }
        }
        // Seamless migration from legacy v1 recent.txt if present
        let mut cfg = Self::default();
        let legacy = Self::config_dir().join("recent.txt");
        if let Ok(raw) = fs::read_to_string(legacy) {
            cfg.recent_repos = raw
                .lines()
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty() && Path::new(l).exists())
                .take(15)
                .collect();
        }
        cfg
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }

    pub fn push_recent(&mut self, repo: &str) {
        let r = repo.trim().to_owned();
        if r.is_empty() {
            return;
        }
        self.recent_repos.retain(|x| !x.eq_ignore_ascii_case(&r));
        self.recent_repos.insert(0, r);
        self.recent_repos.truncate(15);
        self.save();
    }
}
