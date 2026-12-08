use std::fs;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_REDIRECT_PORT: u16 = 8888;
pub const DEFAULT_AUDIO_BITRATE: i32 = 320;
pub const MIN_CACHE_LIMIT_MB: i32 = 100;
pub const MAX_CACHE_LIMIT_MB: i32 = 2048;
pub const DEFAULT_SIDEBAR_WIDTH: i32 = 214;
pub const MIN_SIDEBAR_WIDTH: i32 = 170;
pub const MAX_SIDEBAR_WIDTH: i32 = 380;
pub const DEFAULT_RIGHT_DRAWER_WIDTH: i32 = 284;
pub const MIN_RIGHT_DRAWER_WIDTH: i32 = 240;
pub const MAX_RIGHT_DRAWER_WIDTH: i32 = 680;

/// Non-secret user preferences and public Spotify Client ID stored in `config.toml`.
///
/// OAuth tokens and secrets are never stored in this struct or written to TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub spotify_client_id: String,
    pub device_id: String,
    pub redirect_port: u16,
    pub theme_id: i32,
    pub cache_limit_mb: i32,
    pub audio_bitrate: i32,
    pub volume: f32,
    pub sidebar_width: i32,
    pub sidebar_collapsed: bool,
    pub right_drawer_width: i32,
    pub smtc_enabled: bool,
    pub tray_enabled: bool,
    pub media_keys_enabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            spotify_client_id: String::new(),
            device_id: String::new(),
            redirect_port: DEFAULT_REDIRECT_PORT,
            theme_id: 0,
            cache_limit_mb: 500,
            audio_bitrate: DEFAULT_AUDIO_BITRATE,
            volume: 0.78,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_collapsed: false,
            right_drawer_width: DEFAULT_RIGHT_DRAWER_WIDTH,
            smtc_enabled: true,
            tray_enabled: true,
            media_keys_enabled: true,
        }
    }
}

impl AppConfig {
    /// Return a sanitized copy with trimmed Client ID and clamped numeric fields.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            0.78
        };
        Self {
            spotify_client_id: self.spotify_client_id.trim().to_owned(),
            device_id: self.device_id.trim().to_owned(),
            redirect_port: if self.redirect_port == 0 {
                DEFAULT_REDIRECT_PORT
            } else {
                self.redirect_port
            },
            theme_id: self.theme_id.clamp(0, 5),
            cache_limit_mb: self.cache_limit_mb.clamp(MIN_CACHE_LIMIT_MB, MAX_CACHE_LIMIT_MB),
            audio_bitrate: normalize_audio_bitrate(self.audio_bitrate),
            volume,
            sidebar_width: self.sidebar_width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH),
            sidebar_collapsed: self.sidebar_collapsed,
            right_drawer_width: self
                .right_drawer_width
                .clamp(MIN_RIGHT_DRAWER_WIDTH, MAX_RIGHT_DRAWER_WIDTH),
            smtc_enabled: self.smtc_enabled,
            tray_enabled: self.tray_enabled,
            media_keys_enabled: self.media_keys_enabled,
        }
    }

    /// Persist this configuration to `%APPDATA%\Lunatify\config.toml`.
    pub fn save(&self) -> Result<PathBuf, ConfigError> {
        let path = config_file_path()?;
        self.save_to_path(&path)?;
        Ok(path)
    }

    /// Persist this configuration atomically to an explicit path.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let clean = self.sanitized();
        let toml_text = toml::to_string_pretty(&clean)?;

        let tmp_path = path.with_extension("toml.tmp");
        fs::write(&tmp_path, toml_text.as_bytes())?;
        if let Err(rename_err) = fs::rename(&tmp_path, path) {
            tracing::debug!(error = %rename_err, "atomic rename failed; falling back to direct write");
            let _ = fs::remove_file(&tmp_path);
            fs::write(path, toml_text.as_bytes())?;
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("unable to locate OS configuration directory")]
    NoConfigDir,
    #[error("config I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("config TOML parse error: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("config TOML serialize error: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Normalize an audio streaming bitrate to a supported Spotify Vorbis tier (`96`, `160`, or `320` kbps).
#[must_use]
pub fn normalize_audio_bitrate(bitrate: i32) -> i32 {
    match bitrate {
        96 | 160 | 320 => bitrate,
        _ => DEFAULT_AUDIO_BITRATE,
    }
}

/// Build the Spotify OAuth loopback redirect URI for the configured port.
pub fn redirect_uri_for_port(port: u16) -> String {
    let effective = if port == 0 {
        DEFAULT_REDIRECT_PORT
    } else {
        port
    };
    format!("http://127.0.0.1:{effective}/callback")
}

/// Validate a user-supplied Spotify Client ID (32 ASCII alphanumeric characters).
pub fn validate_client_id(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Spotify Client ID is empty. Open Tutorial to create one in 2 minutes.");
    }
    if trimmed.len() != 32 || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(
            "Invalid Spotify Client ID (expected 32 alphanumeric characters from Spotify Developer Dashboard).",
        );
    }
    Ok(trimmed.to_owned())
}

/// Resolve `%APPDATA%\Lunatify\config.toml` (or OS equivalent).
pub fn config_file_path() -> Result<PathBuf, ConfigError> {
    let dirs = BaseDirs::new().ok_or(ConfigError::NoConfigDir)?;
    Ok(dirs.config_dir().join("Lunatify").join("config.toml"))
}

/// Resolve `%LOCALAPPDATA%\Lunatify\cache` (or OS equivalent).
pub fn cache_dir_path() -> Result<PathBuf, ConfigError> {
    let dirs = BaseDirs::new().ok_or(ConfigError::NoConfigDir)?;
    Ok(dirs.cache_dir().join("Lunatify").join("cache"))
}

/// Load configuration from a specific path.
pub fn load_from_path(path: &Path) -> Result<AppConfig, ConfigError> {
    let contents = fs::read_to_string(path)?;
    let parsed: AppConfig = toml::from_str(&contents)?;
    Ok(parsed.sanitized())
}

/// Load `%APPDATA%\Lunatify\config.toml`, falling back to defaults when missing or unreadable.
pub fn load_or_default() -> AppConfig {
    let Ok(path) = config_file_path() else {
        return AppConfig::default();
    };
    if !path.exists() {
        return AppConfig::default();
    }
    match load_from_path(&path) {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to load config.toml; using defaults");
            AppConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "lunatify_cfg_test_{label}_{}_{}",
                std::process::id(),
                nanos
            ));
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn defaults_have_empty_client_id_and_valid_ranges() {
        let cfg = AppConfig::default();
        assert!(cfg.spotify_client_id.is_empty());
        assert!(cfg.device_id.is_empty());
        assert_eq!(cfg.redirect_port, 8888);
        assert_eq!(cfg.theme_id, 0);
        assert_eq!(cfg.cache_limit_mb, 500);
        assert_eq!(cfg.audio_bitrate, DEFAULT_AUDIO_BITRATE);
        assert!((0.0..=1.0).contains(&cfg.volume));
        assert_eq!(cfg.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
        assert!(!cfg.sidebar_collapsed);
        assert_eq!(cfg.right_drawer_width, DEFAULT_RIGHT_DRAWER_WIDTH);
        assert!(cfg.smtc_enabled);
        assert!(cfg.tray_enabled);
        assert!(cfg.media_keys_enabled);
    }

    #[test]
    fn save_and_load_round_trip() {
        let guard = TempDirGuard::new("roundtrip");
        let path = guard.0.join("nested").join("config.toml");

        let original = AppConfig {
            spotify_client_id: "  0123456789abcdef0123456789ABCDEF  ".to_owned(),
            device_id: "  dev-uuid-123  ".to_owned(),
            redirect_port: 8888,
            theme_id: 5,
            cache_limit_mb: 1024,
            audio_bitrate: 160,
            volume: 0.65,
            sidebar_width: 280,
            sidebar_collapsed: true,
            right_drawer_width: 440,
            smtc_enabled: false,
            tray_enabled: true,
            media_keys_enabled: false,
        };
        original.save_to_path(&path).expect("save config");

        let loaded = load_from_path(&path).expect("load config");
        assert_eq!(loaded, original.sanitized());
        assert_eq!(loaded.spotify_client_id, "0123456789abcdef0123456789ABCDEF");
        assert_eq!(loaded.device_id, "dev-uuid-123");
    }

    #[test]
    fn sanitize_clamps_out_of_range_fields() {
        let dirty = AppConfig {
            spotify_client_id: "  abcd1234  ".to_owned(),
            device_id: "  device-1  ".to_owned(),
            redirect_port: 0,
            theme_id: 99,
            cache_limit_mb: 5000,
            audio_bitrate: 128,
            volume: f32::NAN,
            sidebar_width: 40,
            sidebar_collapsed: false,
            right_drawer_width: 90,
            smtc_enabled: true,
            tray_enabled: false,
            media_keys_enabled: true,
        };
        let clean = dirty.sanitized();
        assert_eq!(clean.spotify_client_id, "abcd1234");
        assert_eq!(clean.redirect_port, DEFAULT_REDIRECT_PORT);
        assert_eq!(clean.theme_id, 5);
        assert_eq!(clean.cache_limit_mb, MAX_CACHE_LIMIT_MB);
        assert_eq!(clean.audio_bitrate, DEFAULT_AUDIO_BITRATE);
        assert_eq!(clean.sidebar_width, MIN_SIDEBAR_WIDTH);
        assert_eq!(clean.right_drawer_width, MIN_RIGHT_DRAWER_WIDTH);
        assert!((clean.volume - 0.78).abs() < f32::EPSILON);

        let oversized = AppConfig {
            right_drawer_width: 1400,
            ..AppConfig::default()
        };
        assert_eq!(
            oversized.sanitized().right_drawer_width,
            MAX_RIGHT_DRAWER_WIDTH
        );
    }

    #[test]
    fn partial_toml_fills_missing_defaults() {
        let guard = TempDirGuard::new("partial");
        let path = guard.0.join("config.toml");
        fs::write(&path, "theme_id = 2\n").expect("write partial toml");

        let loaded = load_from_path(&path).expect("parse partial toml");
        assert_eq!(loaded.theme_id, 2);
        assert_eq!(loaded.redirect_port, 8888);
        assert_eq!(loaded.cache_limit_mb, 500);
        assert_eq!(loaded.audio_bitrate, DEFAULT_AUDIO_BITRATE);
        assert_eq!(loaded.right_drawer_width, DEFAULT_RIGHT_DRAWER_WIDTH);
        assert!(loaded.spotify_client_id.is_empty());
    }

    #[test]
    fn validate_client_id_accepts_32_alphanumeric_and_rejects_bad_inputs() {
        let valid = "  0123456789abcdef0123456789ABCDEF  ";
        assert_eq!(
            validate_client_id(valid).expect("valid 32-char ID"),
            "0123456789abcdef0123456789ABCDEF"
        );

        assert!(validate_client_id("").is_err());
        assert!(validate_client_id("   ").is_err());
        assert!(validate_client_id("short").is_err());
        assert!(validate_client_id("https://example.com/0123456789ab").is_err());
        assert!(validate_client_id("0123456789abcdef 123456789abcdef").is_err());
    }
}
