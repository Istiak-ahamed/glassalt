//! Lightweight persistent configuration stored at `%APPDATA%\glassalt\settings.json`.
//!
//! Zero external serialization crates to keep the single-file binary minimal.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows::core::w;

/// Glass surface polarity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
}

impl Theme {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }
}

/// Backdrop tint strength.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clearness {
    Clear,
    Balanced,
    Frosted,
}

impl Clearness {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Balanced => "balanced",
            Self::Frosted => "frosted",
        }
    }

    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "clear" => Self::Clear,
            "frosted" => Self::Frosted,
            _ => Self::Balanced,
        }
    }

    /// Returns the ABGR tint color for `SetWindowCompositionAttribute(ACCENT_ENABLE_ACRYLICBLURBEHIND)`.
    #[must_use]
    pub const fn accent_abgr(self, theme: Theme) -> u32 {
        match (theme, self) {
            (Theme::Dark, Self::Clear) => 0x141A_1616, // ~8% dark obsidian
            (Theme::Dark, Self::Balanced) => 0x241A_1616, // ~14% dark obsidian
            (Theme::Dark, Self::Frosted) => 0x3D1A_1616, // ~24% dark obsidian
            (Theme::Light, Self::Clear) => 0x38F4_F4F8, // ~22% frosted white
            (Theme::Light, Self::Balanced) => 0x45F4_F4F8, // ~27% frosted white
            (Theme::Light, Self::Frosted) => 0x54F4_F4F8, // ~33% frosted white
        }
    }
}

/// Live user settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    pub theme: Theme,
    pub clearness: Clearness,
    pub specular_glow: bool,
    pub show_hint: bool,
    pub show_chips: bool,
    pub launch_at_startup: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            clearness: Clearness::Balanced,
            specular_glow: true,
            show_hint: true,
            show_chips: false,
            launch_at_startup: false,
        }
    }
}

static LIVE_CONFIG: OnceLock<Mutex<Config>> = OnceLock::new();

fn config_slot() -> &'static Mutex<Config> {
    LIVE_CONFIG.get_or_init(|| Mutex::new(load_from_disk().unwrap_or_default()))
}

/// Returns a snapshot of the active configuration.
#[must_use]
pub fn current() -> Config {
    config_slot().lock().map(|c| *c).unwrap_or_default()
}

/// Updates the active configuration, persists it to disk, and syncs startup registry entry.
pub fn update<F: FnOnce(&mut Config)>(mutate: F) -> Config {
    let updated = {
        let mut guard = config_slot().lock().unwrap_or_else(|e| e.into_inner());
        let prev_startup = guard.launch_at_startup;
        mutate(&mut guard);
        let cfg = *guard;
        if cfg.launch_at_startup != prev_startup
            && let Err(err) = apply_launch_at_startup(cfg.launch_at_startup)
        {
            eprintln!("glassalt startup toggle error: {err}");
        }
        cfg
    };
    if let Err(err) = save_to_disk(updated) {
        eprintln!("glassalt settings save error: {err}");
    }
    updated
}

/// Serializes `Config` to compact JSON.
#[must_use]
pub fn to_json(cfg: Config) -> String {
    format!(
        "{{\n  \"theme\": \"{}\",\n  \"clearness\": \"{}\",\n  \"specular_glow\": {},\n  \"show_hint\": {},\n  \"show_chips\": {},\n  \"launch_at_startup\": {}\n}}\n",
        cfg.theme.as_str(),
        cfg.clearness.as_str(),
        cfg.specular_glow,
        cfg.show_hint,
        cfg.show_chips,
        cfg.launch_at_startup,
    )
}

/// Parses `Config` from JSON, falling back to defaults for missing/unknown keys.
#[must_use]
pub fn from_json(text: &str) -> Config {
    let mut cfg = Config::default();
    if let Some(v) = extract_json_string(text, "theme") {
        cfg.theme = Theme::parse(v);
    }
    if let Some(v) = extract_json_string(text, "clearness") {
        cfg.clearness = Clearness::parse(v);
    }
    if let Some(v) = extract_json_bool(text, "specular_glow") {
        cfg.specular_glow = v;
    }
    if let Some(v) = extract_json_bool(text, "show_hint") {
        cfg.show_hint = v;
    }
    if let Some(v) = extract_json_bool(text, "show_chips") {
        cfg.show_chips = v;
    }
    if let Some(v) = extract_json_bool(text, "launch_at_startup") {
        cfg.launch_at_startup = v;
    }
    cfg
}

fn extract_json_string<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)? + needle.len();
    let rest = text[pos..].trim_start().strip_prefix(':')?.trim_start();
    let inner = rest.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(&inner[..end])
}

fn extract_json_bool(text: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let pos = text.find(&needle)? + needle.len();
    let rest = text[pos..].trim_start().strip_prefix(':')?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn settings_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("glassalt")
            .join("settings.json"),
    )
}

fn load_from_disk() -> Option<Config> {
    let path = settings_path()?;
    load_from_path(&path)
}

fn load_from_path(path: &std::path::Path) -> Option<Config> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(from_json(&text))
}

fn save_to_disk(cfg: Config) -> Result<(), String> {
    let Some(path) = settings_path() else {
        return Err("APPDATA not set".to_owned());
    };
    save_to_path(&path, cfg)
}

fn save_to_path(path: &std::path::Path, cfg: Config) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
    }
    std::fs::write(path, to_json(cfg)).map_err(|e| format!("write settings.json: {e}"))
}

/// Registers or removes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\glassalt`.
pub fn apply_launch_at_startup(enabled: bool) -> Result<(), String> {
    let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = w!("glassalt");

    // SAFETY: Writing/deleting our own `HKCU\...\Run` entry with `KEY_SET_VALUE`.
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            Some(0),
            KEY_SET_VALUE,
            &raw mut hkey,
        );
        if status.is_err() {
            return Err(format!("RegOpenKeyExW failed: {status:?}"));
        }

        let result = if enabled {
            let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let mut wide: Vec<u16> = quoted.encode_utf16().collect();
            wide.push(0);
            let bytes = std::slice::from_raw_parts(
                wide.as_ptr().cast::<u8>(),
                wide.len() * size_of::<u16>(),
            );
            let s = RegSetValueExW(hkey, value_name, Some(0), REG_SZ, Some(bytes));
            if s.is_ok() {
                Ok(())
            } else {
                Err(format!("RegSetValueExW failed: {s:?}"))
            }
        } else {
            let _ = RegDeleteValueW(hkey, value_name);
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip_preserves_all_fields() {
        let cfg = Config {
            theme: Theme::Light,
            clearness: Clearness::Clear,
            specular_glow: false,
            show_hint: false,
            show_chips: true,
            launch_at_startup: true,
        };
        let encoded = to_json(cfg);
        let decoded = from_json(&encoded);
        assert_eq!(decoded, cfg);
    }

    #[test]
    fn from_json_defaults_missing_fields() {
        let decoded = from_json("{}");
        assert_eq!(decoded, Config::default());
    }

    #[test]
    fn accent_colors_differ_by_theme_and_clearness() {
        assert_ne!(
            Clearness::Clear.accent_abgr(Theme::Dark),
            Clearness::Frosted.accent_abgr(Theme::Dark)
        );
        assert_ne!(
            Clearness::Balanced.accent_abgr(Theme::Dark),
            Clearness::Balanced.accent_abgr(Theme::Light)
        );
    }

    #[test]
    fn save_and_load_from_disk_persists_settings() {
        let dir = std::env::temp_dir().join(format!("glassalt_cfg_test_{}", std::process::id()));
        let path = dir.join("settings.json");
        let _ = std::fs::remove_dir_all(&dir);

        let expected = Config {
            theme: Theme::Light,
            clearness: Clearness::Frosted,
            specular_glow: false,
            show_hint: false,
            show_chips: true,
            launch_at_startup: false,
        };
        save_to_path(&path, expected).expect("save should succeed");
        let loaded = load_from_path(&path).expect("load should succeed");
        assert_eq!(loaded, expected);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
