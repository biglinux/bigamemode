//! `MangoHud` per game: off, on, or forced.
//!
//! `MangoHud` reaches a game in one of two ways, and they cover different games:
//!
//! * **On** — its implicit Vulkan layer, switched on by `MANGOHUD=1`. That is
//!   every Vulkan game, and every Proton game (DXVK and `VKD3D-Proton` are
//!   Vulkan).
//! * **Forced** — the `mangohud` wrapper, which also preloads it into `OpenGL`
//!   games, where the Vulkan layer never loads.
//!
//! A game Big Game Mode starts gets it through its launch plan (inside Gamescope,
//! as Gamescope's own `--mangoapp`). A game its own launcher starts runs in
//! that launcher's process tree, which Big Game Mode cannot reach, so the setting
//! goes where that launcher reads it:
//!
//! * **Steam** — the game's launch options, edited with Steam closed, backed
//!   up and read back (`steam::set_launch_options`). Options the user wrote
//!   stay; only the word this module added, in that account (recorded in
//!   Big Game Mode's state directory), is ever removed.
//! * **Heroic** — the game's `GamesConfig/<app>.json`, with the rest of the
//!   game's launch settings (`crate::heroic_launch`): Forced is Heroic's own
//!   `MangoHud` switch (`showMangohud`, its `mangohud --dlsym` wrapper), On
//!   is `MANGOHUD=1` in the game's environment variables, seeded from
//!   Heroic's defaults so the game keeps the others. What was written is
//!   recorded, and Off takes out exactly that. Heroic keeps a game's
//!   settings in memory and writes them back when one changes, so the file
//!   is written with Heroic closed.
//! * **Lutris** — the game's YAML: Lutris's own *FPS counter (`MangoHud`)*
//!   option, `system: mangohud: true`, for On and Forced alike. The line the
//!   game had before is recorded, and Off puts it back.
//!
//! A launcher running as a Flatpak cannot see the system's `mangohud`: it
//! needs Flathub's `org.freedesktop.Platform.VulkanLayer.MangoHud` for its
//! runtime's branch, and Heroic refuses to start a game with its switch on
//! and no `mangohud` on its PATH. That is detected and said, with the
//! command; for the Flatpak Steam, where `mangohud %command%` would not
//! start the game, nothing is written until it is installed.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::error::UserError;
use crate::game_settings::GameSettings;
use crate::launcher_change::{Begun, For, LauncherChange, OwnFile, Turn};
use crate::text::N_;

/// A game's `MangoHud` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Not added by Big Game Mode (`MangoHud` may still come from elsewhere).
    #[default]
    Off,
    /// The Vulkan layer (`MANGOHUD=1`): Vulkan and Proton games.
    On,
    /// The `mangohud` wrapper: `OpenGL` games too.
    Forced,
}

/// What [`Mode::On`] adds in front of Steam's launch options.
const LAYER: &str = "MANGOHUD=1";
/// What [`Mode::Forced`] puts in front of `%command%`.
const WRAPPER: &str = "mangohud";

/// Steam launch options with `mode` applied to `current`, and the word added
/// for it, to record.
///
/// `added` is the word an earlier call added (`MANGOHUD=1`, or `mangohud`
/// right before `%command%`): it is taken out, and nothing else. A word the
/// user typed themselves is never removed, nor added a second time.
/// Everything else — other variables, other wrappers, the game's own
/// arguments — is kept in place. Launch options without `%command%` are the
/// game's arguments, and Steam appends them to the command; they are kept
/// after it.
#[must_use]
pub fn launch_options(
    current: &str,
    added: Option<&str>,
    mode: Mode,
) -> (String, Option<&'static str>) {
    use crate::steam::{COMMAND, is_command};
    let mut words = crate::steam::option_words(current);
    let command = |w: &[&str]| w.iter().position(|w| is_command(w));
    match added {
        Some(LAYER) => {
            if let Some(i) = words.iter().position(|w| *w == LAYER) {
                words.remove(i);
            }
        }
        Some(WRAPPER) => {
            if let Some(i) = command(&words).filter(|i| *i > 0 && words[i - 1] == WRAPPER) {
                words.remove(i - 1);
            }
        }
        _ => {}
    }
    let add = match mode {
        Mode::On if !words.contains(&LAYER) => Some(LAYER),
        // A wrapper anywhere before the command already runs MangoHud
        // (`mangohud gamemoderun %command%`): a second would draw it twice.
        Mode::Forced
            if !command(&words).is_some_and(|i| words[..i].iter().any(|w| runs_mangohud(w))) =>
        {
            Some(WRAPPER)
        }
        _ => None,
    };
    if let Some(word) = add {
        if command(&words).is_none() {
            // Plain arguments: they follow the command.
            words.insert(0, COMMAND);
        }
        let at = if word == LAYER {
            0
        } else {
            command(&words).unwrap_or(0)
        };
        words.insert(at, word);
    }
    let rest = words.join(" ");
    (if rest == COMMAND { String::new() } else { rest }, add)
}

/// Bring to Off every game whose saved choice is Off while Steam's launch
/// options still carry the word Big Game Mode recorded adding there: a
/// profile deleted while Steam was open, which kept the overlay (or its
/// wrapper) in the game for good. With Steam open nothing is written and
/// the game says so ([`Applied::SteamRunning`]), to be tried again.
#[must_use]
pub fn sync_turned_off() -> Vec<(String, Result<Applied>)> {
    let Ok(records) = read_record::<SteamRecords>(&added_path()) else {
        return Vec::new();
    };
    records
        .into_iter()
        .filter(|(_, record)| holds_a_word(record))
        .map(|(process, _)| process)
        .filter(|p| crate::game_settings::load(p).map_or(true, |s| s.mangohud == Mode::Off))
        .map(|p| {
            let applied = take_out(&p, Mode::Off);
            (p, applied)
        })
        .collect()
}

/// Whether `record` has something to take out: a game whose options already
/// showed `MangoHud` got nothing added.
fn holds_a_word(record: &SteamRecord) -> bool {
    match record {
        SteamRecord::Accounts(by) => by.values().any(|apps| !apps.is_empty()),
        SteamRecord::Game(word) => !word.is_empty(),
    }
}

/// The Steam apps whose launch options hold a word recorded as added for
/// `process`.
///
/// # Errors
/// Returns an error when the record cannot be read.
pub(crate) fn recorded_apps(process: &str) -> Result<std::collections::BTreeSet<String>> {
    let records: SteamRecords = read_record(&added_path())?;
    Ok(match records.get(process) {
        Some(SteamRecord::Accounts(by)) => crate::steam_gamescope::app_ids(by).collect(),
        Some(SteamRecord::Game(_)) | None => std::collections::BTreeSet::new(),
    })
}

/// The word in a Steam game's launch options that shows `MangoHud`. Without
/// `%command%` they are the game's arguments, and show nothing.
#[must_use]
pub fn word_in(options: &str) -> Option<&str> {
    let words = crate::steam::option_words(options);
    let command = words.iter().position(|w| crate::steam::is_command(w))?;
    words[..command]
        .iter()
        .copied()
        .find(|w| *w == LAYER || runs_mangohud(w))
}

fn runs_mangohud(word: &str) -> bool {
    word == WRAPPER || word.ends_with("/mangohud")
}

/// Where the words added to Steam's launch options are recorded.
fn added_path() -> std::path::PathBuf {
    crate::paths::state_home().join("bigame-mode/mangohud/steam-added.toml")
}

/// What is recorded of the words added for one game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum SteamRecord {
    /// The word in each account, by app (since 2.3.2).
    Accounts(crate::steam::Inserted),
    /// One word for every account, as versions before 2.3.2 recorded it.
    Game(String),
}

type SteamRecords = std::collections::BTreeMap<String, SteamRecord>;

/// The word added for `process` in `account`'s options for `app`. With no
/// record (an older version wrote the options), the word for the mode it
/// saved (`saved`): it added that word whether or not the user had typed it.
fn added_in(record: Option<&SteamRecord>, saved: Mode, account: &str, app: &str) -> Option<String> {
    match record {
        Some(SteamRecord::Accounts(by)) => by
            .get(account)
            .and_then(|apps| apps.get(app))
            .filter(|w| !w.is_empty())
            .cloned(),
        Some(SteamRecord::Game(word)) => Some(word.clone()).filter(|w| !w.is_empty()),
        None => legacy_added(saved),
    }
}

/// A record file of Big Game Mode's state; empty when there is none.
///
/// # Errors
/// Returns an error when it is there but cannot be read or parsed: a
/// broken record is said, not taken for "nothing added".
pub(crate) fn read_record<T: serde::de::DeserializeOwned + Default>(
    path: &std::path::Path,
) -> Result<T> {
    use anyhow::Context;
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("parse {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Write a record file of Big Game Mode's state.
///
/// # Errors
/// Returns an error when it cannot be written.
pub(crate) fn write_record<T: Serialize>(path: &std::path::Path, record: &T) -> Result<()> {
    use anyhow::Context;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    crate::whole_file::replace_synced(path, toml::to_string(record)?.as_bytes())
}

/// Every account's new options for `mode` in the game's apps, worked out
/// before any is written, with what to record and the last account's
/// options. Each account takes out only the word recorded as added there.
fn steam_plan(
    accounts: &[std::path::PathBuf],
    apps: &[String],
    read: &dyn Fn(&std::path::Path, &str) -> Option<String>,
    record: Option<&SteamRecord>,
    saved: Mode,
    mode: Mode,
) -> (Vec<crate::steam::Change>, crate::steam::Inserted, String) {
    let mut changes = Vec::new();
    let mut added = crate::steam::Inserted::new();
    let mut last = String::new();
    for config in accounts {
        let account = config.to_string_lossy().into_owned();
        for app in apps {
            let current = read(config, app).unwrap_or_default();
            let before = added_in(record, saved, &account, app);
            let (wanted, add) = launch_options(&current, before.as_deref(), mode);
            if let Some(word) = add {
                added
                    .entry(account.clone())
                    .or_default()
                    .insert(app.clone(), word.to_owned());
            }
            if wanted != current {
                changes.push(crate::steam::Change {
                    config: config.clone(),
                    app: app.clone(),
                    before: current,
                    after: wanted.clone(),
                });
            }
            last = wanted;
        }
    }
    (changes, added, last)
}

/// The word an older version added for a game saved at `mode`.
fn legacy_added(mode: Mode) -> Option<String> {
    match mode {
        Mode::Off => None,
        Mode::On => Some(LAYER.to_owned()),
        Mode::Forced => Some(WRAPPER.to_owned()),
    }
}

/// Where a `MangoHud` setting took effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Applied {
    /// In the game's settings in its launcher (Heroic, Lutris).
    Launcher {
        /// The launcher's name.
        name: &'static str,
        /// The launcher is a Flatpak without `MangoHud`'s Flatpak extension
        /// for its runtime: the command that installs it. Without it the
        /// overlay cannot load (and Heroic refuses to start the game with
        /// its switch on).
        missing_extension: Option<String>,
    },
    /// Nothing changed: this launcher is running and keeps the game's
    /// settings in memory, so it would overwrite the change.
    LauncherRunning(&'static str),
    /// In the launch plan of games Big Game Mode starts; the game is not a
    /// Steam game.
    LaunchPlan,
    /// In Steam's launch options, which now read as given (read back).
    SteamLaunchOptions(String),
    /// Nothing changed: Steam is running and holds its configuration in
    /// memory, so the launch options could not be written.
    SteamRunning,
}

impl Applied {
    /// Whether it is in a Flatpak launcher that lacks the extension.
    fn lacks_extension(&self) -> bool {
        matches!(
            self,
            Self::Launcher {
                missing_extension: Some(_),
                ..
            }
        )
    }
}

/// Save `mode` for the game whose process is `process`, and write it where
/// the game will see it: in every launcher that has the game. What is
/// returned is of the last one written, or of one that lacks the extension.
///
/// # Errors
/// Returns an error if the setting cannot be saved, Steam's configuration
/// cannot be written or verified, or the Flatpak Steam has no `MangoHud`.
pub fn apply(process: &str, mode: Mode) -> Result<Applied> {
    let saved = crate::game_settings::load(process)?.mangohud;
    apply_over(process, saved, mode, false)
}

/// Take `MangoHud` out of the game whose process is `process`, whose saved
/// choice was `saved` and is Off already.
///
/// # Errors
/// As [`apply`].
pub(crate) fn take_out(process: &str, saved: Mode) -> Result<Applied> {
    apply_over(process, saved, Mode::Off, true)
}

/// With `is_deleted`, the choice is saved as Off already and what a launcher
/// that is open keeps is taken out later ([`sync_turned_off`],
/// [`crate::optimization::refresh_heroic`]).
fn apply_over(process: &str, saved: Mode, mode: Mode, is_deleted: bool) -> Result<Applied> {
    use crate::games::LauncherRef;
    let mut launchers: Vec<LauncherRef> = crate::games::detect_all()
        .into_iter()
        .filter(|g| g.profile_key() == process)
        .filter_map(|g| g.launcher)
        .collect();
    let mut apps = if mode == Mode::Off {
        crate::steam_gamescope::written_apps(process)?
    } else {
        crate::steam_gamescope::steam_apps(process)
    };
    if mode == Mode::Off && !launchers.is_empty() {
        // An older version wrote a game of another launcher there alone: a
        // word in Steam that is not recorded is the user's.
        let recorded = recorded_apps(process)?;
        apps.retain(|app| recorded.contains(app));
    }
    // A Steam game whose launch options cannot be written now keeps its old
    // setting too: a saved choice that is not in effect would be a lie.
    if !apps.is_empty() && crate::steam::is_running() {
        return Ok(Applied::SteamRunning);
    }
    let users = crate::steam::users(&crate::paths::home_dir());
    if !apps.is_empty()
        && mode != Mode::Off
        && crate::steam::any_flatpak(&users)
        && let Some(command) = crate::steam::flatpak_mangohud_missing()
    {
        anyhow::bail!(UserError::with(
            N_(
                "Steam's Flatpak finds MangoHud only in Flathub's MangoHud extension, which is not installed. Nothing was written. Install it and restart Steam: %s"
            ),
            [command]
        ));
    }
    if mode != Mode::Off {
        // Before any is written: one that is refused leaves the others too.
        for launcher in &launchers {
            if let LauncherRef::Lutris { config_file } = launcher {
                ensure_lutris_editable(&std::fs::read_to_string(config_file)?)?;
            }
        }
    }
    // Only Heroic refuses while it is open. First, nothing is written yet
    // then; last, a deleted profile's other launchers are done.
    launchers.sort_by_key(|l| matches!(l, LauncherRef::Heroic { .. }) == is_deleted);
    // What an earlier change left unfinished is taken back before the files
    // are read: it is not what a refusal puts them back to.
    if !is_deleted {
        let has_heroic = launchers
            .iter()
            .any(|l| matches!(l, LauncherRef::Heroic { .. }));
        if has_heroic && let Begun::Open(open) = Turn::begin(For::Heroic)? {
            return Ok(Applied::LauncherRunning(open.name()));
        }
        if !apps.is_empty() && matches!(Turn::begin(For::Steam)?, Begun::Open(_)) {
            return Ok(Applied::SteamRunning);
        }
    }
    let mut rewritten = Vec::new();
    let applied = apply_in_turn(
        process,
        &launchers,
        &apps,
        users,
        saved,
        mode,
        &mut rewritten,
    );
    let is_refused = matches!(
        applied,
        Err(_) | Ok(Applied::SteamRunning | Applied::LauncherRunning(_))
    );
    // A deleted profile's stay out wherever they could be taken out.
    if is_refused && !is_deleted {
        for launcher in rewritten.iter().rev() {
            if let Err(e) = launcher.put_back() {
                tracing::warn!(process, error = %format!("{e:#}"), "a launcher keeps a MangoHud choice that was not saved");
            }
        }
    }
    applied
}

/// The files that writing a choice into one launcher changed.
struct Rewritten {
    /// The launchers that would write over a file put back while they are open.
    readers: Vec<crate::launchers::Launcher>,
    /// Each file, its text before and its text after; the record of what was
    /// written into the others comes last.
    files: Vec<(std::path::PathBuf, Option<String>, Option<String>)>,
}

impl Rewritten {
    /// Run `change`, which writes into `launcher`, and note in `rewritten`
    /// what it changed, whether or not it succeeds.
    fn noting<T>(
        process: &str,
        launcher: &crate::games::LauncherRef,
        rewritten: &mut Vec<Self>,
        change: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        use crate::launcher_change::read;
        let (readers, files) = match launcher {
            crate::games::LauncherRef::Heroic { .. } => {
                use crate::heroic_launch::{Target, targets};
                let targets = targets(process);
                let mut files: Vec<_> = targets.iter().map(Target::file).collect();
                files.push(crate::game_settings::path(process)?);
                (targets.iter().map(|t| t.launcher).collect(), files)
            }
            crate::games::LauncherRef::Lutris { config_file } => {
                (Vec::new(), vec![config_file.clone(), lutris_record_path()])
            }
        };
        let before = files
            .into_iter()
            .map(|file| Ok((read(&file)?, file)))
            .collect::<Result<Vec<_>>>()?;
        let made = change();
        let mut files = Vec::new();
        for (before, file) in before {
            let after = read(&file)?;
            if after != before {
                files.push((file, before, after));
            }
        }
        rewritten.push(Self { readers, files });
        made
    }

    /// Give each file its text back. From the first one that was changed again
    /// since, they stay: its record still says what in it is Big Game Mode's.
    fn put_back(&self) -> Result<()> {
        if self.files.is_empty() {
            return Ok(());
        }
        for launcher in &self.readers {
            anyhow::ensure!(
                !crate::launchers::is_open(*launcher),
                "{} was opened meanwhile",
                launcher.name()
            );
        }
        let _alone = crate::launcher_change::alone();
        for (file, before, after) in &self.files {
            if crate::launcher_change::read(file)? != *after {
                anyhow::bail!("{} was changed meanwhile", file.display());
            }
            match before {
                Some(text) => crate::whole_file::replace_synced(file, text.as_bytes())?,
                None => std::fs::remove_file(file)?,
            }
        }
        Ok(())
    }
}

/// Write `mode` into `launchers`, then into the launch options of the Steam
/// games `apps`, and save it. What the launchers' files were goes into
/// `rewritten`, so that a later refusal can be undone in them.
fn apply_in_turn(
    process: &str,
    launchers: &[crate::games::LauncherRef],
    apps: &[String],
    users: Vec<crate::steam::SteamUser>,
    saved: Mode,
    mode: Mode,
    rewritten: &mut Vec<Rewritten>,
) -> Result<Applied> {
    let mut in_launchers: Option<Applied> = None;
    for launcher in launchers {
        let applied = Rewritten::noting(process, launcher, rewritten, || {
            apply_to_launcher(process, launcher, mode)
        })?;
        if matches!(applied, Applied::LauncherRunning(_)) {
            return Ok(applied);
        }
        if !in_launchers.as_ref().is_some_and(Applied::lacks_extension) {
            in_launchers = Some(applied);
        }
    }
    if apps.is_empty() {
        crate::game_settings::change(process, |s| s.mangohud = mode)?;
        return Ok(in_launchers.unwrap_or(Applied::LaunchPlan));
    }
    let Begun::Ready(turn) = Turn::begin(For::Steam)? else {
        return Ok(Applied::SteamRunning);
    };
    let records: SteamRecords = read_record(&added_path())?;
    let accounts: Vec<std::path::PathBuf> = users.into_iter().map(|u| u.config).collect();
    let (steam, added, last) = steam_plan(
        &accounts,
        apps,
        &|config, app| crate::steam::launch_options(config, app),
        records.get(process),
        if launchers.is_empty() {
            saved
        } else {
            Mode::Off
        },
        mode,
    );
    turn.make(LauncherChange {
        own: vec![
            OwnFile::changed(added_path(), |records: &mut SteamRecords| {
                // While the choice is on, no record would mean an older
                // version wrote the options (`added_in`).
                if mode == Mode::Off {
                    records.remove(process);
                } else {
                    records.insert(process.to_owned(), SteamRecord::Accounts(added));
                }
            })?,
            OwnFile::changed(
                crate::game_settings::path(process)?,
                |settings: &mut GameSettings| settings.mangohud = mode,
            )?,
        ],
        steam,
        ..LauncherChange::default()
    })?;
    Ok(in_launchers
        .filter(Applied::lacks_extension)
        .unwrap_or(Applied::SteamLaunchOptions(last)))
}

/// Write `mode` into the game's settings in its launcher. Heroic's are saved
/// with the choice, which the caller saves for the others.
fn apply_to_launcher(
    process: &str,
    launcher: &crate::games::LauncherRef,
    mode: Mode,
) -> Result<Applied> {
    use crate::games::LauncherRef;
    match launcher {
        LauncherRef::Heroic { .. } => {
            match crate::optimization::set_heroic_mangohud(process, mode)? {
                crate::heroic_launch::Applied::HeroicRunning { .. } => {
                    return Ok(Applied::LauncherRunning("Heroic"));
                }
                crate::heroic_launch::Applied::NotHeroic
                | crate::heroic_launch::Applied::Written
                | crate::heroic_launch::Applied::Unchanged => {}
            }
        }
        LauncherRef::Lutris { config_file } => {
            lutris_apply(
                config_file,
                &lutris_record_path(),
                mode,
                &write_keeping_backup,
            )?;
        }
    }
    Ok(Applied::Launcher {
        name: launcher.launcher_name(),
        missing_extension: (mode != Mode::Off)
            .then(|| launcher.flatpak_id().and_then(missing_flatpak_extension))
            .flatten(),
    })
}

/// Replace `file` with `text`, atomically. The launcher's own version is kept
/// once, the first time Big Game Mode changes the file, under
/// `$XDG_STATE_HOME/bigame-mode/launcher-backups/` — never beside it, where
/// the launcher might read a stray file.
pub(crate) fn write_keeping_backup(file: &std::path::Path, text: &str) -> Result<()> {
    write_keeping_backup_in(
        file,
        text,
        &crate::paths::state_home().join("bigame-mode/launcher-backups"),
    )
}

/// [`write_keeping_backup`], keeping the launcher's version in `dir`.
pub(crate) fn write_keeping_backup_in(
    file: &std::path::Path,
    text: &str,
    dir: &std::path::Path,
) -> Result<()> {
    if file.exists() {
        std::fs::create_dir_all(dir)?;
        let name = file
            .to_string_lossy()
            .trim_start_matches('/')
            .replace('/', "__");
        crate::whole_file::back_up(file, &dir.join(name))?;
    } else if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::whole_file::replace_synced(file, text.as_bytes())
}

/// Where the `mangohud` line each Lutris game had before Big Game Mode first
/// switched the option on is recorded, by the game's file (an empty line
/// for none).
fn lutris_record_path() -> std::path::PathBuf {
    crate::paths::state_home().join("bigame-mode/mangohud/lutris-before.toml")
}

/// The line Big Game Mode writes for On and Forced.
const LUTRIS_ON: &str = "  mangohud: true";

/// Write `mode` into the Lutris game file `file`. The first time the option goes on, the line the game
/// had is recorded in `record`; Off puts that line back, and takes out
/// only Big Game Mode's own `mangohud: true` — a value the user changed
/// since in Lutris, or set before with nothing from Big Game Mode, stays.
fn lutris_apply(
    file: &std::path::Path,
    record: &std::path::Path,
    mode: Mode,
    write: &dyn Fn(&std::path::Path, &str) -> Result<()>,
) -> Result<()> {
    let current = std::fs::read_to_string(file)?;
    let mut before: std::collections::BTreeMap<String, String> = read_record(record)?;
    let key = file.to_string_lossy().into_owned();
    let wanted = if mode == Mode::Off {
        match before.get(&key) {
            Some(line) => lutris_off(&current, Some(line.as_str()).filter(|l| !l.is_empty())),
            None => current.clone(),
        }
    } else {
        ensure_lutris_editable(&current)?;
        if !before.contains_key(&key) {
            // Recorded before the file changes: a failure between the two
            // must not lose what the user had.
            let line = lutris_line(&current).unwrap_or_default().to_owned();
            before.insert(key.clone(), line);
            write_record(record, &before)?;
        }
        lutris_config(&current, mode)
    };
    if wanted != current {
        write(file, &wanted)?;
    }
    if mode == Mode::Off && before.remove(&key).is_some() {
        write_record(record, &before)?;
    }
    Ok(())
}

fn ensure_lutris_editable(current: &str) -> Result<()> {
    anyhow::ensure!(
        lutris_editable(current),
        UserError::plain(N_(
            "This game's system options in Lutris were written by hand in a form Big Game Mode does not change. Nothing was written: switch MangoHud on in Lutris."
        ))
    );
    Ok(())
}

/// Whether the `system:` section of a Lutris game YAML, if any, is laid out as
/// Lutris writes it: anything else would lose options or stop parsing with a
/// line put in.
fn lutris_editable(current: &str) -> bool {
    let mut lines = current.lines();
    while let Some(line) = lines.next() {
        if line.starts_with("\"system\"") || line.starts_with("'system'") {
            return false;
        }
        let Some(rest) = line.strip_prefix("system:") else {
            continue;
        };
        let first = lines
            .clone()
            .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
            .unwrap_or_default();
        let indent = first.len() - first.trim_start().len();
        return match rest.trim() {
            "" => indent == 0 || indent == 2,
            "{}" => true,
            _ => false,
        };
    }
    true
}

/// Where the `mangohud` option of the `system:` section is in `lines`.
fn lutris_line_at(lines: &[&str]) -> Option<usize> {
    let header = lines
        .iter()
        .position(|l| *l == "system:" || l.starts_with("system: "))?;
    (header + 1..lines.len())
        .take_while(|&i| lines[i].is_empty() || lines[i].starts_with(' '))
        .find(|&i| {
            lines[i].starts_with("  ")
                && !lines[i].starts_with("   ")
                && lines[i].trim_start().starts_with("mangohud:")
        })
}

/// The `mangohud` line of a Lutris game YAML's `system:` section.
fn lutris_line(current: &str) -> Option<&str> {
    let lines: Vec<&str> = current.lines().collect();
    lutris_line_at(&lines).map(|i| lines[i])
}

/// A Lutris game YAML with Big Game Mode's `mangohud: true` taken out:
/// `before`, the line the game had before it, put back, or the line
/// removed when it had none. A `mangohud` line other than Big Game Mode's
/// is the user's, and the file stays as it is.
#[must_use]
pub fn lutris_off(current: &str, before: Option<&str>) -> String {
    let mut lines: Vec<&str> = current.lines().collect();
    let Some(at) = lutris_line_at(&lines).filter(|&i| lines[i] == LUTRIS_ON) else {
        return current.to_owned();
    };
    let Some(line) = before else {
        return lutris_config(current, Mode::Off);
    };
    lines[at] = line;
    let mut text = lines.join("\n");
    if current.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// A Lutris game YAML with `mode` applied to its `system:` section's
/// `mangohud` option. Only that line (and, when there was none, the section
/// header) changes; comments, order and every other key stay byte for byte.
#[must_use]
pub fn lutris_config(current: &str, mode: Mode) -> String {
    let lines: Vec<&str> = current.lines().collect();
    let header = lines
        .iter()
        .position(|l| *l == "system:" || l.starts_with("system: "));
    let on = mode != Mode::Off;
    let mut out: Vec<String> = lines.iter().map(|l| (*l).to_owned()).collect();
    match header {
        None if !on => return current.to_owned(),
        None => {
            out.push("system:".into());
            out.push(LUTRIS_ON.into());
        }
        Some(h) => {
            // `system: {}` or another flow value: make it a block.
            if out[h] != "system:" {
                out[h] = "system:".into();
            }
            let end = (h + 1..out.len())
                .find(|&i| !out[i].is_empty() && !out[i].starts_with(' '))
                .unwrap_or(out.len());
            let found = (h + 1..end).find(|&i| {
                let t = out[i].trim_start();
                out[i].starts_with("  ") && !out[i].starts_with("   ") && t.starts_with("mangohud:")
            });
            match (found, on) {
                (Some(i), true) => LUTRIS_ON.clone_into(&mut out[i]),
                (Some(i), false) => {
                    out.remove(i);
                    // A section left with nothing in it goes too.
                    if (h + 1..end - 1).all(|j| out[j].trim().is_empty()) {
                        out.remove(h);
                    }
                }
                (None, true) => out.insert(h + 1, LUTRIS_ON.into()),
                (None, false) => {}
            }
        }
    }
    let mut text = out.join("\n");
    if current.ends_with('\n') || current.is_empty() {
        text.push('\n');
    }
    text
}

/// The command that installs `MangoHud`'s Flatpak extension for the runtime
/// of Flatpak app `app_id`, when it is missing; `None` when it is there, or
/// the app is not a Flatpak this machine has.
#[must_use]
pub fn missing_flatpak_extension(app_id: &str) -> Option<String> {
    missing_flatpak_layer(app_id, "org.freedesktop.Platform.VulkanLayer.MangoHud")
}

/// The command that installs Flatpak extension `ext` (one of the runtime's
/// `org.freedesktop.Platform.VulkanLayer.*`) for the runtime of Flatpak app
/// `app_id`, when it is missing; `None` when it is there, or the app is not
/// a Flatpak this machine has.
#[must_use]
pub fn missing_flatpak_layer(app_id: &str, ext: &str) -> Option<String> {
    let installs = crate::paths::flatpak_installations();
    let branch = installs.iter().find_map(|base| {
        let meta = std::fs::read_to_string(
            base.join("app")
                .join(app_id)
                .join("current/active/metadata"),
        )
        .ok()?;
        flatpak_runtime_branch(&meta)
    })?;
    let present = installs.iter().any(|base| {
        base.join("runtime")
            .join(ext)
            .join("x86_64")
            .join(&branch)
            .is_dir()
    });
    (!present).then(|| format!("flatpak install flathub {ext}//{branch}"))
}

/// The branch of the runtime a Flatpak app's `metadata` names:
/// `runtime=org.freedesktop.Platform/x86_64/25.08` → `25.08`.
fn flatpak_runtime_branch(metadata: &str) -> Option<String> {
    metadata
        .lines()
        .find_map(|l| l.strip_prefix("runtime="))
        .and_then(|r| r.rsplit('/').next())
        .filter(|b| !b.is_empty())
        .map(str::to_owned)
}

/// The game's `MangoHud` setting, as saved.
#[must_use]
pub fn mode_for(process: &str) -> Mode {
    crate::game_settings::load(process).map_or(Mode::Off, |s| s.mangohud)
}

// ── Overlay style ───────────────────────────────────────────────────────────

/// How the overlay looks, for every game that shows it.
///
/// `MangoHud` reads `$XDG_CONFIG_HOME/MangoHud/MangoHud.conf` (a per-game file
/// there, `wine-<game>.conf` or `<program>.conf`, takes precedence, and so
/// do `MANGOHUD_CONFIG`/`MANGOHUD_CONFIGFILE`). Big Game Mode writes that file
/// only when a style is chosen, marks it as its own, and keeps the user's
/// file to put back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// The user's own file, or `MangoHud`'s defaults when there is none.
    Own,
    /// One line across the top, as the Steam Deck's level 2: frame rate,
    /// frame times, CPU, GPU, memory and power.
    Basic,
    /// A column, as the Steam Deck's level 3: each processor with its load,
    /// temperature, clock and power, then memory and the frame times.
    Full,
}

/// The first line of a file Big Game Mode wrote.
const STYLE_MARKER: &str = "# Managed by BiGame-mode";

/// Options every style shares. Only options `MangoHud` 0.8.4 parses
/// (`overlay_params.h`); a key it does not know is ignored with a warning.
const STYLE_COMMON: &[&str] = &[
    "legacy_layout=0",
    "position=top-left",
    "background_alpha=0.5",
    "round_corners=8",
    "font_size=20",
    "text_outline",
];

const STYLE_BASIC: &[&str] = &[
    "horizontal",
    "hud_no_margin",
    "table_columns=20",
    "fps",
    "frame_timing",
    "cpu_stats",
    "cpu_power",
    "gpu_stats",
    "gpu_power",
    "ram",
    "vram",
    "battery",
];

const STYLE_FULL: &[&str] = &[
    "gpu_stats",
    "gpu_temp",
    "gpu_core_clock",
    "gpu_mem_clock",
    "gpu_power",
    "vram",
    "cpu_stats",
    "cpu_temp",
    "cpu_mhz",
    "cpu_power",
    "ram",
    "fps",
    "frametime",
    "frame_timing",
    "battery",
];

/// What this machine can show: `MangoHud` logs an error and leaves an empty
/// line for a metric it cannot read, so a style asks only for these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metrics {
    /// CPU power: RAPL readable by the user, or a `zenpower`/`amd_energy`
    /// sensor (RAPL is root-only on many systems).
    pub cpu_power: bool,
    /// A battery (a laptop or a handheld).
    pub battery: bool,
}

impl Metrics {
    /// Read them from sysfs.
    #[must_use]
    pub fn detect() -> Self {
        let rapl = std::fs::File::open("/sys/class/powercap/intel-rapl:0/energy_uj").is_ok();
        let sensor = std::fs::read_dir("/sys/class/hwmon").is_ok_and(|d| {
            d.flatten().any(|h| {
                std::fs::read_to_string(h.path().join("name"))
                    .is_ok_and(|n| matches!(n.trim(), "zenpower" | "amd_energy"))
            })
        });
        let battery = std::fs::read_dir("/sys/class/power_supply").is_ok_and(|d| {
            d.flatten()
                .any(|p| p.file_name().to_string_lossy().starts_with("BAT"))
        });
        Self {
            cpu_power: rapl || sensor,
            battery,
        }
    }
}

/// The file for `style` on this machine; `None` for [`Style::Own`].
#[must_use]
pub fn style_config(style: Style) -> Option<String> {
    style_config_for(style, Metrics::detect())
}

/// The file for `style` with the metrics `m` says exist.
#[must_use]
pub fn style_config_for(style: Style, m: Metrics) -> Option<String> {
    let (name, options) = match style {
        Style::Own => return None,
        Style::Basic => ("basic", STYLE_BASIC),
        Style::Full => ("full", STYLE_FULL),
    };
    let mut out = format!(
        "{STYLE_MARKER}: style {name}.\n\
         # Written by Big Game Mode (Tuning → Monitoring). Choose \"My own file\" there to\n\
         # put back the file that was here. Shift_R+F12 shows or hides the overlay.\n"
    );
    for o in STYLE_COMMON.iter().chain(options) {
        if (*o == "cpu_power" && !m.cpu_power) || (*o == "battery" && !m.battery) {
            continue;
        }
        out.push_str(o);
        out.push('\n');
    }
    Some(out)
}

/// `MangoHud`'s configuration file.
#[must_use]
pub fn style_path() -> std::path::PathBuf {
    crate::paths::config_home().join("MangoHud/MangoHud.conf")
}

/// Where the user's own file is kept while a style is in place.
fn style_backup() -> std::path::PathBuf {
    crate::paths::state_home().join("bigame-mode/mangohud/MangoHud.conf.user")
}

/// What `MangoHud.conf` holds now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StyleState {
    /// No file: `MangoHud`'s own defaults.
    Defaults,
    /// A file Big Game Mode did not write.
    Own,
    /// A style Big Game Mode wrote.
    Style(Style),
}

/// Read which style is in place.
#[must_use]
pub fn current_style() -> StyleState {
    style_state_of(config_text(&style_path()).as_deref())
}

fn style_state_of(text: Option<&str>) -> StyleState {
    let Some(text) = text else {
        return StyleState::Defaults;
    };
    let first = text.lines().next().unwrap_or_default();
    match first.strip_prefix(STYLE_MARKER) {
        Some(rest) if rest.contains("style full") => StyleState::Style(Style::Full),
        Some(rest) if rest.contains("style basic") => StyleState::Style(Style::Basic),
        _ => StyleState::Own,
    }
}

/// Put `style` in place. The first time, the user's own file (if any) is
/// moved aside; [`Style::Own`] puts it back, or removes Big Game Mode's file
/// when there was none. A file Big Game Mode did not write is never replaced
/// without being kept first.
///
/// # Errors
/// Returns an error if a file cannot be read, moved or written.
pub fn set_style(style: Style) -> Result<()> {
    set_style_at(style, &style_path(), &style_backup())
}

fn set_style_at(style: Style, path: &std::path::Path, backup: &std::path::Path) -> Result<()> {
    use anyhow::Context;
    let state = style_state_of(config_text(path).as_deref());
    match style_config(style) {
        None => {
            if !matches!(state, StyleState::Style(_)) {
                return Ok(()); // Already the user's own.
            }
            if !put_back(backup, path)? {
                std::fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?;
            }
        }
        Some(text) => {
            if state == StyleState::Own {
                keep_aside(path, backup)?;
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            crate::whole_file::replace_synced(path, text.as_bytes())?;
        }
    }
    Ok(())
}

// ── A configuration file that may be the user's ─────────────────────────────

/// The text of the configuration file at `path`, to look for Big Game
/// Mode's marker in its first line; `None` only when nothing is there. A
/// file that is not UTF-8, cannot be read, or is a symlink to nothing is
/// still something the user put there: it reads as text without the
/// marker, so it is kept before anything replaces it.
pub(crate) fn config_text(path: &std::path::Path) -> Option<String> {
    match std::fs::read(path) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && std::fs::symlink_metadata(path).is_err() =>
        {
            None
        }
        Err(_) => Some(String::new()),
    }
}

/// Keep the user's file at `path` in `backup` before Big Game Mode's
/// replaces it: what it holds, byte for byte, or a symlink to nothing as
/// that symlink.
///
/// # Errors
/// Returns an error, and `path` must then not be replaced, when it cannot
/// be kept.
pub(crate) fn keep_aside(path: &std::path::Path, backup: &std::path::Path) -> Result<()> {
    use anyhow::Context;
    if let Some(dir) = backup.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    // Copying onto a symlink kept earlier would write where it points.
    if std::fs::symlink_metadata(backup).is_ok_and(|m| m.file_type().is_symlink()) {
        std::fs::remove_file(backup).with_context(|| format!("remove {}", backup.display()))?;
    }
    let dangling = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
        && std::fs::metadata(path).is_err();
    if dangling {
        let target =
            std::fs::read_link(path).with_context(|| format!("read link {}", path.display()))?;
        std::os::unix::fs::symlink(target, backup)
    } else {
        std::fs::copy(path, backup).map(drop)
    }
    .with_context(|| format!("keep {}", path.display()))
}

/// Put what is kept in `backup` back at `path`; whether anything was. A kept
/// symlink comes back as one. Of a kept file, a symlink at `path` stays: the
/// file it points to is the one put back.
///
/// # Errors
/// Returns an error when the kept file cannot be put back; it is then still
/// in `backup`.
#[expect(clippy::disallowed_methods, reason = "kept: puts a symlink back")]
pub(crate) fn put_back(backup: &std::path::Path, path: &std::path::Path) -> Result<bool> {
    use anyhow::Context;
    let Ok(kept) = std::fs::symlink_metadata(backup) else {
        return Ok(false);
    };
    if kept.file_type().is_symlink() {
        let target = std::fs::read_link(backup)
            .with_context(|| format!("read link {}", backup.display()))?;
        // Made beside `path` and moved over it: `backup` may be on another
        // file system.
        let link = path.with_extension(format!("bigame-{}.link", std::process::id()));
        std::os::unix::fs::symlink(target, &link)
            .and_then(|()| std::fs::rename(&link, path))
            .with_context(|| format!("put back {}", path.display()))?;
        std::fs::remove_file(backup).with_context(|| format!("remove {}", backup.display()))?;
        return Ok(true);
    }
    // Not a rename: the two may be on different file systems.
    let kept = std::fs::read(backup).with_context(|| format!("read {}", backup.display()))?;
    crate::whole_file::replace_synced(path, &kept)?;
    std::fs::remove_file(backup).with_context(|| format!("remove {}", backup.display()))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_changed_since_keeps_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let (game, record) = (dir.path().join("game.yml"), dir.path().join("record"));
        let text = |s: &str| Some(s.to_owned());
        let launcher = Rewritten {
            readers: Vec::new(),
            files: vec![
                (game.clone(), text("before"), text("after")),
                (record.clone(), None, text("recorded")),
            ],
        };
        std::fs::write(&game, "edited since").unwrap();
        std::fs::write(&record, "recorded").unwrap();
        launcher.put_back().unwrap_err();
        assert_eq!(std::fs::read_to_string(&game).unwrap(), "edited since");
        assert!(record.exists());
        std::fs::write(&game, "after").unwrap();
        launcher.put_back().unwrap();
        assert_eq!(std::fs::read_to_string(&game).unwrap(), "before");
        assert!(!record.exists());
    }

    #[test]
    fn forced_adds_no_second_wrapper() {
        // The user's own wrapper further from the command already runs it.
        let (options, added) = launch_options("mangohud gamemoderun %command%", None, Mode::Forced);
        assert_eq!(options, "mangohud gamemoderun %command%");
        assert_eq!(added, None);
        let (options, added) =
            launch_options("/usr/bin/mangohud %command% -dx12", None, Mode::Forced);
        assert_eq!(options, "/usr/bin/mangohud %command% -dx12");
        assert_eq!(added, None);
        // Without one, it goes in front of the command.
        let (options, added) = launch_options("gamemoderun %command%", None, Mode::Forced);
        assert_eq!(options, "gamemoderun mangohud %command%");
        assert_eq!(added, Some(WRAPPER));
    }

    /// Every option `MangoHud` 0.8.4 parses that a style uses
    /// (`src/overlay_params.h`, v0.8.4).
    const KNOWN_084: &[&str] = &[
        "legacy_layout",
        "position",
        "background_alpha",
        "round_corners",
        "font_size",
        "text_outline",
        "horizontal",
        "hud_no_margin",
        "table_columns",
        "fps",
        "frametime",
        "frame_timing",
        "cpu_stats",
        "cpu_temp",
        "cpu_mhz",
        "cpu_power",
        "gpu_stats",
        "gpu_temp",
        "gpu_core_clock",
        "gpu_mem_clock",
        "gpu_power",
        "ram",
        "vram",
        "battery",
    ];

    #[test]
    fn styles_use_only_options_mangohud_084_knows() {
        for style in [Style::Basic, Style::Full] {
            let text = style_config(style).unwrap();
            for line in text.lines().filter(|l| !l.starts_with('#')) {
                let key = line.split('=').next().unwrap();
                assert!(KNOWN_084.contains(&key), "{style:?}: {key}");
            }
        }
        assert_eq!(style_config(Style::Own), None);
    }

    #[test]
    fn a_style_asks_only_for_what_the_machine_can_show() {
        let desktop = Metrics {
            cpu_power: false,
            battery: false,
        };
        let text = style_config_for(Style::Full, desktop).unwrap();
        assert!(
            !text.lines().any(|l| l == "cpu_power" || l == "battery"),
            "{text}"
        );
        let laptop = Metrics {
            cpu_power: true,
            battery: true,
        };
        let text = style_config_for(Style::Basic, laptop).unwrap();
        assert!(text.lines().any(|l| l == "cpu_power") && text.lines().any(|l| l == "battery"));
    }

    #[test]
    fn a_style_is_recognized_by_its_first_line() {
        assert_eq!(style_state_of(None), StyleState::Defaults);
        assert_eq!(style_state_of(Some("fps\n")), StyleState::Own);
        for style in [Style::Basic, Style::Full] {
            let text = style_config(style).unwrap();
            assert_eq!(style_state_of(Some(&text)), StyleState::Style(style));
        }
    }

    #[test]
    fn the_users_own_file_is_kept_and_put_back() {
        let dir = crate::tests::tempdir("mangohud_style");
        let path = dir.join("MangoHud/MangoHud.conf");
        let backup = dir.join("state/MangoHud.conf.user");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "# Goverlay\nfps\n").unwrap();

        set_style_at(Style::Basic, &path, &backup).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .starts_with(STYLE_MARKER)
        );
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "# Goverlay\nfps\n"
        );
        // Switching between styles keeps the first backup.
        set_style_at(Style::Full, &path, &backup).unwrap();
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "# Goverlay\nfps\n"
        );

        set_style_at(Style::Own, &path, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Goverlay\nfps\n");
        assert!(!backup.exists());
        // Own again changes nothing.
        set_style_at(Style::Own, &path, &backup).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Goverlay\nfps\n");
    }

    #[test]
    fn with_no_file_before_own_removes_the_style() {
        let dir = crate::tests::tempdir("mangohud_style_none");
        let path = dir.join("MangoHud/MangoHud.conf");
        let backup = dir.join("state/MangoHud.conf.user");
        set_style_at(Style::Full, &path, &backup).unwrap();
        assert!(path.exists() && !backup.exists());
        set_style_at(Style::Own, &path, &backup).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_file_that_is_not_utf8_or_a_symlink_to_nothing_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("MangoHud/MangoHud.conf");
        let backup = dir.path().join("state/MangoHud.conf.user");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Latin-1, as an old editor saved it.
        let latin1 = b"# r\xe9glages\nfps\n".to_vec();
        std::fs::write(&path, &latin1).unwrap();
        assert_eq!(
            style_state_of(config_text(&path).as_deref()),
            StyleState::Own
        );
        set_style_at(Style::Basic, &path, &backup).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), latin1);
        set_style_at(Style::Own, &path, &backup).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), latin1);

        // A link whose file is gone (an unmounted dotfiles folder).
        std::fs::remove_file(&path).unwrap();
        let gone = dir.path().join("unmounted/MangoHud.conf");
        std::os::unix::fs::symlink(&gone, &path).unwrap();
        assert_eq!(
            style_state_of(config_text(&path).as_deref()),
            StyleState::Own
        );
        set_style_at(Style::Full, &path, &backup).unwrap();
        assert_eq!(std::fs::read_link(&backup).unwrap(), gone);
        set_style_at(Style::Own, &path, &backup).unwrap();
        assert_eq!(std::fs::read_link(&path).unwrap(), gone);
        assert!(std::fs::symlink_metadata(&backup).is_err());
    }

    #[test]
    fn a_dotfile_managers_symlink_stays_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles/MangoHud.conf");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "fps\n").unwrap();
        let path = dir.path().join("MangoHud/MangoHud.conf");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        let backup = dir.path().join("state/MangoHud.conf.user");

        set_style_at(Style::Basic, &path, &backup).unwrap();
        assert_eq!(std::fs::read_link(&path).unwrap(), real);
        assert!(
            std::fs::read_to_string(&real)
                .unwrap()
                .starts_with(STYLE_MARKER)
        );
        set_style_at(Style::Own, &path, &backup).unwrap();
        assert_eq!(std::fs::read_link(&path).unwrap(), real);
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "fps\n");
    }

    /// `launch_options` as a chain of saves: what it added is what the next
    /// call takes out.
    fn steam(current: &str, added: Option<&str>, mode: Mode) -> (String, Option<String>) {
        let (out, add) = launch_options(current, added, mode);
        (out, add.map(str::to_owned))
    }

    #[test]
    fn empty_launch_options_get_the_layer_or_the_wrapper() {
        assert_eq!(
            steam("", None, Mode::On),
            ("MANGOHUD=1 %command%".into(), Some(LAYER.into()))
        );
        assert_eq!(
            steam("", None, Mode::Forced),
            ("mangohud %command%".into(), Some(WRAPPER.into()))
        );
        assert_eq!(steam("", None, Mode::Off), (String::new(), None));
    }

    #[test]
    fn the_overlay_is_found_in_launch_options() {
        for (options, word) in [
            ("MANGOHUD=1 gamemoderun %command%", Some("MANGOHUD=1")),
            ("gamemoderun mangohud %command% -novid", Some("mangohud")),
            ("MANGOHUD=0 %command% mangohud", None),
            ("MANGOHUD=1", None),
            ("", None),
        ] {
            assert_eq!(word_in(options), word, "{options}");
        }
    }

    #[test]
    fn the_users_own_options_are_kept_in_place() {
        let mine = "PROTON_LOG=1 gamemoderun %command% -dx12";
        assert_eq!(
            steam(mine, None, Mode::On).0,
            "MANGOHUD=1 PROTON_LOG=1 gamemoderun %command% -dx12"
        );
        assert_eq!(
            steam(mine, None, Mode::Forced).0,
            "PROTON_LOG=1 gamemoderun mangohud %command% -dx12"
        );
        // Plain arguments follow the command.
        assert_eq!(
            steam("-novid", None, Mode::On).0,
            "MANGOHUD=1 %command% -novid"
        );
        // A quoted command is the command.
        assert_eq!(
            steam("\"%command%\" -name 'A  B'", None, Mode::Forced).0,
            "mangohud \"%command%\" -name 'A  B'"
        );
    }

    #[test]
    fn switching_mode_replaces_what_this_module_added_and_off_removes_it() {
        let (on, added) = steam("gamemoderun %command%", None, Mode::On);
        let (forced, added) = steam(&on, added.as_deref(), Mode::Forced);
        assert_eq!(forced, "gamemoderun mangohud %command%");
        let (off, added) = steam(&forced, added.as_deref(), Mode::Off);
        assert_eq!((off.as_str(), added), ("gamemoderun %command%", None));
        // Applying twice changes nothing.
        let (again, _) = steam(&on, Some(LAYER), Mode::On);
        assert_eq!(again, on);
    }

    #[test]
    fn what_the_user_typed_is_never_taken_out() {
        // Their own MANGOHUD=1: On adds nothing, so Off removes nothing.
        let mine = "MANGOHUD=1 %command%";
        let (on, added) = steam(mine, None, Mode::On);
        assert_eq!((on.as_str(), added.as_deref()), (mine, None));
        assert_eq!(steam(&on, added.as_deref(), Mode::Off).0, mine);
        // Their own wrapper, likewise.
        let mine = "mangohud %command%";
        let (forced, added) = steam(mine, None, Mode::Forced);
        assert_eq!(added, None);
        assert_eq!(steam(&forced, added.as_deref(), Mode::Off).0, mine);
        // An older version recorded nothing: the word for the saved mode was
        // its own.
        assert_eq!(legacy_added(Mode::On).as_deref(), Some(LAYER));
        assert_eq!(
            steam(mine, legacy_added(Mode::Forced).as_deref(), Mode::Off).0,
            ""
        );
    }

    #[test]
    fn the_record_of_added_words_reads_back() {
        let dir = crate::tests::tempdir("mangohud_added");
        let path = dir.join("state/steam-added.toml");
        let records: std::collections::BTreeMap<String, SteamRecord> = read_record(&path).unwrap();
        // Nothing recorded: what an older version added for the saved mode.
        assert_eq!(
            added_in(records.get("Game.exe"), Mode::Forced, "/a", "10").as_deref(),
            Some(WRAPPER)
        );
        // A record from before 2.3.2: one word for every account.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "\"Game.exe\" = \"MANGOHUD=1\"\n\"Other.exe\" = \"\"\n",
        )
        .unwrap();
        let mut records: std::collections::BTreeMap<String, SteamRecord> =
            read_record(&path).unwrap();
        for account in ["/a", "/b"] {
            assert_eq!(
                added_in(records.get("Game.exe"), Mode::Forced, account, "10").as_deref(),
                Some(LAYER)
            );
        }
        assert_eq!(
            added_in(records.get("Other.exe"), Mode::On, "/a", "10"),
            None
        );
        // By account now, next to the older records.
        let mut by = crate::steam::Inserted::new();
        by.entry("/a".into())
            .or_default()
            .insert("10".into(), LAYER.into());
        records.insert("Game.exe".into(), SteamRecord::Accounts(by));
        write_record(&path, &records).unwrap();
        let records: std::collections::BTreeMap<String, SteamRecord> = read_record(&path).unwrap();
        let game = records.get("Game.exe");
        assert_eq!(added_in(game, Mode::On, "/a", "10").as_deref(), Some(LAYER));
        assert_eq!(added_in(game, Mode::On, "/b", "10"), None);
        assert_eq!(
            added_in(records.get("Other.exe"), Mode::On, "/a", "10"),
            None
        );
        std::fs::write(&path, "not = [toml").unwrap();
        assert!(
            read_record::<std::collections::BTreeMap<String, SteamRecord>>(&path).is_err(),
            "a broken record is said"
        );
    }

    #[test]
    fn each_account_takes_out_only_what_was_added_there() {
        // The user typed MANGOHUD=1 in account "a"; "b" has nothing.
        let store = std::cell::RefCell::new(std::collections::HashMap::from([
            ("a".to_owned(), "MANGOHUD=1 %command%".to_owned()),
            ("b".to_owned(), "-novid".to_owned()),
        ]));
        let read = |c: &std::path::Path, _: &str| {
            store.borrow().get(c.to_string_lossy().as_ref()).cloned()
        };
        let accounts = [std::path::PathBuf::from("a"), "b".into()];
        let apps = ["10".to_owned()];
        let apply = |record: Option<&SteamRecord>, saved, mode| {
            let (changes, added, _) = steam_plan(&accounts, &apps, &read, record, saved, mode);
            for c in changes {
                store
                    .borrow_mut()
                    .insert(c.config.to_string_lossy().into_owned(), c.after);
            }
            SteamRecord::Accounts(added)
        };
        let on = apply(None, Mode::Off, Mode::On);
        assert_eq!(store.borrow()["a"], "MANGOHUD=1 %command%");
        assert_eq!(store.borrow()["b"], "MANGOHUD=1 %command% -novid");
        let off = apply(Some(&on), Mode::On, Mode::Off);
        assert_eq!(store.borrow()["a"], "MANGOHUD=1 %command%", "theirs stays");
        // Steam reads arguments alone as following the command.
        assert_eq!(store.borrow()["b"], "%command% -novid");
        assert_eq!(off, SteamRecord::Accounts(crate::steam::Inserted::new()));
    }

    #[test]
    fn heroic_gets_its_own_switch_or_the_variable_and_off_takes_out_only_that() {
        use crate::heroic_launch::{Defaults, Wanted, Written, transform};
        let value = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap();
        // A game with no variables of its own, and Heroic's defaults with
        // some: the game's list starts from them, so it keeps them.
        let file = r#"{
  "cb3bf": {
    "wineVersion": {"name": "Proton - GE-Proton-latest", "type": "proton"}
  },
  "version": "v0",
  "explicit": true
}"#;
        let defaults = Defaults {
            env: vec![serde_json::json!({"key": "DXVK_ASYNC", "value": "1"})],
            ..Defaults::default()
        };
        let on = Wanted {
            env: vec![("MANGOHUD".into(), "1".into())],
            ..Wanted::default()
        };
        let (text, written) =
            transform(file, "cb3bf", &Written::default(), &on, &defaults).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let env = v["cb3bf"]["enviromentOptions"].as_array().unwrap();
        assert!(env.iter().any(|e| e["key"] == "DXVK_ASYNC"), "{v}");
        assert!(
            env.iter()
                .any(|e| e["key"] == "MANGOHUD" && e["value"] == "1")
        );
        assert!(
            v["cb3bf"].get("showMangohud").is_none(),
            "Heroic's default stays"
        );
        // Off: back to the file as it was.
        let (off, _) = transform(&text, "cb3bf", &written, &Wanted::default(), &defaults).unwrap();
        assert_eq!(value(&off), value(file));

        let forced = Wanted {
            show_mangohud: true,
            ..Wanted::default()
        };
        let (text, written) =
            transform(file, "cb3bf", &Written::default(), &forced, &defaults).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["cb3bf"]["showMangohud"], true);
        assert!(v["cb3bf"].get("enviromentOptions").is_none());
        let (off, _) = transform(&text, "cb3bf", &written, &Wanted::default(), &defaults).unwrap();
        assert_eq!(value(&off), value(file));

        // The user's own MANGOHUD in the game's list is theirs: On writes
        // nothing over it, and Off leaves it.
        let mine = file.replace(
            "\"wineVersion\"",
            "\"enviromentOptions\": [{\"key\": \"MANGOHUD\", \"value\": \"1\"}],\n    \"wineVersion\"",
        );
        let (same, written) =
            transform(&mine, "cb3bf", &Written::default(), &on, &defaults).unwrap();
        assert!(written.is_empty());
        let (off, _) = transform(&same, "cb3bf", &written, &Wanted::default(), &defaults).unwrap();
        assert_eq!(value(&off), value(&mine));
    }

    #[test]
    fn a_system_section_written_by_hand_is_refused() {
        for taken in [
            "name: Game\n",
            "system: {}\nwine: {}\n",
            "system:\nwine: {}\n",
            "system:\n  # mine\n  env:\n    LANG: C\n",
        ] {
            assert!(lutris_editable(taken), "{taken}");
        }
        for by_hand in [
            "system: {env: {LANG: C}, gamemode: true}\n",
            "system:\n    gamemode: true\n",
            "\"system\":\n  gamemode: true\n",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (file, record) = (dir.path().join("game.yml"), dir.path().join("record.toml"));
            std::fs::write(&file, by_hand).unwrap();
            let refused = lutris_apply(&file, &record, Mode::On, &|_, _| {
                panic!("written: {by_hand}")
            });
            assert!(refused.is_err(), "{by_hand}");
            assert!(!record.exists());
        }
    }

    #[test]
    fn lutris_gets_its_own_option_and_nothing_else_moves() {
        // As Lutris writes a game with no system options.
        let plain = "game:\n  exe: /games/Game/run.sh\nname: Game\nrunner: linux\n";
        let on = lutris_config(plain, Mode::Forced);
        assert_eq!(on, format!("{plain}system:\n  mangohud: true\n"));
        assert_eq!(
            lutris_config(&on, Mode::On),
            on,
            "On is Lutris's own option too"
        );
        assert_eq!(
            lutris_config(&on, Mode::Off),
            plain,
            "the section it added goes"
        );

        // An existing section keeps its other options.
        let with = "game:\n  exe: /g/x.exe\nsystem:\n  env:\n    LANG: C\n  mangohud: false\nwine:\n  version: ge\n";
        let on = lutris_config(with, Mode::On);
        assert!(
            on.contains("system:\n  env:\n    LANG: C\n  mangohud: true\nwine:"),
            "{on}"
        );
        let off = lutris_config(&on, Mode::Off);
        assert_eq!(
            off,
            "game:\n  exe: /g/x.exe\nsystem:\n  env:\n    LANG: C\nwine:\n  version: ge\n"
        );

        // A flow mapping becomes a block.
        assert_eq!(
            lutris_config("system: {}\n", Mode::On),
            "system:\n  mangohud: true\n"
        );
        // Off with nothing to remove changes nothing.
        assert_eq!(lutris_config(plain, Mode::Off), plain);
    }

    #[test]
    fn the_launchers_file_is_kept_once_and_then_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lutris/games/game.yml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "theirs\n").unwrap();
        let backups = dir.path().join("backups");
        write_keeping_backup_in(&file, "ours 1\n", &backups).unwrap();
        write_keeping_backup_in(&file, "ours 2\n", &backups).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "ours 2\n");
        let kept: Vec<_> = std::fs::read_dir(&backups).unwrap().flatten().collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(kept[0].path()).unwrap(), "theirs\n");
        let names: Vec<String> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["game.yml"]);
    }

    #[test]
    fn lutris_off_puts_back_what_the_game_had() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("game.yml");
        let record = dir.path().join("state/lutris-before.toml");
        let write =
            |f: &std::path::Path, t: &str| crate::whole_file::replace_synced(f, t.as_bytes());
        let game = "game:\n  exe: /g/x\nsystem:\n  env:\n    LANG: C\n";
        let run = |before: &str, mode| {
            std::fs::write(&file, before).unwrap();
            lutris_apply(&file, &record, mode, &write).unwrap();
            std::fs::read_to_string(&file).unwrap()
        };
        for theirs in [
            "  mangohud: true",
            "  mangohud: false",
            "  mangohud: false  # slow",
        ] {
            let mine = format!("{game}{theirs}\n");
            let on = run(&mine, Mode::On);
            assert!(on.contains(&format!("\n{LUTRIS_ON}\n")), "{on}");
            // Forced after On keeps the first record.
            std::fs::write(&file, &on).unwrap();
            lutris_apply(&file, &record, Mode::Forced, &write).unwrap();
            assert_eq!(run(&on, Mode::Off), mine, "{theirs}");
            assert!(
                read_record::<std::collections::BTreeMap<String, String>>(&record)
                    .unwrap()
                    .is_empty()
            );
        }
        // None before: the line goes, and the section it added with it.
        let plain = "game:\n  exe: /g/x\n";
        let on = run(plain, Mode::On);
        assert_eq!(run(&on, Mode::Off), plain);

        // Set by the user, nothing from Big Game Mode: Off leaves it.
        let theirs = format!("{game}  mangohud: true\n");
        assert_eq!(run(&theirs, Mode::Off), theirs);
        // Changed since in Lutris: theirs now.
        run(plain, Mode::On);
        let changed = "game:\n  exe: /g/x\nsystem:\n  mangohud: false\n";
        assert_eq!(run(changed, Mode::Off), changed);
    }

    #[test]
    fn the_runtime_branch_is_read_from_the_flatpak_metadata() {
        let meta = "[Application]\nname=com.heroicgameslauncher.hgl\nruntime=org.freedesktop.Platform/x86_64/25.08\nsdk=org.freedesktop.Sdk/x86_64/25.08\n";
        assert_eq!(flatpak_runtime_branch(meta).as_deref(), Some("25.08"));
        assert_eq!(flatpak_runtime_branch("[Application]\n"), None);
    }

    #[test]
    fn a_kept_symlink_comes_back_as_one() {
        let dir = tempfile::tempdir().unwrap();
        let [link, real, backup] = ["link", "real", "backup"].map(|n| dir.path().join(n));
        std::os::unix::fs::symlink(&real, &link).unwrap();
        keep_aside(&link, &backup).unwrap();
        crate::whole_file::replace_synced(&link, b"the program's").unwrap();
        // What it points to is there again by then.
        std::fs::write(&real, "mine").unwrap();
        assert!(put_back(&backup, &link).unwrap());
        assert_eq!(std::fs::read_link(&link).unwrap(), real);
        assert_eq!(std::fs::read(&real).unwrap(), b"mine");
        assert!(std::fs::symlink_metadata(&backup).is_err());
    }

    #[test]
    fn a_kept_file_is_put_back_where_its_symlink_points() {
        let dir = tempfile::tempdir().unwrap();
        let [link, real, backup] = ["link", "real", "backup"].map(|n| dir.path().join(n));
        std::fs::write(&real, "mine").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        keep_aside(&link, &backup).unwrap();
        crate::whole_file::replace_synced(&link, b"the program's").unwrap();
        assert!(put_back(&backup, &link).unwrap());
        assert_eq!(std::fs::read(&real).unwrap(), b"mine");
        assert!(std::fs::read_link(&link).is_ok());
        assert!(!backup.exists());
    }
}
