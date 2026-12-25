//! Big Game Mode's own per-game settings, kept apart from falcond's profile.
//!
//! A falcond profile (`<process>.conf` in [`crate::profiles::user_dir`]) is
//! root-owned, written through the helper, and read by falcond, which ignores
//! the fields it does not know. Big Game Mode's own per-game choices —
//! AI Graphics among them — are none of falcond's business, need no root to
//! change, and must not be mistaken for leftovers by the profile migration
//! (which drops fields falcond does not read). They live here, one small TOML
//! file per game in the user's configuration, keyed by the same process name
//! as the falcond profile.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::graphics::config::AiGraphicsConfig;

/// One game's Big Game Mode settings. Every field defaults, so a missing or
/// older file loads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    /// AI Graphics.
    pub ai_graphics: AiGraphicsConfig,
    /// `MangoHud` for this game: off, on (Vulkan layer) or forced (wrapper).
    pub mangohud: crate::mangohud::Mode,
    /// The Gamescope wrapper Big Game Mode put into the game's Steam launch
    /// options, so it can replace or remove exactly that
    /// (`crate::steam_gamescope`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steam_gamescope: Option<String>,
    /// The Steam apps that wrapper went into: how it is found once no game is
    /// known by this process. Empty in a file from before this was recorded.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steam_gamescope_apps: Vec<String>,
    /// Big Game Mode put `WINE_FULLSCREEN_FSR=0` into the game's Steam launch
    /// options: `OptiScaler` upscales it, and Wine FSR would be a second
    /// upscaler (`crate::steam_gamescope::set_wine_fsr_off`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub steam_wine_fsr_off: bool,
    /// The variables last asked for in front of the game's Steam launch
    /// options for its own launch settings (`crate::steam_gamescope`). What
    /// really went in, account by account, is recorded in the state
    /// directory's `steam/env-added.toml`; this field stands for every
    /// account only for a game set up before that record existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steam_env: Option<String>,
    /// The game's own launch settings (Gamescope, Wine FSR, vkBasalt), over
    /// Tuning's; what it leaves unset follows Tuning.
    #[serde(skip_serializing_if = "crate::game_launch::GameLaunch::is_empty")]
    pub launch: crate::game_launch::GameLaunch,
    /// Proton's FSR 4 upgrade for a game Heroic starts, from AI Graphics:
    /// its variables go into the game's settings in Heroic
    /// (`crate::heroic_launch`), as a Steam game's go into its launch
    /// options.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub heroic_fsr4_upgrade: bool,
    /// The Steam accounts whose launch options for this game Big Game Mode
    /// put `FSR4_UPGRADE=1` (and, where there was none, `%command%`) into,
    /// from AI Graphics: only that is taken out again, and a variable the
    /// user wrote stays. Unset for a game set up before this was recorded,
    /// whose variable is taken out wherever it is, and nothing else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steam_fsr4_upgrade: Option<Vec<crate::graphics::fsr4_upgrade::Added>>,
    /// What is still to come out of the game's Steam launch options.
    #[serde(skip_serializing_if = "SteamOwedOff::is_nothing")]
    pub steam_owed_off: SteamOwedOff,
    /// What Big Game Mode wrote into the game's settings in Heroic, one entry
    /// per settings file, so it can replace or remove exactly that
    /// (`crate::heroic_launch`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub heroic: Vec<crate::heroic_launch::Written>,
}

/// What an open Steam kept in a game's launch options when its profile was
/// deleted or renamed, to be taken out once Steam is closed
/// (`crate::turbo_preset::follow_owed`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SteamOwedOff {
    /// Gamescope and the game's variables.
    pub launch: bool,
    /// Proton's FSR 4 upgrade.
    pub fsr4: bool,
}

impl SteamOwedOff {
    fn is_nothing(&self) -> bool {
        *self == Self::default()
    }
}

impl GameSettings {
    /// Whether the game's Steam launch options were last asked to hold
    /// Gamescope or a variable from Big Game Mode.
    pub(crate) fn has_launch_options(&self) -> bool {
        self.steam_gamescope.is_some() || self.steam_env.is_some() || self.steam_wine_fsr_off
    }
}

/// The folder the per-game files are in.
#[must_use]
pub fn dir() -> PathBuf {
    crate::paths::config_home().join("bigame-mode/games")
}

/// The processes that have settings here, in order.
pub(crate) fn names() -> Vec<String> {
    let Ok(files) = std::fs::read_dir(dir()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = files
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".toml")?.to_owned()))
        .collect();
    names.sort();
    names
}

/// Whether `name` can be a file name here: no path separators, not `.`/`..`.
/// Wider than [`crate::profiles::valid_name`]: a game that falcond can have no
/// profile for keeps its launch settings all the same.
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._+-()".contains(c))
}

/// The file for the game whose process is `name`, in `folder`.
///
/// # Errors
/// Returns an error if `name` could name a path outside the folder.
pub fn path_in(folder: &Path, name: &str) -> Result<PathBuf> {
    anyhow::ensure!(valid(name), "not a usable game name: {name:?}");
    Ok(folder.join(format!("{name}.toml")))
}

/// The file for the game whose process is `name`.
///
/// # Errors
/// Returns an error if `name` could name a path outside the folder.
pub(crate) fn path(name: &str) -> Result<PathBuf> {
    path_in(&dir(), name)
}

/// Load the settings for `name`; defaults when there are none.
///
/// # Errors
/// Returns an error if the file exists but cannot be read or parsed — a
/// broken file is reported, not silently replaced with defaults.
pub fn load(name: &str) -> Result<GameSettings> {
    load_from(&dir(), name)
}

/// [`load`] from `folder`.
///
/// # Errors
/// As [`load`].
pub fn load_from(folder: &Path, name: &str) -> Result<GameSettings> {
    let p = path_in(folder, name)?;
    match std::fs::read_to_string(&p) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parse {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(GameSettings::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

/// Load the settings for `name` from `folder` to change and save them. A
/// damaged file is set aside beside itself, under the path returned, and the
/// settings start from the defaults.
///
/// # Errors
/// Returns an error if the file cannot be read, or not set aside: saving
/// then would write over what it holds.
#[expect(clippy::disallowed_methods, reason = "kept: sets a damaged file aside")]
fn load_to_change_from(folder: &Path, name: &str) -> Result<(GameSettings, Option<PathBuf>)> {
    let error = match load_from(folder, name) {
        Ok(settings) => return Ok((settings, None)),
        Err(e) => e,
    };
    let damaged = error.is::<toml::de::Error>()
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::InvalidData);
    if !damaged {
        return Err(error);
    }
    let file = path_in(folder, name)?;
    // An earlier one is kept: it may hold the only record of what is in the
    // game's launchers.
    let bad = |n: u32| folder.join(format!("{name}.toml.bad{n}"));
    let mut n = 1;
    while bad(n).exists() {
        n += 1;
    }
    let aside = bad(n);
    std::fs::rename(&file, &aside).with_context(|| format!("set aside {}", file.display()))?;
    tracing::warn!(file = %aside.display(), error = %format!("{error:#}"), "a game's damaged settings file was set aside");
    Ok((GameSettings::default(), Some(aside)))
}

/// Change the settings for `name`: no other change to a game's settings or
/// launcher runs meanwhile, and nothing is written when nothing changed.
///
/// # Errors
/// Returns an error, and changes nothing, if the settings cannot be read or
/// written.
pub fn change(name: &str, change: impl FnOnce(&mut GameSettings)) -> Result<()> {
    let _alone = crate::launcher_change::alone();
    change_in(&dir(), name, &load(name)?, change)
}

/// [`change`] in `folder`, a damaged file being set aside first, under the
/// path returned.
///
/// # Errors
/// As `load_to_change_from`, and if the settings cannot be written.
pub fn change_or_start_over(
    folder: &Path,
    name: &str,
    change: impl FnOnce(&mut GameSettings),
) -> Result<Option<PathBuf>> {
    let _alone = crate::launcher_change::alone();
    let (settings, aside) = load_to_change_from(folder, name)?;
    change_in(folder, name, &settings, change)?;
    Ok(aside)
}

fn change_in(
    folder: &Path,
    name: &str,
    before: &GameSettings,
    change: impl FnOnce(&mut GameSettings),
) -> Result<()> {
    let mut settings = before.clone();
    change(&mut settings);
    if settings == *before {
        return Ok(());
    }
    save_to(folder, name, &settings)
}

/// Save the settings for `name` into `folder`.
///
/// # Errors
/// Returns an error if the folder or file cannot be written.
pub(crate) fn save_to(folder: &Path, name: &str, settings: &GameSettings) -> Result<()> {
    let p = path_in(folder, name)?;
    crate::whole_file::save(&p, toml::to_string_pretty(settings)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::config::Mode;

    #[test]
    fn names_that_could_escape_the_folder_are_refused() {
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "x\0y"] {
            assert!(path(bad).is_err(), "{bad:?}");
        }
        for ok in ["SOTTR.exe", "Dead by Daylight", "PioneerGame.exe", "cs2"] {
            assert!(path(ok).is_ok(), "{ok:?}");
        }
    }

    #[test]
    fn settings_round_trip_and_a_missing_file_is_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        assert_eq!(load_from(d, "SOTTR.exe").unwrap(), GameSettings::default());
        let mut s = GameSettings::default();
        s.ai_graphics.mode = Mode::Recommended;
        save_to(d, "SOTTR.exe", &s).unwrap();
        assert_eq!(load_from(d, "SOTTR.exe").unwrap(), s);
        assert!(d.join("SOTTR.exe.toml").is_file());
        std::fs::write(d.join("bad.toml"), "ai_graphics = 3").unwrap();
        assert!(
            load_from(d, "bad").is_err(),
            "a broken file is reported, not replaced"
        );
    }

    #[test]
    fn damaged_settings_are_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let file = d.join("SOTTR.exe.toml");
        assert_eq!(
            load_to_change_from(d, "SOTTR.exe").unwrap(),
            (GameSettings::default(), None)
        );
        for (damage, aside) in [
            (&b"mangohud = "[..], "SOTTR.exe.toml.bad1"),
            (&b"mangohud = \"\xff\""[..], "SOTTR.exe.toml.bad2"),
        ] {
            std::fs::write(&file, damage).unwrap();
            assert_eq!(
                load_to_change_from(d, "SOTTR.exe").unwrap(),
                (GameSettings::default(), Some(d.join(aside)))
            );
            assert_eq!(std::fs::read(d.join(aside)).unwrap(), damage);
            assert!(!file.exists());
        }
    }

    /// Guards: concurrency: two pages saving one game's settings.
    #[test]
    fn changes_made_at_once_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::thread::scope(|scope| {
            for n in 0..8 {
                scope.spawn(move || {
                    for _ in 0..25 {
                        change_or_start_over(d, "SOTTR.exe", |s| {
                            s.launch.frame_limit += 1;
                            s.heroic.push(crate::heroic_launch::Written {
                                file: n.to_string(),
                                ..crate::heroic_launch::Written::default()
                            });
                        })
                        .unwrap();
                    }
                });
            }
        });
        let settings = load_from(d, "SOTTR.exe").unwrap();
        assert_eq!(
            (settings.launch.frame_limit, settings.heroic.len()),
            (200, 200)
        );
    }

    #[test]
    fn unreadable_settings_stay_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("SOTTR.exe.toml");
        std::fs::create_dir(&file).unwrap();
        assert!(load_to_change_from(dir.path(), "SOTTR.exe").is_err());
        assert!(file.is_dir());
    }

    #[test]
    fn a_file_from_before_a_games_own_launch_settings_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(
            d.join("SOTTR.exe.toml"),
            "mangohud = \"on\"\nsteam_gamescope = \"gamescope -f --\"\n\n[ai_graphics]\nmode = \"recommended\"\n",
        )
        .unwrap();
        let s = load_from(d, "SOTTR.exe").unwrap();
        assert_eq!(s.mangohud, crate::mangohud::Mode::On);
        assert_eq!(s.steam_gamescope.as_deref(), Some("gamescope -f --"));
        assert!(s.launch.is_empty() && s.steam_env.is_none());

        // Its own values round-trip, and none are written when there are none.
        let mut s = s;
        s.launch.render = Some((1280, 720));
        s.launch.vkbasalt = Some(true);
        save_to(d, "SOTTR.exe", &s).unwrap();
        assert_eq!(load_from(d, "SOTTR.exe").unwrap(), s);
        save_to(d, "plain", &GameSettings::default()).unwrap();
        let text = std::fs::read_to_string(d.join("plain.toml")).unwrap();
        assert!(!text.contains("launch"), "{text}");
    }

    #[test]
    fn the_accounts_given_the_fsr4_upgrade_are_kept_and_unset_reads_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        // A file from before: nothing recorded, not even an empty list.
        std::fs::write(d.join("Game.exe.toml"), "heroic_fsr4_upgrade = false\n").unwrap();
        assert_eq!(load_from(d, "Game.exe").unwrap().steam_fsr4_upgrade, None);
        let mut s = GameSettings {
            steam_fsr4_upgrade: Some(vec![crate::graphics::fsr4_upgrade::Added {
                account: "1234".into(),
                app: Some("10".into()),
                command: true,
            }]),
            ..GameSettings::default()
        };
        save_to(d, "Game.exe", &s).unwrap();
        assert_eq!(load_from(d, "Game.exe").unwrap(), s);
        s.steam_fsr4_upgrade = Some(Vec::new());
        save_to(d, "Game.exe", &s).unwrap();
        assert_eq!(
            load_from(d, "Game.exe").unwrap().steam_fsr4_upgrade,
            Some(Vec::new()),
            "an empty list is not the unset of an older file"
        );
    }
}
