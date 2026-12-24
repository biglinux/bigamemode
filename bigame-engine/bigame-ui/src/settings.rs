//! User settings persistence (window geometry, last tab, theme).
//!
//! Settings stored as TOML in `$XDG_CONFIG_HOME/bigame-mode/settings.toml`.
//!
//! The theme keys carry a history. Before there was a choice, `theme` and
//! `color_scheme` did not exist, and their absence in a file *is* a choice:
//! the Default design and the desktop's colour scheme. A new installation
//! opens in Gamer + Dark, so that is what a *missing file* means, never a
//! missing key. [`load`] tells the two apart, and the first save writes the
//! values out, so the file's meaning stays fixed from then on. A file that
//! does not parse is read as a missing one, and a copy of it is kept beside it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Persisted user preferences.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, as in the preferences file"
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub window_width: i32,
    pub window_height: i32,
    pub maximized: bool,
    pub last_tab: String,
    /// The colour scheme the user chose from the menu (`"dark"` or
    /// `"light"`); absent, the desktop's is followed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<String>,
    /// The interface design (`"gamer"`); absent, the default design
    /// (theme.rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Enable desktop notifications on game launch/exit.
    pub notifications_enabled: bool,
    /// Ping target for network latency telemetry.
    pub ping_target: String,
    /// Offer a profile when a game falcond has no profile for starts.
    pub offer_profiles: bool,
    /// Show the welcome screen when the window first opens.
    pub show_welcome: bool,
    /// Every page and setting: Tuning, Details, Logs and the technical
    /// rows. Off (the default), the application shows what anyone needs —
    /// Turbo, what games should favour, the games — and nothing that takes
    /// knowing the hardware.
    pub advanced_mode: bool,
    /// Ask `ProtonDB`, Are We Anti-Cheat Yet? and Steam about the library's
    /// games (`bigame_core::game_info`). Off, nothing is asked, and what
    /// was kept is still shown.
    pub game_info_online: bool,
    /// Show the Linux rating on the game cards.
    pub show_linux_rating: bool,
    /// Show the anti-cheat status on the game cards.
    pub show_anticheat: bool,
    /// Show Steam's player counts on the game cards, and ask for them.
    pub show_players: bool,
    /// Keys this version does not know, kept for the one that wrote them.
    #[serde(flatten)]
    pub other_keys: toml::Table,
}

impl Default for Settings {
    /// What a *key* means when it is missing from a file that exists.
    fn default() -> Self {
        Self {
            window_width: 800,
            window_height: 600,
            maximized: false,
            // Home is where a first start lands: Turbo is the one thing a
            // beginner needs (views/home.rs).
            last_tab: String::from("home"),
            color_scheme: None,
            theme: None,
            notifications_enabled: true,
            ping_target: String::from("1.1.1.1"),
            offer_profiles: true,
            // An existing user who upgrades sees it once too: it is where
            // the features they have not met yet are listed.
            show_welcome: true,
            advanced_mode: false,
            game_info_online: true,
            show_linux_rating: true,
            show_anticheat: true,
            show_players: true,
            other_keys: toml::Table::new(),
        }
    }
}

impl Settings {
    /// What a new installation gets: the Gamer design in its dark scheme.
    /// Everything else is as [`Settings::default`].
    #[must_use]
    pub fn first_run() -> Self {
        Self {
            theme: Some("gamer".to_owned()),
            color_scheme: Some("dark".to_owned()),
            ..Self::default()
        }
    }

    /// The settings in the file at `path`: with none, or one that does not
    /// parse, those of a first run.
    fn load_from(path: &Path) -> Self {
        bigame_core::whole_file::read(path, |text| toml::from_str(text))
            .unwrap_or_else(Self::first_run)
    }
}

/// Something told whenever advanced mode is switched.
type AdvancedListener = Box<dyn Fn(bool)>;

thread_local! {
    static ADVANCED: std::cell::RefCell<Vec<AdvancedListener>> =
        std::cell::RefCell::new(Vec::new());
}

/// Call `f` with whether advanced mode is on, now and whenever it is
/// switched. Main thread only.
pub fn follow_advanced(f: impl Fn(bool) + 'static) {
    f(load().advanced_mode);
    ADVANCED.with(|a| a.borrow_mut().push(Box::new(f)));
}

/// Something told whenever a game information setting changes.
type GameInfoListener = Box<dyn Fn(&Settings)>;

thread_local! {
    static GAME_INFO: std::cell::RefCell<Vec<GameInfoListener>> =
        std::cell::RefCell::new(Vec::new());
}

/// Call `f` whenever one of the game information settings is changed in
/// Settings. Main thread only.
pub fn follow_game_info(f: impl Fn(&Settings) + 'static) {
    GAME_INFO.with(|a| a.borrow_mut().push(Box::new(f)));
}

/// Change the game information settings with `edit`, keep them, and tell
/// everything that follows them.
///
/// # Errors
/// Returns an error when the settings cannot be written; nothing is told
/// then.
pub fn set_game_info(edit: impl FnOnce(&mut Settings)) -> anyhow::Result<()> {
    let mut s = load();
    edit(&mut s);
    try_save(&s)?;
    GAME_INFO.with(|a| {
        for f in a.borrow().iter() {
            f(&s);
        }
    });
    Ok(())
}

/// Switch advanced mode, keep it, and tell everything that follows it.
///
/// # Errors
/// Returns an error when the settings cannot be written; nothing is told
/// then.
pub fn set_advanced(on: bool) -> anyhow::Result<()> {
    let mut s = load();
    s.advanced_mode = on;
    try_save(&s)?;
    ADVANCED.with(|a| {
        for f in a.borrow().iter() {
            f(on);
        }
    });
    Ok(())
}

/// Settings file path: `$XDG_CONFIG_HOME/bigame-mode/settings.toml`.
fn settings_path() -> PathBuf {
    bigame_core::paths::config_home()
        .join("bigame-mode")
        .join("settings.toml")
}

/// Load settings from disk. With no file (a first run) the first-run
/// defaults; with a file, its keys, the missing ones at their old meaning.
#[must_use]
pub fn load() -> Settings {
    Settings::load_from(&settings_path())
}

/// Save settings to disk, logging a failure. For what the user switched
/// and must hear about when it is not kept, [`try_save`].
pub fn save(settings: &Settings) {
    if let Err(e) = try_save(settings) {
        tracing::warn!(error = %format!("{e:#}"), "could not save the settings");
    }
}

/// Save settings to disk.
///
/// # Errors
/// Returns an error when the file cannot be written; the previous file is
/// then left as it was.
pub fn try_save(settings: &Settings) -> anyhow::Result<()> {
    let content = toml::to_string_pretty(settings)?;
    bigame_core::whole_file::save(&settings_path(), content.as_bytes())
}

/// The XDG autostart entry that starts Big Game Mode hidden at login.
fn autostart_path() -> PathBuf {
    bigame_core::paths::config_home()
        .join("autostart")
        .join("com.biglinux.BiGameMode.desktop")
}

/// Whether Big Game Mode starts in the background at login.
#[must_use]
pub fn starts_at_login() -> bool {
    std::fs::read_to_string(autostart_path()).is_ok_and(|entry| entry_starts(&entry))
}

/// Whether the desktop starts this autostart entry. Its own settings switch
/// one off with either key instead of deleting it.
fn entry_starts(entry: &str) -> bool {
    !entry.lines().any(|line| {
        line.split_once('=')
            .is_some_and(|(key, value)| match (key.trim(), value.trim()) {
                ("Hidden", "true") => true,
                ("X-GNOME-Autostart-enabled", value) => value.eq_ignore_ascii_case("false"),
                _ => false,
            })
    })
}

/// Start, or stop starting, in the background at login.
///
/// A per-user XDG autostart entry, so nothing system-wide changes and
/// removing the file undoes it completely.
///
/// # Errors
/// Returns an error if the entry could not be written or removed.
pub fn set_starts_at_login(enabled: bool) -> anyhow::Result<()> {
    let path = autostart_path();
    if !enabled {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    bigame_core::whole_file::save(&path, AUTOSTART_ENTRY.as_bytes())
}

/// The autostart entry. `TryExec`: once the package is removed, the desktop
/// skips the entry instead of trying to run a program that is gone at
/// every login.
const AUTOSTART_ENTRY: &str = "[Desktop Entry]\nType=Application\nName=Big Game Mode\n\
    TryExec=bigame-ui\nExec=bigame-ui --background\nIcon=com.biglinux.BiGameMode\n\
    NoDisplay=true\nX-GNOME-Autostart-enabled=true\n";

/// What earlier versions wrote.
const OLDER_ENTRIES: &[&str] = &[
    "[Desktop Entry]\nType=Application\nName=BiGame-mode\nExec=bigame-ui --background\n\
     Icon=com.biglinux.BiGameMode\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
    "[Desktop Entry]\nType=Application\nName=Big Game Mode\nExec=bigame-ui --background\n\
     Icon=com.biglinux.BiGameMode\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
];

/// Bring an autostart entry an older version wrote up to [`AUTOSTART_ENTRY`];
/// no entry stays no entry, and one changed since stays as it is.
pub fn refresh_autostart_entry() {
    if let Err(e) = refresh_entry(&autostart_path()) {
        tracing::warn!(error = %format!("{e:#}"), "could not update the autostart entry");
    }
}

fn refresh_entry(path: &Path) -> anyhow::Result<()> {
    match std::fs::read_to_string(path) {
        Ok(text) if OLDER_ENTRIES.contains(&text.as_str()) => {
            bigame_core::whole_file::save(path, AUTOSTART_ENTRY.as_bytes())
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Design, Scheme};

    fn theme_of(s: &Settings) -> (Design, Scheme) {
        (
            Design::from_setting(s.theme.as_deref()),
            Scheme::from_setting(s.color_scheme.as_deref()),
        )
    }

    #[test]
    fn a_new_installation_opens_in_gamer_dark() {
        let s = Settings::load_from(&temp_dir("none").join("settings.toml"));
        assert_eq!(theme_of(&s), (Design::Gamer, Scheme::Dark));
        assert_eq!(s.last_tab, "home");
    }

    #[test]
    fn an_older_file_without_the_keys_keeps_default_and_system() {
        // Written by a version that had no theme choice.
        let legacy = "window_width = 1024\nwindow_height = 700\nmaximized = false\n\
                      last_tab = \"dashboard\"\nnotifications_enabled = true\n\
                      ping_target = \"1.1.1.1\"\n";
        let s = toml::from_str::<Settings>(legacy).unwrap();
        assert_eq!(theme_of(&s), (Design::Default, Scheme::System));
        assert_eq!((s.window_width, s.last_tab.as_str()), (1024, "dashboard"));
    }

    #[test]
    fn a_choice_survives_a_round_trip_through_the_file() {
        // Default: the absence of the key in a file that exists.
        let mut s = Settings::first_run();
        s.theme = Design::Default.to_setting();
        let text = toml::to_string_pretty(&s).unwrap();
        assert!(!text.contains("theme"), "{text}");
        assert_eq!(theme_of(&toml::from_str(&text).unwrap()).0, Design::Default);

        // Light: written explicitly.
        s.color_scheme = Scheme::Light.to_setting();
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(theme_of(&toml::from_str(&text).unwrap()).1, Scheme::Light);

        // Gamer + Dark from a first run, saved once, read back the same.
        let text = toml::to_string_pretty(&Settings::first_run()).unwrap();
        assert!(text.contains("theme = \"gamer\"") && text.contains("color_scheme = \"dark\""));
        assert_eq!(
            theme_of(&toml::from_str(&text).unwrap()),
            (Design::Gamer, Scheme::Dark)
        );
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bigame-ui-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn an_older_autostart_entry_gets_try_exec_and_none_is_not_created() {
        let dir = temp_dir("autostart");
        let path = dir.join("com.biglinux.BiGameMode.desktop");
        refresh_entry(&path).unwrap();
        assert!(!path.exists());
        std::fs::create_dir_all(&dir).unwrap();
        for older in OLDER_ENTRIES {
            std::fs::write(&path, older).unwrap();
            refresh_entry(&path).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), AUTOSTART_ENTRY);
        }
        // Switched off in the desktop's settings: it stays off.
        let off = AUTOSTART_ENTRY.replace("enabled=true", "enabled=false");
        std::fs::write(&path, &off).unwrap();
        refresh_entry(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), off);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_entry_switched_off_elsewhere_does_not_start() {
        assert!(entry_starts(AUTOSTART_ENTRY));
        assert!(!entry_starts(&format!("{AUTOSTART_ENTRY}Hidden=true\n")));
        assert!(!entry_starts(
            &AUTOSTART_ENTRY.replace("enabled=true", "enabled=false")
        ));
    }

    #[test]
    fn a_damaged_file_is_a_first_run_and_is_kept() {
        let dir = temp_dir("damaged");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, "not = [toml").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::first_run());
        let kept = std::fs::read_to_string(dir.join("settings.toml.unusable")).unwrap();
        assert_eq!(kept, "not = [toml");

        // What a newer version wrote outlives a save.
        std::fs::write(
            &path,
            "last_tab = \"home\"\nlater = 1\n[newer]\non = true\n",
        )
        .unwrap();
        let text = toml::to_string_pretty(&Settings::load_from(&path)).unwrap();
        assert!(text.contains("later = 1") && text.contains("[newer]\non = true"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
