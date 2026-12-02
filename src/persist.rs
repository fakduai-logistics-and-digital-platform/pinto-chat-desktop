//! Small JSON files in the app data directory, replacing the browser's
//! `localStorage` (`token-storage.ts`, `settings.store.ts`).

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::env::data_dir;

fn read<T: DeserializeOwned + Default>(name: &str) -> T {
    std::fs::read_to_string(data_dir().join(name))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn write<T: Serialize>(name: &str, value: &T) {
    let path = data_dir().join(name);
    let tmp = path.with_extension("tmp");
    if let Ok(s) = serde_json::to_string_pretty(value)
        && std::fs::write(&tmp, s).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoredSession {
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
}

impl StoredSession {
    pub fn load() -> Self {
        read("session.json")
    }
    pub fn save(&self) {
        write("session.json", self);
    }
    pub fn clear() {
        let _ = std::fs::remove_file(data_dir().join("session.json"));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
    System,
}

/// Which chime plays for a new message (all synthesized in `sound.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifySound {
    /// `pinto` was a sung voice, removed; a saved choice of it plays this.
    #[default]
    #[serde(alias = "pinto")]
    Chime,
    Pop,
    Bell,
    Bubble,
    DingDong,
}

impl NotifySound {
    pub const ALL: [Self; 5] = [
        Self::Chime,
        Self::Pop,
        Self::Bell,
        Self::Bubble,
        Self::DingDong,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Chime => "ติ๊ง",
            Self::Pop => "ป๊อป",
            Self::Bell => "ระฆัง",
            Self::Bubble => "ฟอง",
            Self::DingDong => "ดิงด่อง",
        }
    }
}

/// Chat wall behind the messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wallpaper {
    #[default]
    Pattern,
    Plain,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub wallpaper: Wallpaper,
    pub theme: ThemeMode,
    pub compact_mode: bool,
    pub notifications_enabled: bool,
    pub show_preview: bool,
    /// Chime when a new-message notification shows.
    pub sound_enabled: bool,
    pub sound: NotifySound,
    /// Closing the window keeps the app running in the tray.
    pub close_to_tray: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            wallpaper: Wallpaper::Pattern,
            theme: ThemeMode::Light,
            compact_mode: false,
            notifications_enabled: true,
            show_preview: true,
            sound_enabled: true,
            sound: NotifySound::Chime,
            close_to_tray: true,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        read("settings.json")
    }
    pub fn save(&self) {
        write("settings.json", self);
    }
}

/// Last known window geometry, restored on launch (adapted from Telegram Desktop).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowState {
    fn is_valid(&self) -> bool {
        self.width >= 460.0 && self.height >= 480.0 && self.x.is_finite() && self.y.is_finite()
    }

    pub fn load() -> Option<Self> {
        let s: Option<Self> = std::fs::read_to_string(data_dir().join("window.json"))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok());
        s.filter(Self::is_valid)
    }

    pub fn save(&self) {
        write("window.json", self);
    }
}

/// Stable per-install device id, sent as `X-Device-ID` so the server binds
/// refresh tokens to this machine and can list it under logged-in devices.
pub fn device_id() -> String {
    let path = data_dir().join("device_id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim().to_string();
        if !id.is_empty() {
            return id;
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    let _ = std::fs::write(&path, &id);
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_state_validates_bounds() {
        assert!(
            WindowState {
                x: 100.0,
                y: 80.0,
                width: 1200.0,
                height: 800.0
            }
            .is_valid()
        );
        assert!(
            !WindowState {
                x: 0.0,
                y: 0.0,
                width: 300.0,
                height: 800.0
            }
            .is_valid()
        );
        assert!(
            !WindowState {
                x: f32::NAN,
                y: 0.0,
                width: 800.0,
                height: 600.0
            }
            .is_valid()
        );
    }

    #[test]
    fn settings_roundtrip_json() {
        let s = Settings {
            wallpaper: Wallpaper::Plain,
            theme: ThemeMode::Dark,
            compact_mode: true,
            notifications_enabled: false,
            show_preview: false,
            ..Settings::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        let parsed: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.theme, ThemeMode::Dark);
        assert_eq!(parsed.wallpaper, Wallpaper::Plain);
        assert!(parsed.compact_mode);
        assert!(!parsed.notifications_enabled);
    }
}
