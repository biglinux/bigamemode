//! User settings persistence (window geometry, last tab, theme).
//!
//! Settings stored as TOML in `$XDG_CONFIG_HOME/bigame-mode/settings.toml`.
//!
//! The theme keys carry a history. Before there was a choice, `theme` and
//! `color_scheme` did not exist, and their absence in a file *is* a choice:
//! the Default design and the desktop's colour scheme. A new installation
//! opens in Gamer + Dark, so that is what a *missing file* means — never a
//! missing key. [`load`] tells the two apart, and the first save writes the
//! values out, so the file's meaning stays fixed from then on.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Persisted user preferences.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, as in the preferences file"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub window_width: i32,
    pub window_height: i32,
    pub maximized: bool,
    pub last_tab: String,
    /// The colour scheme the user chose from the menu (`"dark"` or
    /// `"light"`); absent, the desktop's is followed. (An older `dark_mode`
    /// key is ignored: it was never read or written.)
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

    /// The settings a file's text means: a file that does not parse is
    /// treated as absent rather than as a file with every key missing, so a
    /// damaged file cannot turn an existing user's Default into Gamer.
    #[must_use]
    pub fn from_file(text: Option<&str>) -> Self {
        match text {
            Some(t) => toml::from_str(t).unwrap_or_else(|_| Self::first_run()),
            None => Self::first_run(),
        }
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
pub fn set_game_info(edit: impl FnOnce(&mut Settings)) -> std::io::Result<()> {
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
pub fn set_advanced(on: bool) -> std::io::Result<()> {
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

/// Load settings from disk. With no file — a first run — the first-run
/// defaults; with a file, its keys, the missing ones at their old meaning.
#[must_use]
pub fn load() -> Settings {
    let path = settings_path();
    Settings::from_file(std::fs::read_to_string(&path).ok().as_deref())
}

/// Save settings to disk, logging a failure. For what the user switched
/// and must hear about when it is not kept, [`try_save`].
pub fn save(settings: &Settings) {
    if let Err(e) = try_save(settings) {
        tracing::warn!(error = %e, "could not save the settings");
    }
}

/// Save settings to disk.
///
/// # Errors
/// Returns an error when the file cannot be written; the previous file is
/// then left as it was.
pub fn try_save(settings: &Settings) -> std::io::Result<()> {
    let content = toml::to_string_pretty(settings).map_err(std::io::Error::other)?;
    write_atomic(&settings_path(), content.as_bytes())
}

/// Write `path` whole or not at all: into a file beside it, then renamed
/// over it. A write cut short (a full disk) leaves the old file, never an
/// empty one, which would read as a file with every key missing and bring
/// back choices the user had turned off.
pub(crate) fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let written = std::fs::write(&tmp, content);
    match written.and_then(|()| std::fs::rename(&tmp, path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// The XDG autostart entry that starts Big Game Mode hidden at login.
fn autostart_path() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(
        config
            .join("autostart")
            .join("com.biglinux.BiGameMode.desktop"),
    )
}

/// Whether Big Game Mode starts in the background at login.
#[must_use]
pub fn starts_at_login() -> bool {
    autostart_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_some_and(|entry| entry_starts(&entry))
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
pub fn set_starts_at_login(enabled: bool) -> std::io::Result<()> {
    let Some(path) = autostart_path() else {
        return Ok(());
    };
    if !enabled {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    write_atomic(&path, AUTOSTART_ENTRY.as_bytes())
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
    let Some(path) = autostart_path() else {
        return;
    };
    if let Err(e) = refresh_entry(&path) {
        tracing::warn!(error = %e, "could not update the autostart entry");
    }
}

fn refresh_entry(path: &Path) -> std::io::Result<()> {
    match std::fs::read_to_string(path) {
        Ok(text) if OLDER_ENTRIES.contains(&text.as_str()) => {
            write_atomic(path, AUTOSTART_ENTRY.as_bytes())
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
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
        let s = Settings::from_file(None);
        assert_eq!(theme_of(&s), (Design::Gamer, Scheme::Dark));
        assert_eq!(s.last_tab, "home");
    }

    #[test]
    fn an_older_file_without_the_keys_keeps_default_and_system() {
        // Written by a version that had no theme choice.
        let legacy = "window_width = 1024\nwindow_height = 700\nmaximized = false\n\
                      last_tab = \"dashboard\"\nnotifications_enabled = true\n\
                      ping_target = \"1.1.1.1\"\n";
        let s = Settings::from_file(Some(legacy));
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
        assert_eq!(
            theme_of(&Settings::from_file(Some(&text))).0,
            Design::Default
        );

        // Light: written explicitly.
        s.color_scheme = Scheme::Light.to_setting();
        let text = toml::to_string_pretty(&s).unwrap();
        assert_eq!(theme_of(&Settings::from_file(Some(&text))).1, Scheme::Light);

        // Gamer + Dark from a first run, saved once, read back the same.
        let text = toml::to_string_pretty(&Settings::first_run()).unwrap();
        assert!(text.contains("theme = \"gamer\"") && text.contains("color_scheme = \"dark\""));
        assert_eq!(
            theme_of(&Settings::from_file(Some(&text))),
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
    fn a_save_replaces_the_file_whole_and_leaves_nothing_beside_it() {
        let dir = temp_dir("atomic");
        let path = dir.join("bigame-mode").join("settings.toml");
        write_atomic(&path, b"theme = \"gamer\"\n").unwrap();
        write_atomic(&path, b"maximized = true\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "maximized = true\n"
        );
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["settings.toml"]);
        // A write that cannot happen leaves the old file and reports it.
        let blocked = dir.join("bigame-mode").join("settings.toml.tmp");
        std::fs::create_dir(&blocked).unwrap();
        assert!(write_atomic(&path, b"theme = \"default\"\n").is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "maximized = true\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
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
    fn a_file_that_does_not_parse_is_a_first_run_not_a_legacy_file() {
        // Neither meaning is certain; first-run defaults lose nothing that
        // could be read.
        assert_eq!(
            Settings::from_file(Some("not = [toml")),
            Settings::first_run()
        );
    }
}
