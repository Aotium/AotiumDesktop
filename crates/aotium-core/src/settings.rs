//! `data/config.toml` — state that should outlive a run.
//!
//! Only things the launcher genuinely owns live here: the heap size, the window
//! size, the color theme and accent color, the sidebar's width (names or icons
//! only), whether it draws the player model, the download screen's kind filter,
//! which saved account was last active
//! (by file name, never its tokens), and the single GitHub proxy used by every
//! GitHub download (Java, aria2, AOT runtime setup). The download source is deliberately *not*
//! persisted (a one-off switch should not become the new normal), and nothing
//! about credentials is written here.
//!
//! The file is optional: a missing or broken one falls back to the built-in
//! defaults and says why in the log. The GUI applies the values at startup; a
//! hand edit takes effect on the next start.
//!
//! It carries a schema version. Nothing needs migrating yet, but a file written
//! by a *newer* build is refused rather than interpreted with today's meaning:
//! the fields people hand-edit (heap, window size) are exactly the ones whose
//! units a future version could change.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The color scheme last chosen in the settings page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

/// The language the interface is drawn in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    ZhCn,
    EnUs,
}

impl Language {
    /// The locale name rust-i18n uses, matching the files in `data/languages`.
    pub fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh_cn",
            Self::EnUs => "en_us",
        }
    }

    /// The language's own name, so it is recognisable in either locale.
    pub fn label(self) -> &'static str {
        match self {
            Self::ZhCn => "简体中文",
            Self::EnUs => "English",
        }
    }
}

/// How wide the sidebar is and what it shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarMode {
    /// Icons plus labels, at the full width.
    #[default]
    Full,
    /// Icons only, always the narrow strip.
    Compact,
    /// The narrow strip at rest, the full sidebar while the pointer is over it.
    /// Expanding pushes the page content aside.
    Hover,
    /// Like [`SidebarMode::Hover`], but the expanded sidebar floats over the page
    /// instead of pushing it: the content does not move.
    Overlay,
}

impl SidebarMode {
    /// What the settings page calls this mode.
    pub fn label(self) -> String {
        match self {
            Self::Full => t!("core_settings_001").to_string(),
            Self::Compact => t!("core_settings_002").to_string(),
            Self::Hover => t!("core_settings_003").to_string(),
            Self::Overlay => t!("core_settings_004").to_string(),
        }
    }
}

/// Persisted state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Schema version of this file; see [`Settings::CURRENT_VERSION`].
    pub version: u32,
    /// `-Xmx` in MiB. The settings slider offers 1–16 GiB.
    pub memory_mb: u32,
    /// `--width` passed to the game.
    pub window_width: u32,
    /// `--height` passed to the game.
    pub window_height: u32,
    /// `gh-proxy.com`-style base prefixed to every GitHub download URL; empty
    /// for none.
    pub github_proxy: String,
    /// The interface language.
    pub language: Language,
    /// The color scheme in use.
    pub theme: Theme,
    /// The accent color as `#RRGGBB`. Kept as text so a hand edit is readable.
    pub accent: String,
    /// How the sidebar presents its pages: full width with labels, an icon-only
    /// strip, or a strip that expands while hovered.
    pub sidebar_mode: SidebarMode,
    /// Whether the sidebar draws the signed-in player's 3D model. Turning it off
    /// only hides the preview (and stops its renderer); the account and its
    /// cached textures are untouched.
    pub show_player_model: bool,
    /// Disable the Linux bubblewrap sandbox. Defaults to false (sandbox on).
    /// The field does not exist on non-Linux builds, where the sandbox feature
    /// itself is compiled out.
    #[cfg(target_os = "linux")]
    pub disable_sandbox: bool,
    /// Do not run the sandboxed game behind the policy-enforcing X11 filter.
    /// Defaults to false: the filter is used unless the user opts out.
    #[cfg(target_os = "linux")]
    pub disable_xfilter: bool,
    /// The kind filter last chosen on the download screen (全部 / 正式版 /
    /// 快照 / 旧版). The search text is deliberately not persisted: a leftover
    /// query would make the next visit look like an empty version list.
    pub download_filter: crate::app::VersionFilter,
    /// File name (under the account directory) of the account in use; empty
    /// when signed out. The tokens stay in the account file.
    pub account: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            version: Settings::CURRENT_VERSION,
            memory_mb: 2048,
            window_width: 854,
            window_height: 480,
            github_proxy: String::new(),
            language: Language::ZhCn,
            theme: Theme::Light,
            accent: Settings::DEFAULT_ACCENT.to_string(),
            sidebar_mode: SidebarMode::Full,
            show_player_model: true,
            #[cfg(target_os = "linux")]
            disable_sandbox: false,
            #[cfg(target_os = "linux")]
            disable_xfilter: false,
            download_filter: crate::app::VersionFilter::All,
            account: String::new(),
        }
    }
}

impl Settings {
    /// The schema this build writes.
    pub const CURRENT_VERSION: u32 = 1;

    /// The blue the generated palette was built around.
    pub const DEFAULT_ACCENT: &'static str = "#2F7FC1";

    /// The smallest heap the picker will offer, matching the GUI's slider.
    pub const MIN_MEMORY_MB: u32 = 1024;
    /// A heap larger than this is almost certainly a typo, not a choice; the
    /// settings slider offers nothing above it either.
    pub const MAX_MEMORY_MB: u32 = 16_384;
    /// Anything outside this is not a window a game can use.
    pub const MIN_WINDOW: u32 = 320;
    pub const MAX_WINDOW: u32 = 16_384;

    /// Where the file lives under the portable data root.
    pub fn path(data_root: &Path) -> std::path::PathBuf {
        data_root.join("config.toml")
    }
}

/// Read the file, or the defaults when it is missing.
///
/// A parse error is returned as the second element so the caller can say what
/// happened instead of silently starting with different settings than the file
/// says.
pub fn load(path: &Path) -> (Settings, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Settings::default(), None)
        }
        Err(error) => {
            return (
                Settings::default(),
                Some(t!("core_settings_005", arg1 = path.display(), error = error).to_string()),
            )
        }
    };
    // The sidebar used to be a plain `sidebar_compact` bool. Read it so a file
    // written by that build keeps the choice instead of snapping back to full.
    let legacy_compact = toml::from_str::<toml::Value>(&text)
        .ok()
        .filter(|document| document.get("sidebar_mode").is_none())
        .and_then(|document| {
            document
                .get("sidebar_compact")
                .and_then(|value| value.as_bool())
        })
        .unwrap_or(false);

    match toml::from_str::<Settings>(&text) {
        Ok(settings) if settings.version > Settings::CURRENT_VERSION => (
            Settings::default(),
            Some(
                t!(
                    "core_settings_006",
                    arg1 = path.display(),
                    arg2 = settings.version
                )
                .to_string(),
            ),
        ),
        Ok(mut settings) => {
            if legacy_compact && settings.sidebar_mode == SidebarMode::Full {
                settings.sidebar_mode = SidebarMode::Compact;
            }
            settings.clamped()
        }
        Err(error) => (
            Settings::default(),
            Some(t!("core_settings_007", arg1 = path.display(), error = error).to_string()),
        ),
    }
}

impl Settings {
    /// Keep hand-edited values inside what the launcher can actually use.
    ///
    /// A `0` heap or window would be passed straight to the JVM/game as
    /// `-Xmx0M --width 0`, so an out-of-range value falls back instead of
    /// producing a launch that dies on startup.
    fn clamped(mut self) -> (Settings, Option<String>) {
        let mut notes = Vec::new();
        if self.version < Settings::CURRENT_VERSION {
            // Every field so far means the same thing in every version; record
            // the upgrade so the next save writes the new number.
            notes.push(
                t!(
                    "core_settings_008",
                    arg1 = self.version,
                    arg2 = Settings::CURRENT_VERSION
                )
                .to_string(),
            );
            self.version = Settings::CURRENT_VERSION;
        }
        if self.memory_mb == 0 {
            self.memory_mb = Settings::default().memory_mb;
            notes.push(t!("core_settings_009").to_string());
        } else if self.memory_mb > Settings::MAX_MEMORY_MB {
            self.memory_mb = Settings::MAX_MEMORY_MB;
            notes.push(t!("core_settings_010", arg1 = Settings::MAX_MEMORY_MB).to_string());
        } else if self.memory_mb < Settings::MIN_MEMORY_MB {
            self.memory_mb = Settings::MIN_MEMORY_MB;
            notes.push(t!("core_settings_011", arg1 = Settings::MIN_MEMORY_MB).to_string());
        }
        match normalize_accent_hex(&self.accent) {
            Some(accent) => self.accent = accent,
            None => {
                self.accent = Settings::DEFAULT_ACCENT.to_string();
                notes.push(t!("core_settings_012").to_string());
            }
        }
        for (label, value) in [
            ("window_width", &mut self.window_width),
            ("window_height", &mut self.window_height),
        ] {
            if *value == 0 {
                *value = Settings::default().window_width;
                notes.push(t!("core_settings_013", label = label).to_string());
            } else if *value > Settings::MAX_WINDOW {
                *value = Settings::MAX_WINDOW;
                notes.push(
                    t!(
                        "core_settings_014",
                        label = label,
                        arg1 = Settings::MAX_WINDOW
                    )
                    .to_string(),
                );
            } else if *value < Settings::MIN_WINDOW {
                *value = Settings::MIN_WINDOW;
                notes.push(
                    t!(
                        "core_settings_015",
                        label = label,
                        arg1 = Settings::MIN_WINDOW
                    )
                    .to_string(),
                );
            }
        }
        if notes.is_empty() {
            (self, None)
        } else {
            (self, Some(notes.join(t!("core_settings_016").as_ref())))
        }
    }
}

/// Canonical `#RRGGBB` form, or `None` when the input is not a six-digit hex color.
pub fn normalize_accent_hex(value: &str) -> Option<String> {
    let value = value.trim();
    let value = value.strip_prefix('#').unwrap_or(value);
    if value.len() != 6 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", value.to_ascii_uppercase()))
}

/// Write the settings atomically, so a crash cannot truncate them.
pub fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    let body = toml::to_string_pretty(settings)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    crate::fsutil::write_atomic(path, body.as_bytes(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_the_defaults_without_complaint() {
        let (settings, note) = load(Path::new("/nonexistent/config.toml"));
        assert_eq!(settings, Settings::default());
        assert!(note.is_none());
        #[cfg(target_os = "linux")]
        {
            assert!(!settings.disable_sandbox, "the sandbox is on by default");
            assert!(!settings.disable_xfilter, "the X11 filter is on by default");
        }
    }

    #[test]
    fn a_round_trip_keeps_every_value() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        let settings = Settings {
            version: Settings::CURRENT_VERSION,
            memory_mb: 4096,
            window_width: 1280,
            window_height: 720,
            github_proxy: "gh-proxy.com".into(),
            language: Language::EnUs,
            theme: Theme::Dark,
            accent: "#C7534E".into(),
            sidebar_mode: SidebarMode::Hover,
            show_player_model: false,
            #[cfg(target_os = "linux")]
            disable_sandbox: true,
            #[cfg(target_os = "linux")]
            disable_xfilter: true,
            download_filter: crate::app::VersionFilter::Snapshot,
            account: "Steve (1).json".into(),
        };
        save(&path, &settings).unwrap();
        assert_eq!(load(&path), (settings, None));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("memory_mb = 4096"), "{text}");
        assert!(text.contains("download_filter = \"snapshot\""), "{text}");
        assert!(text.contains("accent = \"#C7534E\""), "{text}");
        assert!(text.contains("language = \"en_us\""), "{text}");
        #[cfg(target_os = "linux")]
        {
            assert!(text.contains("disable_sandbox = true"), "{text}");
            assert!(text.contains("disable_xfilter = true"), "{text}");
        }
        assert!(!path.with_extension("toml.tmp").exists());
    }

    #[test]
    fn a_broken_file_falls_back_to_the_defaults_and_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "memory_mb = \"lots\"\n").unwrap();
        let (settings, note) = load(&path);
        assert_eq!(settings, Settings::default());
        assert!(note.unwrap().contains("解析失败"));
    }

    #[test]
    fn a_file_from_a_newer_build_is_refused_not_guessed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "version = 99\nmemory_mb = 8192\n").unwrap();
        let (settings, note) = load(&path);
        assert_eq!(settings, Settings::default());
        assert!(note.unwrap().contains("更新的版本"));
    }

    #[test]
    fn a_hand_edited_heap_or_window_is_kept_inside_what_can_run() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "memory_mb = 0\nwindow_width = 999999\n").unwrap();
        let (settings, note) = load(&path);
        assert_eq!(settings.memory_mb, Settings::default().memory_mb);
        assert_eq!(settings.window_width, Settings::MAX_WINDOW);
        let note = note.unwrap();
        assert!(note.contains("memory_mb"), "{note}");
        assert!(note.contains("window_width"), "{note}");
    }

    #[test]
    fn an_older_schema_is_upgraded_on_load() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "version = 0\nmemory_mb = 4096\n").unwrap();
        let (settings, note) = load(&path);
        assert_eq!(settings.version, Settings::CURRENT_VERSION);
        assert_eq!(settings.memory_mb, 4096);
        assert!(note.unwrap().contains("升级到"));
    }

    #[test]
    fn an_invalid_accent_falls_back_to_the_default_blue() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "accent = \"not-a-color\"\n").unwrap();
        let (settings, note) = load(&path);
        assert_eq!(settings.accent, Settings::DEFAULT_ACCENT);
        assert!(note.unwrap().contains("accent"));
    }

    #[test]
    fn an_accent_is_normalized_to_uppercase() {
        assert_eq!(
            normalize_accent_hex(" #2f7fc1 "),
            Some("#2F7FC1".to_string())
        );
        assert_eq!(normalize_accent_hex("#abc"), None);
        assert_eq!(normalize_accent_hex("#gggggg"), None);
    }

    #[test]
    fn a_legacy_compact_choice_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "version = 1\nsidebar_compact = true\n").unwrap();
        let (settings, note) = load(&path);
        assert!(note.is_none());
        assert_eq!(settings.sidebar_mode, SidebarMode::Compact);

        // An explicit mode wins over the leftover key.
        std::fs::write(
            &path,
            "version = 1\nsidebar_compact = true\nsidebar_mode = \"full\"\n",
        )
        .unwrap();
        assert_eq!(load(&path).0.sidebar_mode, SidebarMode::Full);
    }

    #[test]
    fn theme_and_account_survive_a_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        let settings = Settings {
            theme: Theme::Dark,
            account: "Alex.json".into(),
            ..Settings::default()
        };
        save(&path, &settings).unwrap();
        let (loaded, note) = load(&path);
        assert!(note.is_none());
        assert_eq!(loaded.theme, Theme::Dark);
        assert_eq!(loaded.account, "Alex.json");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("theme = \"dark\""), "{text}");
    }

    #[test]
    fn an_old_file_without_theme_or_account_still_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "memory_mb = 4096\n").unwrap();
        let (settings, note) = load(&path);
        assert!(note.is_none(), "{note:?}");
        assert_eq!(settings.theme, Theme::Light);
        assert_eq!(settings.download_filter, crate::app::VersionFilter::All);
        assert!(settings.account.is_empty());
    }

    #[test]
    fn a_bad_download_filter_is_a_parse_error_not_a_silent_reset() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "download_filter = \"beta\"\n").unwrap();
        let (settings, note) = load(&path);
        assert_eq!(settings, Settings::default());
        assert!(note.unwrap().contains("解析失败"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_old_gamescope_key_does_not_turn_the_x11_filter_off() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(
            &path,
            "version = 1\ndisable_gamescope = true\nuse_gamescope = false\n",
        )
        .unwrap();
        let (settings, note) = load(&path);
        assert!(note.is_none(), "{note:?}");
        assert!(
            !settings.disable_xfilter,
            "the X11 filter stays on by default"
        );
    }

    #[test]
    fn a_partial_file_keeps_the_missing_keys_at_their_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Settings::path(tmp.path());
        std::fs::write(&path, "memory_mb = 8192\n").unwrap();
        let settings = load(&path).0;
        assert_eq!(settings.memory_mb, 8192);
        assert_eq!(settings.window_width, Settings::default().window_width);
    }
}
