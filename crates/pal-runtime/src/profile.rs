//! Shared OS user profile layout, persistent user preferences, versioned replay bucketing,
//! and LAN auth token persistence reused identically by `pal-desktop` and `pal-headless`.

use pal_core::Language;
use std::fs;
use std::path::{Path, PathBuf};

/// Resolve the OS-standard per-user profile data directory for RePal:
/// - Windows: `%APPDATA%\RePal` (fallback `%USERPROFILE%\AppData\Roaming\RePal`)
/// - macOS:   `$HOME/Library/Application Support/RePal`
/// - Linux:   `$XDG_DATA_HOME/RePal` (fallback `$HOME/.local/share/RePal`)
pub fn default_user_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata).join("RePal");
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.is_empty() {
                return PathBuf::from(profile)
                    .join("AppData")
                    .join("Roaming")
                    .join("RePal");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("RePal");
            }
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("RePal");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("RePal");
            }
        }
    }
    PathBuf::from(".")
}

/// Bucket user replays under `<user_dir>/replays/v<version>` so recordings from different
/// engine versions stay cleanly separated.
pub fn versioned_replays_dir(user_dir: &Path, version: &str) -> PathBuf {
    let trimmed = version.trim().trim_start_matches('v');
    let folder = if trimmed.is_empty() {
        "v0.0.0".to_string()
    } else {
        format!("v{trimmed}")
    };
    user_dir.join("replays").join(folder)
}

/// Canonical per-user profile directory layout shared by GUI, GUI+Text, and headless `--text`.
#[derive(Debug, Clone)]
pub struct ProfilePaths {
    pub user_dir: PathBuf,
    pub assets_cache_dir: PathBuf,
    pub saves_dir: PathBuf,
    pub config_path: PathBuf,
}

impl ProfilePaths {
    pub fn from_user_dir(user_dir: PathBuf) -> Self {
        let assets_cache_dir = user_dir.join("assets_cache");
        let saves_dir = user_dir.join("saves");
        let config_path = user_dir.join("config.json");
        Self {
            user_dir,
            assets_cache_dir,
            saves_dir,
            config_path,
        }
    }

    pub fn replays_dir(&self, version: &str) -> PathBuf {
        versioned_replays_dir(&self.user_dir, version)
    }

    pub fn bug_reports_dir(&self) -> PathBuf {
        self.user_dir.join("bug_reports")
    }

    pub fn screenshots_dir(&self) -> PathBuf {
        self.user_dir.join("screenshots")
    }

    pub fn agent_out_dir(&self) -> PathBuf {
        self.user_dir.join("agent_out")
    }

    pub fn pack_key_path(&self) -> PathBuf {
        self.user_dir.join("pack.key")
    }

    pub fn lan_token_path(&self) -> PathBuf {
        self.user_dir.join("agent_lan_token.txt")
    }
}

/// Persistent user preferences stored in `<user_dir>/config.json`.
#[derive(Debug, Clone)]
pub struct UserConfig {
    pub hd_mode: bool,
    pub lang: Language,
    pub music_on: bool,
    pub sfx_on: bool,
    pub fullscreen: bool,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            hd_mode: true,
            lang: Language::ZhHant,
            music_on: true,
            sfx_on: true,
            fullscreen: false,
        }
    }
}

impl UserConfig {
    pub fn load(path: &Path) -> Self {
        let mut cfg = Self::default();
        let Ok(raw) = fs::read_to_string(path) else {
            return cfg;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return cfg;
        };
        if let Some(b) = v["hd_mode"].as_bool() {
            cfg.hd_mode = b;
        }
        if let Some(b) = v["music_on"].as_bool() {
            cfg.music_on = b;
        }
        if let Some(b) = v["sfx_on"].as_bool() {
            cfg.sfx_on = b;
        }
        if let Some(b) = v["fullscreen"].as_bool() {
            cfg.fullscreen = b;
        }
        if let Some(s) = v["lang"].as_str() {
            cfg.lang = match s {
                "en" => Language::En,
                "hans" => Language::ZhHans,
                _ => Language::ZhHant,
            };
        }
        cfg
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let lang_str = match self.lang {
            Language::En => "en",
            Language::ZhHans => "hans",
            Language::ZhHant => "hant",
        };
        let json = serde_json::json!({
            "hd_mode": self.hd_mode,
            "lang": lang_str,
            "music_on": self.music_on,
            "sfx_on": self.sfx_on,
            "fullscreen": self.fullscreen,
        });
        if let Ok(text) = serde_json::to_string_pretty(&json) {
            let _ = fs::write(path, text);
        }
    }
}

fn is_valid_lan_token(s: &str) -> bool {
    s.len() >= 16
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn write_lan_token_file(path: &Path, tok: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
        {
            let _ = f.write_all(tok.as_bytes());
            let _ = f.write_all(b"\n");
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            return;
        }
    }
    let _ = fs::write(path, format!("{tok}\n"));
}

/// Load a persisted LAN auth token from `path`, or generate & persist a new one via `generate`.
pub fn load_or_create_lan_token_at(path: &Path, generate: impl FnOnce() -> String) -> String {
    if let Ok(raw) = fs::read_to_string(path) {
        let trimmed = raw.trim();
        if is_valid_lan_token(trimmed) {
            return trimmed.to_string();
        }
    }
    rotate_lan_token_at(path, generate)
}

pub fn rotate_lan_token_at(path: &Path, generate: impl FnOnce() -> String) -> String {
    let tok = generate();
    write_lan_token_file(path, &tok);
    tok
}
