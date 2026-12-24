//! Persistence for global video-enhancement settings (upscaling + frame generation).
//!
//! Stored as TOML in `$XDG_CONFIG_HOME/bigame-mode/video.toml`.
//! These are the global defaults; a game's profile overrides the Gamescope part
//! (see `crate::launcher`).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::error::UserError;
use crate::models::{FrameGenSettings, UpscalingSettings};
use crate::text::N_;

/// Combined video configuration stored as a single TOML file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    /// Spatial upscaling pipeline (Gamescope, Wine FSR, vkBasalt).
    pub upscaling: UpscalingSettings,
    /// Frame generation backend and parameters.
    pub frame_gen: FrameGenSettings,
}

/// Where the launch settings are kept.
#[must_use]
pub fn config_path() -> PathBuf {
    config_dir().join("bigame-mode").join("video.toml")
}

fn config_dir() -> PathBuf {
    crate::paths::config_home()
}

/// The launch settings kept, or the defaults: with no file, and with one that
/// is not TOML, of which a copy is kept beside it. A value this version does
/// not know, of a newer one, reads as its default and stays in the file.
#[must_use]
pub fn load() -> VideoConfig {
    load_from(&config_path())
}

/// Load video config from a specific file.
///
/// Exists so tests can supply their own path: `XDG_CONFIG_HOME` is
/// process-global, and mutating it while `cargo test` runs tests in parallel
/// threads races them and can write into the real user profile.
#[must_use]
pub fn load_from(path: &Path) -> VideoConfig {
    crate::whole_file::read(path, str::parse::<toml::Table>)
        .map(known)
        .unwrap_or_default()
}

/// The settings `file` holds, each value that does not read left at its
/// default.
fn known(file: toml::Table) -> VideoConfig {
    if let Ok(cfg) = file.clone().try_into() {
        return cfg;
    }
    let mut good = toml::Table::new();
    for (section, values) in file {
        let toml::Value::Table(values) = values else {
            continue;
        };
        for (key, value) in values {
            let mut with = good.clone();
            let entry = with
                .entry(&section)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let toml::Value::Table(entry) = entry {
                entry.insert(key, value);
            }
            if with.clone().try_into::<VideoConfig>().is_ok() {
                good = with;
            }
        }
    }
    good.try_into().unwrap_or_default()
}

/// Change the launch settings from `was` to `now`: only the values that
/// differ are written, over the file as it is at this moment, so a change
/// made elsewhere and what another version wrote stay. A copy of a file that
/// is not TOML is kept beside it, as `video.toml.unusable`.
///
/// Also writes the corresponding systemd user environment.d snippet so the
/// computed env vars (Wine FSR, vkBasalt) reach game processes spawned
/// outside our launcher (notably Steam-launched games).
///
/// Returns `Ok(Some(error))` when the settings were saved but environment.d
/// or the running session could not be brought to them: games started now
/// do not get the change, and the caller says so.
///
/// # Errors
/// Returns an error if the file exists and cannot be read, or cannot be
/// written.
pub fn change(was: &VideoConfig, now: &VideoConfig) -> Result<Option<anyhow::Error>> {
    let saved = change_at(&config_path(), was, now)?;
    // The settings are saved either way; the session part is reported apart.
    let unsynced = write_env_file(&saved).err();
    if let Some(e) = &unsynced {
        tracing::warn!(error = %format!("{e:#}"), "saved, but the session environment was not updated");
    }
    Ok(unsynced)
}

/// [`change`] in the file at `path`, without touching `environment.d`: the
/// settings the file then holds.
fn change_at(path: &Path, was: &VideoConfig, now: &VideoConfig) -> Result<VideoConfig> {
    let mut file = match std::fs::read(path) {
        Ok(bytes) => settings_table(&bytes).unwrap_or_else(|e| {
            crate::whole_file::keep_copy(path, &bytes, &format!("{e:#}"));
            toml::Table::new()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let table = |cfg| toml::Table::try_from(cfg).context("serialize video config");
    lay_over(&mut file, &table(was)?, &table(now)?);
    let content = toml::to_string_pretty(&file).context("serialize video config")?;
    // Written in one rename: a file cut short by a crash or a full disk
    // reads as no file, and every setting in it would fall back to default.
    crate::whole_file::save(path, &content).context("write video config")?;
    Ok(known(file))
}

/// What a settings file holds, unknown keys and values included.
fn settings_table(bytes: &[u8]) -> Result<toml::Table> {
    Ok(std::str::from_utf8(bytes)?.parse()?)
}

/// Bring `file` to every value `now` has and `was` does not.
fn lay_over(file: &mut toml::Table, was: &toml::Table, now: &toml::Table) {
    let none = toml::Table::new();
    for (key, value) in now {
        if let toml::Value::Table(value) = value {
            let was = was
                .get(key)
                .and_then(toml::Value::as_table)
                .unwrap_or(&none);
            let entry = file
                .entry(key)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if let toml::Value::Table(entry) = entry {
                lay_over(entry, was, value);
            }
        } else if was.get(key) != Some(value) {
            file.insert(key.clone(), value.clone());
        }
    }
    for key in was.keys().filter(|key| !now.contains_key(*key)) {
        file.remove(key);
    }
}

/// The session environment file: `~/.config/environment.d/bigame-mode.conf`.
pub(crate) fn env_file_path() -> PathBuf {
    crate::paths::config_home()
        .join("environment.d")
        .join("bigame-mode.conf")
}

/// Every variable Big Game Mode puts in the session environment. One that is
/// not wanted any more is removed from the running session, not only from
/// the file: otherwise turning Wine FSR or vkBasalt off left it in force for
/// every game until the next login.
pub const SESSION_KEYS: &[&str] = &[
    "WINE_FULLSCREEN_FSR",
    "WINE_FULLSCREEN_FSR_MODE",
    "ENABLE_VKBASALT",
    "VKBASALT_CONFIG_FILE",
    // A Turbo preset's own, never in environment.d.
    "DXVK_CONFIG",
    "DXVK_FRAME_RATE",
    "VKD3D_FRAME_RATE",
    "FSR4_UPGRADE",
    "PROTON_FSR4_UPGRADE",
];

/// Write `~/.config/environment.d/bigame-mode.conf` with persistent video env
/// vars, and bring the running `systemd --user` manager to the same set.
///
/// environment.d is read at login; the running manager is what Steam, and
/// the games it starts after a Steam restart, inherit now. If `cfg` produces
/// no variables the file is removed and the variables are unset. vkBasalt's
/// switch is never among them: it reaches games only
/// ([`crate::vkbasalt_layer`]).
///
/// # Errors
/// Returns error if directory creation or file I/O fails, or the running
/// session's environment cannot be updated.
pub fn write_env_file(cfg: &VideoConfig) -> Result<()> {
    let mut env = crate::launcher::build_persistent_env(cfg);
    env.remove(crate::vkbasalt_layer::SWITCH);
    write_env_file_at(&env_file_path(), &env)?;
    sync_session_env(cfg).context(UserError::plain(N_(
        "could not update the running session's environment",
    )))?;
    Ok(())
}

/// `value` as environment.d(5) reads it back: `$` starts a variable there, and
/// a backslash escapes.
fn environment_d_value(value: &str) -> String {
    if !value.contains(['\\', '"', '\'', '$']) {
        return value.to_owned();
    }
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

/// The environment.d file at `path` holding `env`, or no file for none.
fn write_env_file_at(path: &Path, env: &HashMap<String, String>) -> Result<()> {
    if env.is_empty() {
        if path.exists() {
            std::fs::remove_file(path)
                .with_context(|| format!("remove env file: {}", path.display()))?;
        }
        return Ok(());
    }
    let mut keys: Vec<&String> = env.keys().collect();
    keys.sort();
    let mut content = String::from("# Managed by BiGameMode. Do not edit manually.\n");
    for k in keys {
        let _ = writeln!(content, "{k}={}", environment_d_value(&env[k]));
    }
    // The next login reads it whole or not at all.
    crate::whole_file::save(path, &content).context("write env file")
}

/// Bring the running session to `cfg`'s variables with the Turbo preset in
/// force laid over them ([`crate::turbo_preset`]), and return the
/// assignments it holds afterwards (read back).
///
/// The preset's part never goes to `environment.d`: only here. vkBasalt's
/// switch goes to neither: it is given to the games the Steam client starts
/// ([`crate::vkbasalt_layer`]), and kept out of the session.
///
/// # Errors
/// Returns an error when the session's environment cannot be set, or reads
/// back different, or vkBasalt's layer for games cannot be written.
pub fn sync_session_env(cfg: &VideoConfig) -> Result<Vec<String>> {
    sync_session_env_with(cfg, &crate::turbo_preset::layer())
}

/// [`sync_session_env`] with the preset `layer` rather than the one in
/// force: taking a preset away brings the session to Tuning's variables and
/// the user's own values while its record is still there.
///
/// # Errors
/// As [`sync_session_env`], and when the preset's own file cannot be written.
pub fn sync_session_env_with(
    cfg: &VideoConfig,
    layer: &crate::turbo_preset::Layer,
) -> Result<Vec<String>> {
    crate::turbo_preset::prepare(layer.levers)?;
    let env = session_env_with(cfg, layer);
    let (unset, set) = session_change(&env, layer.owns_preset_keys);
    sync_session(&unset, &set)?;
    keep_vkbasalt_out()?;
    // Last: a vkBasalt manifest that cannot be read must not keep the rest
    // of the session (Wine FSR, a preset's frame cap) from its change.
    crate::vkbasalt_layer::sync(
        env.get(crate::vkbasalt_layer::SWITCH)
            .is_some_and(|v| v == "1"),
    )?;
    Ok(set)
}

/// Take vkBasalt's switch out of the running session, where Big Game Mode
/// 3.0.0 and older put it (at `1` while on, `0` while off): at `1` it reached
/// every Vulkan program, and at any value it keeps the layer for games out
/// of Steam's games ([`crate::vkbasalt_layer`]).
///
/// What the login put there from `environment.d` cannot be unset (systemd
/// 261, see [`session_change`]) and is held at `0`: until the next login for
/// a file Big Game Mode 3.0.0 wrote, in every session for one of the
/// person's own. Games then get vkBasalt through their own launch only.
fn keep_vkbasalt_out() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// The login holds the switch: unsetting it again would only bring the
    /// login's `1` back for a moment.
    static FROM_THE_LOGIN: AtomicBool = AtomicBool::new(false);
    let switch = crate::vkbasalt_layer::SWITCH;
    let now = || -> Result<Option<String>> {
        Ok(manager_environment()?.iter().find_map(|a| {
            a.split_once('=')
                .filter(|(k, _)| *k == switch)
                .map(|(_, v)| v.to_owned())
        }))
    };
    let held = now()?;
    let login = FROM_THE_LOGIN.load(Ordering::Relaxed);
    if held.is_none() || (login && held.as_deref() != Some("1")) {
        return Ok(());
    }
    if !login {
        change_manager_environment(&[switch.to_owned()], &[])?;
        if now()?.is_none() {
            return Ok(());
        }
    }
    FROM_THE_LOGIN.store(true, Ordering::Relaxed);
    let off = format!("{switch}=0");
    change_manager_environment(&[], std::slice::from_ref(&off))?;
    let held = now()?;
    if held.as_deref() != Some("0") {
        anyhow::bail!(UserError::with(
            N_("the session environment did not change: missing %s, still set %s"),
            [off, format!("{switch}={}", held.unwrap_or_default())]
        ));
    }
    tracing::warn!(
        "the login puts vkBasalt's switch in the session, where it reaches every program; it is held off"
    );
    Ok(())
}

/// What [`sync_session_env`] brings the running session to: `cfg`'s
/// variables with a Turbo preset's `layer` over them.
fn session_env_with(
    cfg: &VideoConfig,
    layer: &crate::turbo_preset::Layer,
) -> HashMap<String, String> {
    let mut env = crate::launcher::build_persistent_env(cfg);
    crate::turbo_preset::overlay_over(&mut env, layer.levers, &layer.before);
    env
}

/// The running `systemd --user` manager's environment, with vkBasalt's
/// switch as a game the Steam client starts now sees it
/// ([`crate::vkbasalt_layer::in_games`]).
///
/// # Errors
/// Returns an error when the session bus or the manager cannot be reached.
pub fn session_environment() -> Result<HashMap<String, String>> {
    let mut env = manager_environment()?
        .iter()
        .filter_map(|a| a.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    crate::vkbasalt_layer::in_games(&mut env, crate::vkbasalt_layer::is_on());
    Ok(env)
}

/// The user manager's environment, as `NAME=value` lines.
fn manager_environment() -> Result<Vec<String>> {
    crate::bus::SESSION
        .with(|bus| user_manager(bus)?.get_property("Environment"))
        .context("read the session environment")
}

/// Unset and set variables in the user manager's environment, in one call.
fn change_manager_environment(unset: &[String], set: &[String]) -> Result<()> {
    crate::bus::SESSION
        .with(|bus| {
            user_manager(bus)?
                .call_method("UnsetAndSetEnvironment", &(unset, set))
                .map(drop)
        })
        .context("UnsetAndSetEnvironment")
}

/// The user manager, its properties read when asked: a caching proxy
/// fetches every property of the manager (`GetAll`) to read one, and then
/// follows their changes.
fn user_manager(bus: &zbus::blocking::Connection) -> zbus::Result<zbus::blocking::Proxy<'static>> {
    zbus::blocking::proxy::Builder::new(bus)
        .destination("org.freedesktop.systemd1")?
        .path("/org/freedesktop/systemd1")?
        .interface("org.freedesktop.systemd1.Manager")?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
}

/// What of Big Game Mode's variables ([`SESSION_KEYS`]) an environment really
/// puts in force, `get` reading one variable: a switch counts only at `1`
/// (`0` and absent are both off), and a switch's detail only while its
/// switch is on. Two environments that give games the same thing compare
/// equal, however each came to say it.
pub fn in_force<'a>(get: impl Fn(&str) -> Option<&'a str>) -> BTreeMap<&'static str, &'a str> {
    let on = |switch: &str| get(switch) == Some("1");
    SESSION_KEYS
        .iter()
        .filter(|k| !SWITCHES.contains(k) || on(k))
        .filter(|k| {
            DETAILS
                .iter()
                .find(|(detail, _)| detail == *k)
                .is_none_or(|(_, switch)| on(switch))
        })
        .filter_map(|k| get(k).map(|v| (*k, v)))
        .collect()
}

/// The switches that turn a feature on only when set to `1`, and are turned
/// off by `0`.
const SWITCHES: &[&str] = &["WINE_FULLSCREEN_FSR", "ENABLE_VKBASALT"];

/// Variables read only while their switch is on: (detail, switch).
const DETAILS: &[(&str, &str)] = &[
    ("WINE_FULLSCREEN_FSR_MODE", "WINE_FULLSCREEN_FSR"),
    ("VKBASALT_CONFIG_FILE", "ENABLE_VKBASALT"),
];

/// The managed keys to unset and the `KEY=VALUE` assignments to set so the
/// session holds exactly `env`.
///
/// A switch that is no longer wanted is set to `0` rather than unset: what
/// environment.d put there at login comes from systemd's generator, and
/// `UnsetEnvironment` cannot remove it from the running manager (checked on
/// systemd 261: `unset-environment ENABLE_VKBASALT` left it at 1). vkBasalt's
/// layer and Wine enable on `1` only. The file no longer holds the variable,
/// so from the next login it is simply absent.
///
/// A Turbo preset's keys ([`crate::turbo_preset::PRESET_KEYS`]) are managed
/// only while a preset's record is there (`owns_preset_keys`): otherwise
/// they are the user's alone (a `DXVK_CONFIG` of their own, from their
/// `environment.d` or set by hand), and a Tuning save must not unset them.
///
/// vkBasalt's switch is neither set nor unset here: it goes to games only
/// ([`crate::vkbasalt_layer`]), and [`keep_vkbasalt_out`] takes it out.
fn session_change(
    env: &HashMap<String, String>,
    owns_preset_keys: bool,
) -> (Vec<String>, Vec<String>) {
    let vkbasalt = crate::vkbasalt_layer::SWITCH;
    let managed = |k: &&&str| owns_preset_keys || !crate::turbo_preset::PRESET_KEYS.contains(*k);
    let absent = SESSION_KEYS
        .iter()
        .filter(managed)
        .filter(|k| **k != vkbasalt)
        .filter(|k| !env.contains_key(**k));
    let unset = absent
        .clone()
        .filter(|k| !SWITCHES.contains(k))
        .map(|k| (*k).to_owned())
        .collect();
    let mut set: Vec<String> = env
        .iter()
        .filter(|(k, _)| *k != vkbasalt)
        .map(|(k, v)| format!("{k}={v}"))
        .chain(
            absent
                .filter(|k| SWITCHES.contains(k))
                .map(|k| format!("{k}=0")),
        )
        .collect();
    set.sort();
    (unset, set)
}

/// One `UnsetAndSetEnvironment` call on the user manager — no `systemctl`
/// process — then a read-back of its environment to confirm it holds.
fn sync_session(unset: &[String], set: &[String]) -> Result<()> {
    change_manager_environment(unset, set)?;
    let now = manager_environment()?;
    let held = read_back(unset, set, &now);
    if !held.kept_details.is_empty() {
        tracing::warn!(
            variables = %held.kept_details.join(", "),
            "systemd keeps what the login set; these stay until the next login"
        );
    }
    if !held.missing.is_empty() || !held.left.is_empty() {
        anyhow::bail!(UserError::with(
            N_("the session environment did not change: missing %s, still set %s"),
            [held.missing.join(", "), held.left.join(", ")]
        ));
    }
    Ok(())
}

/// What a read-back of the session (`now`) says of a change that asked to
/// unset `unset` and set `set`.
#[derive(Debug, Default, PartialEq, Eq)]
struct ReadBack {
    /// Assignments the session does not hold.
    missing: Vec<String>,
    /// Variables still set that change what a game gets.
    left: Vec<String>,
    /// A switch's detail (Wine FSR's mode, vkBasalt's file) still set. The
    /// login put it there from environment.d, and systemd keeps a value its
    /// generator gave (checked on systemd 261); it only tunes a feature the
    /// switch turns on or off, so it waits for the next login rather than
    /// failing every change until then.
    kept_details: Vec<String>,
}

fn read_back(unset: &[String], set: &[String], now: &[String]) -> ReadBack {
    let is_set = |k: &str| {
        now.iter()
            .any(|a| a.split_once('=').is_some_and(|(n, _)| n == k))
    };
    let (kept_details, left) = unset
        .iter()
        .filter(|k| is_set(k))
        .cloned()
        .partition(|k| DETAILS.iter().any(|(detail, _)| detail == k));
    ReadBack {
        missing: set.iter().filter(|a| !now.contains(a)).cloned().collect(),
        left,
        kept_details,
    }
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "moves what the tests move")]
mod tests {
    use super::*;

    #[test]
    fn a_detail_the_login_left_waits_for_the_next_login() {
        let strings = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        // Wine FSR turned on without a mode; the login gave one, and
        // systemd keeps it.
        let held = read_back(
            &strings(&["WINE_FULLSCREEN_FSR_MODE", "DXVK_CONFIG"]),
            &strings(&["WINE_FULLSCREEN_FSR=1"]),
            &strings(&["WINE_FULLSCREEN_FSR=1", "WINE_FULLSCREEN_FSR_MODE=balanced"]),
        );
        assert_eq!(
            held,
            ReadBack {
                kept_details: strings(&["WINE_FULLSCREEN_FSR_MODE"]),
                ..ReadBack::default()
            }
        );
        // A frame cap that stays, or an assignment that did not take, is not
        // waved through.
        let held = read_back(
            &strings(&["DXVK_CONFIG"]),
            &strings(&["ENABLE_VKBASALT=0"]),
            &strings(&["DXVK_CONFIG=dxgi.maxFrameRate = 60", "ENABLE_VKBASALT=1"]),
        );
        assert_eq!(held.left, strings(&["DXVK_CONFIG"]));
        assert_eq!(held.missing, strings(&["ENABLE_VKBASALT=0"]));
    }
    use crate::models::{FrameGenBackend, GamescopeFilter};

    #[test]
    fn turning_a_feature_off_takes_it_out_of_the_session() {
        let mut env = HashMap::new();
        env.insert("ENABLE_VKBASALT".to_owned(), "1".to_owned());
        let (unset, set) = session_change(&env, true);
        // Wine FSR off: its switch is set to 0, which overrides a value the
        // login put there; its mode and vkBasalt's file are just unset.
        // vkBasalt's own switch never goes to the session: every Vulkan
        // program would load it, a local AI's compute included.
        assert_eq!(set, ["WINE_FULLSCREEN_FSR=0"]);
        assert!(unset.contains(&"WINE_FULLSCREEN_FSR_MODE".to_owned()));
        assert!(unset.contains(&"VKBASALT_CONFIG_FILE".to_owned()));
        assert!(!unset.contains(&"ENABLE_VKBASALT".to_owned()));
        // Everything off: Wine FSR's switch at 0, the other keys removed,
        // vkBasalt's left to `keep_vkbasalt_out`.
        let (unset, set) = session_change(&HashMap::new(), true);
        assert_eq!(set, ["WINE_FULLSCREEN_FSR=0"]);
        assert_eq!(unset.len(), SESSION_KEYS.len() - SWITCHES.len());
        assert!(!unset.contains(&"ENABLE_VKBASALT".to_owned()));
    }

    #[test]
    fn vkbasalts_file_still_reaches_the_session_without_its_switch() {
        // Pretty's CAS file: vkBasalt reads it in the games the layer for
        // games reaches, which only the session's environment gets to.
        let env = HashMap::from([
            ("ENABLE_VKBASALT".to_owned(), "1".to_owned()),
            ("VKBASALT_CONFIG_FILE".to_owned(), "/c/cas.conf".to_owned()),
        ]);
        let (unset, set) = session_change(&env, true);
        assert!(set.contains(&"VKBASALT_CONFIG_FILE=/c/cas.conf".to_owned()));
        assert!(!set.iter().any(|a| a.starts_with("ENABLE_VKBASALT=")));
        assert!(!unset.contains(&"VKBASALT_CONFIG_FILE".to_owned()));
    }

    #[test]
    fn without_a_preset_the_users_own_preset_keys_are_left_alone() {
        // A Tuning save with no preset in force: a DXVK_CONFIG the user set
        // is theirs, and unsetting it failed the read-back when it came from
        // their environment.d.
        let (unset, set) = session_change(&HashMap::new(), false);
        for key in crate::turbo_preset::PRESET_KEYS {
            assert!(!unset.iter().any(|k| k == key), "{key} unset");
            assert!(
                !set.iter().any(|a| a.starts_with(&format!("{key}="))),
                "{key} set"
            );
        }
        // Tuning's own keys are still managed.
        assert!(unset.contains(&"VKBASALT_CONFIG_FILE".to_owned()));
        // Every preset key is one of the session's, so a preset can be
        // taken away again.
        for key in crate::turbo_preset::PRESET_KEYS {
            assert!(SESSION_KEYS.contains(key), "{key}");
        }
        // While a preset's record is there, its keys are Big Game Mode's.
        let (unset, _) = session_change(&HashMap::new(), true);
        assert!(unset.contains(&"DXVK_CONFIG".to_owned()));
    }

    #[test]
    fn taking_a_preset_away_puts_the_users_values_back() {
        use crate::turbo_preset::{Layer, Levers};
        let before = BTreeMap::from([
            (
                "DXVK_CONFIG".to_owned(),
                "dxgi.customVendorId = 10de".to_owned(),
            ),
            ("PROTON_FSR4_UPGRADE".to_owned(), "1".to_owned()),
        ]);
        let layer = Layer {
            levers: Levers::default(),
            before,
            owns_preset_keys: true,
        };
        let env = session_env_with(&VideoConfig::default(), &layer);
        let (unset, set) = session_change(&env, layer.owns_preset_keys);
        assert!(set.contains(&"DXVK_CONFIG=dxgi.customVendorId = 10de".to_owned()));
        assert!(set.contains(&"PROTON_FSR4_UPGRADE=1".to_owned()));
        // What the preset alone set goes.
        assert!(unset.contains(&"VKD3D_FRAME_RATE".to_owned()));
        assert!(unset.contains(&"FSR4_UPGRADE".to_owned()));
        assert!(!unset.contains(&"DXVK_CONFIG".to_owned()));
    }

    #[test]
    fn video_config_defaults_stable() {
        let cfg = VideoConfig::default();
        assert!(!cfg.upscaling.gamescope_enabled);
        assert!(!cfg.frame_gen.enabled);
        assert_eq!(cfg.upscaling.gamescope_filter, GamescopeFilter::Fsr);
        assert_eq!(cfg.frame_gen.backend, FrameGenBackend::None);
    }

    /// A private config path per test.
    ///
    /// These tests deliberately do **not** touch `XDG_CONFIG_HOME`.
    /// Environment variables are process-global and `cargo test` runs tests in
    /// parallel threads, so mutating one races every other test in the binary
    /// and can leak files into the real user profile.
    fn temp_config(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bigame_video_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("video.toml")
    }

    #[test]
    fn video_config_save_load_round_trip() {
        let path = temp_config("roundtrip");

        let mut cfg = VideoConfig::default();
        cfg.upscaling.gamescope_enabled = true;
        cfg.upscaling.gamescope_sharpness = 7;
        cfg.frame_gen.enabled = true;

        let saved = change_at(&path, &VideoConfig::default(), &cfg).unwrap();
        assert_eq!(saved, cfg);
        assert_eq!(load_from(&path), cfg);

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_change_keeps_what_it_does_not_touch() {
        let path = temp_config("change");
        // Since the page read it: the sharpness set by hand, and a key of
        // another version.
        std::fs::write(
            &path,
            "later = 1\n[upscaling]\ngamescope_sharpness = 9\nvkbasalt_config_path = \"/a\"\nother = true\n",
        )
        .unwrap();
        let mut was = VideoConfig::default();
        was.upscaling.vkbasalt_config_path = Some("/a".to_owned());
        let mut now = VideoConfig::default();
        now.upscaling.wine_fsr_enabled = true;
        let saved = change_at(&path, &was, &now).unwrap();
        assert!(saved.upscaling.wine_fsr_enabled);
        assert_eq!(saved.upscaling.gamescope_sharpness, 9);
        assert_eq!(saved.upscaling.vkbasalt_config_path, None);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("later = 1") && text.contains("other = true"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn an_unknown_value_leaves_the_others_as_they_are() {
        let path = temp_config("newer");
        std::fs::write(
            &path,
            "[upscaling]\ngamescope_enabled = true\nwine_fsr_mode = \"ultra_plus\"\n\n[frame_gen]\nenabled = true\n",
        )
        .unwrap();
        let was = load_from(&path);
        assert!(was.upscaling.gamescope_enabled && was.frame_gen.enabled);
        let mut now = was.clone();
        now.upscaling.vkbasalt_enabled = !was.upscaling.vkbasalt_enabled;
        assert_eq!(change_at(&path, &was, &now).unwrap(), now);
        assert_eq!(load_from(&path), now);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("wine_fsr_mode = \"ultra_plus\""), "{text}");
        assert!(!path.with_file_name("video.toml.unusable").exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_damaged_file_is_kept_beside_the_new_one() {
        let path = temp_config("damaged");
        std::fs::write(&path, b"[upscaling\nwine").unwrap();
        let mut now = VideoConfig::default();
        now.upscaling.wine_fsr_enabled = true;
        change_at(&path, &VideoConfig::default(), &now).unwrap();
        assert_eq!(load_from(&path), now);
        assert_eq!(
            std::fs::read(path.with_file_name("video.toml.unusable")).unwrap(),
            b"[upscaling\nwine"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The expected lines were read back by systemd's
    /// `30-systemd-environment-d-generator`.
    #[test]
    fn a_path_reaches_the_session_as_it_is() {
        for (value, line) in [
            ("/h/a b.conf", "/h/a b.conf"),
            (
                "dxgi.maxFrameRate = 60; d3d9.x = 1",
                "dxgi.maxFrameRate = 60; d3d9.x = 1",
            ),
            (
                r#"/h/my $HOME\x/a "b" c'.conf"#,
                r#""/h/my $$HOME\\x/a \"b\" c'.conf""#,
            ),
        ] {
            assert_eq!(environment_d_value(value), line);
        }
    }

    #[test]
    fn the_files_are_replaced_whole() {
        let path = temp_config("atomic");
        let dir = path.parent().unwrap().to_path_buf();
        let defaults = VideoConfig::default();
        let mut cfg = defaults.clone();
        cfg.upscaling.gamescope_sharpness = 9;
        change_at(&path, &defaults, &cfg).unwrap();
        assert_eq!(load_from(&path).upscaling.gamescope_sharpness, 9);
        let env_file = dir.join("environment.d").join("bigame-mode.conf");
        let env = HashMap::from([
            ("WINE_FULLSCREEN_FSR".to_owned(), "1".to_owned()),
            ("ENABLE_VKBASALT".to_owned(), "1".to_owned()),
        ]);
        write_env_file_at(&env_file, &env).unwrap();
        assert_eq!(
            std::fs::read_to_string(&env_file).unwrap(),
            "# Managed by BiGameMode. Do not edit manually.\nENABLE_VKBASALT=1\nWINE_FULLSCREEN_FSR=1\n"
        );
        // Each in one rename: no temporary file is left beside them.
        for folder in [&dir, &dir.join("environment.d")] {
            let left: Vec<String> = std::fs::read_dir(folder)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect();
            assert!(left.is_empty(), "{left:?}");
        }
        // A dotfile manager's symlink stays one: its target is replaced.
        let kept = dir.join("dotfiles-video.toml");
        std::fs::rename(&path, &kept).unwrap();
        std::os::unix::fs::symlink(&kept, &path).unwrap();
        change_at(&path, &defaults, &cfg).unwrap();
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(load_from(&kept).upscaling.gamescope_sharpness, 9);
        // Nothing to put in the session: no file at all.
        write_env_file_at(&env_file, &HashMap::new()).unwrap();
        assert!(!env_file.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_or_corrupt_config_falls_back_to_defaults() {
        let path = temp_config("corrupt");
        assert!(!load_from(&path).upscaling.gamescope_enabled);

        std::fs::write(&path, b"this is not toml {{{").unwrap();
        assert!(!load_from(&path).upscaling.gamescope_enabled);
        let kept = path.with_file_name("video.toml.unusable");
        assert_eq!(std::fs::read(kept).unwrap(), b"this is not toml {{{");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
