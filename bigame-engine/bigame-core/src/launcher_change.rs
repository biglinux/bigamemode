//! One change to what Steam or Heroic keeps for a game, made together with
//! Big Game Mode's own record and settings of it, or not at all.
//!
//! What is about to change is noted first, then Big Game Mode's own files are
//! written, then the launcher's. A change that fails is taken back at once. One
//! the program did not live to finish, or that could not be taken back because
//! its launcher had been opened, is taken back from the note before the next
//! change (`Turn::begin`) and when the program starts ([`take_back_unfinished`]).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::heroic_launch::Written;
use crate::launchers::Launcher;

/// Held from reading what a change starts from until it is made.
static CHANGING: Mutex<()> = Mutex::new(());

/// Wait for the change being made, if any, and keep others out until the
/// guard goes. Not while a [`Turn`] is held.
pub(crate) fn alone() -> MutexGuard<'static, ()> {
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One of Big Game Mode's own TOML files, as it was and as it will be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OwnFile {
    file: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<String>,
    after: String,
}

/// A settings file of Heroic's, as it was and as it will be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HeroicFile {
    /// The Heroic it belongs to.
    pub launcher: Launcher,
    /// The file.
    pub file: PathBuf,
    /// Its text; `None` when there is none yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// The text to write.
    pub after: String,
    /// The game's name in the file.
    #[serde(default)]
    pub app: String,
    /// What of `after` is Big Game Mode's.
    #[serde(default)]
    pub written: Written,
}

/// Everything one change writes.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LauncherChange {
    /// Big Game Mode's own files.
    pub own: Vec<OwnFile>,
    /// Games' launch options in Steam's accounts.
    pub steam: Vec<crate::steam::Change>,
    /// Games' settings in Heroic.
    pub heroic: Vec<HeroicFile>,
}

/// The launcher a turn is for; each has its own note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum For {
    Steam,
    Heroic,
}

/// What [`Turn::begin`] found.
pub(crate) enum Begun {
    /// The change can be made.
    Ready(Turn),
    /// An earlier change is still to be taken back, and this launcher, which
    /// is open, would write over that.
    Open(Launcher),
}

/// The right to change a launcher's files; no other change runs meanwhile.
pub(crate) struct Turn {
    note: PathBuf,
    _alone: MutexGuard<'static, ()>,
}

/// How launchers are written and told open; a test gives its own.
struct Launchers<'a> {
    open: &'a dyn Fn(Launcher) -> bool,
    steam: &'a dyn Fn(&Path, &str, &str) -> Result<()>,
    heroic: &'a dyn Fn(&Path, &str) -> Result<()>,
}

const LAUNCHERS: Launchers<'static> = Launchers {
    open: &|launcher| match launcher {
        Launcher::Steam => crate::steam::is_running(),
        other => crate::launchers::is_open(other),
    },
    steam: &crate::steam::set_launch_options,
    heroic: &crate::mangohud::write_keeping_backup,
};

impl OwnFile {
    /// The file at `file` with what it holds changed by `change`.
    ///
    /// # Errors
    /// Returns an error when it cannot be read or parsed.
    pub(crate) fn changed<T: Serialize + serde::de::DeserializeOwned + Default + PartialEq>(
        file: PathBuf,
        change: impl FnOnce(&mut T),
    ) -> Result<Self> {
        let before = read(&file)?;
        let parse = || -> Result<T> {
            before.as_deref().map_or_else(
                || Ok(T::default()),
                |text| toml::from_str(text).with_context(|| format!("parse {}", file.display())),
            )
        };
        let mut value = parse()?;
        change(&mut value);
        let after = if value == parse()? {
            before.clone().unwrap_or_default()
        } else {
            toml::to_string_pretty(&value)?
        };
        Ok(Self {
            file,
            before,
            after,
        })
    }

    fn changes(&self) -> bool {
        table(self.before.as_deref()).ok() != table(Some(&self.after)).ok()
    }

    fn write(&self) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        crate::whole_file::replace_synced(&self.file, self.after.as_bytes())
    }

    /// Put back each key this change wrote and that still reads as written:
    /// what was saved in the same file since stays.
    fn take_back(&self) -> Result<()> {
        let mut now = table(read(&self.file)?.as_deref())
            .with_context(|| format!("parse {}", self.file.display()))?;
        let (before, after) = (table(self.before.as_deref())?, table(Some(&self.after))?);
        let untouched = now.clone();
        for key in before.keys().chain(after.keys()) {
            if before.get(key) == after.get(key) || now.get(key) != after.get(key) {
                continue;
            }
            match before.get(key) {
                Some(value) => now.insert(key.clone(), value.clone()),
                None => now.remove(key),
            };
        }
        if now == untouched {
            return Ok(());
        }
        if now.is_empty() && self.before.is_none() {
            return std::fs::remove_file(&self.file)
                .with_context(|| format!("remove {}", self.file.display()));
        }
        crate::whole_file::replace_synced(&self.file, toml::to_string_pretty(&now)?.as_bytes())
    }
}

/// The text of `file`; `None` when there is none.
pub(crate) fn read(file: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", file.display())),
    }
}

fn table(text: Option<&str>) -> Result<toml::Table> {
    Ok(toml::from_str(text.unwrap_or_default())?)
}

/// For each word of `from`, the word of `to` it is, in the longest run of
/// words both have in the same order.
fn aligned(from: &[&str], to: &[&str]) -> Vec<Option<usize>> {
    let mut common = vec![vec![0_usize; to.len() + 1]; from.len() + 1];
    for i in (0..from.len()).rev() {
        for j in (0..to.len()).rev() {
            common[i][j] = if from[i] == to[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let mut at = 0;
    (0..from.len())
        .map(|i| {
            while at < to.len() && common[i][at] == common[i][at + 1] {
                at += 1;
            }
            let found = at < to.len() && common[i][at] > common[i + 1][at];
            let word = found.then_some(at);
            at += usize::from(found);
            word
        })
        .collect()
}

/// The launch options `now` with the change from `before` to `after` undone.
/// Options edited since keep the edit; those the change never reached are
/// left as they are.
fn options_without(now: &str, before: &str, after: &str) -> String {
    use crate::steam::{is_command, option_words};
    if now == after {
        return before.to_owned();
    }
    let (old, new, words) = (option_words(before), option_words(after), option_words(now));
    let (from_old, from_new) = (aligned(&old, &words), aligned(&new, &words));
    let unlike = |from: &[Option<usize>]| {
        let kept = from.iter().flatten().count();
        from.len() + words.len() - 2 * kept
    };
    if unlike(&from_old) <= unlike(&from_new) {
        return now.to_owned();
    }
    // What the change took out goes back after the word it followed.
    let stayed = aligned(&old, &new);
    let mut back: Vec<Vec<&str>> = vec![Vec::new(); words.len() + 1];
    let mut place = 0;
    for (word, new_at) in old.iter().zip(&stayed) {
        match new_at {
            Some(j) => place = from_new[*j].map_or(place, |at| at + 1),
            None => back[place].push(word),
        }
    }
    let put_in: Vec<usize> = (0..new.len())
        .filter(|j| !stayed.contains(&Some(*j)))
        .filter_map(|j| from_new[j])
        .collect();
    let mut out = std::mem::take(&mut back[0]);
    for (at, word) in words.iter().enumerate() {
        // The game's own command stays behind a wrapper of the user's.
        if !put_in.contains(&at) || (is_command(word) && !out.is_empty()) {
            out.push(word);
        }
        out.append(&mut back[at + 1]);
    }
    crate::steam_gamescope::joined(&out)
}

impl HeroicFile {
    /// The text `now` of the file with this change undone; `None` when there
    /// was no file. Settings changed since keep the change.
    fn without(&self, now: &str) -> Option<String> {
        if now == self.after {
            return self.before.clone();
        }
        if Some(now) == self.before.as_deref() {
            return self.before.clone();
        }
        let undone = crate::heroic_launch::transform(
            now,
            &self.app,
            &self.written,
            &crate::heroic_launch::Wanted::default(),
            &crate::heroic_launch::Defaults::default(),
        );
        Some(match undone {
            Ok((text, _)) => text,
            Err(e) => {
                tracing::warn!(target: "launch", file = %self.file.display(), error = %format!("{e:#}"),
                    "a game's settings do not read; an unfinished change to them is left as it is");
                now.to_owned()
            }
        })
    }
}

impl LauncherChange {
    fn write(&self, launchers: &Launchers) -> Result<()> {
        for own in &self.own {
            own.write()?;
        }
        for c in &self.steam {
            (launchers.steam)(&c.config, &c.app, &c.after)?;
        }
        for h in &self.heroic {
            (launchers.heroic)(&h.file, &h.after)?;
        }
        Ok(())
    }

    /// Put back whatever of this change is in force, the launcher's files
    /// first; what else was changed there since stays. Returns the launcher
    /// that is open and has to be closed for it.
    fn take_back(&self, launchers: &Launchers) -> Result<Option<Launcher>> {
        for c in &self.steam {
            let Some(now) = crate::steam::launch_options(&c.config, &c.app) else {
                continue;
            };
            let back = options_without(&now, &c.before, &c.after);
            if back != now {
                if (launchers.open)(Launcher::Steam) {
                    return Ok(Some(Launcher::Steam));
                }
                (launchers.steam)(&c.config, &c.app, &back)?;
            }
        }
        for h in &self.heroic {
            let Some(now) = read(&h.file)? else {
                continue;
            };
            let back = h.without(&now);
            if back.as_ref() != Some(&now) {
                if (launchers.open)(h.launcher) {
                    return Ok(Some(h.launcher));
                }
                match back {
                    Some(text) => (launchers.heroic)(&h.file, &text)?,
                    None => std::fs::remove_file(&h.file)
                        .with_context(|| format!("remove {}", h.file.display()))?,
                }
            }
        }
        for own in &self.own {
            own.take_back()?;
        }
        Ok(None)
    }
}

impl Turn {
    /// Wait for the change being made, if any, and take back an unfinished
    /// one to the same launcher.
    ///
    /// # Errors
    /// Returns an error when an unfinished change cannot be taken back; it is
    /// then still noted.
    pub(crate) fn begin(launcher: For) -> Result<Begun> {
        let alone = alone();
        let note = note(launcher);
        let open = take_back_noted(&note, &LAUNCHERS)?;
        if let Some(open) = open {
            return Ok(Begun::Open(open));
        }
        Ok(Begun::Ready(Self {
            note,
            _alone: alone,
        }))
    }

    /// Make `change`, or leave everything as it was.
    ///
    /// # Errors
    /// Returns an error when it was not made.
    pub(crate) fn make(self, change: LauncherChange) -> Result<()> {
        make(&self.note, change, &LAUNCHERS)
    }
}

fn note(launcher: For) -> PathBuf {
    crate::paths::state_home().join(match launcher {
        For::Steam => "bigame-mode/steam/unfinished.toml",
        For::Heroic => "bigame-mode/heroic/unfinished.toml",
    })
}

fn make(note: &Path, mut change: LauncherChange, launchers: &Launchers) -> Result<()> {
    change.own.retain(OwnFile::changes);
    if change == LauncherChange::default() {
        return Ok(());
    }
    crate::mangohud::write_record(note, &change)?;
    let made = change.write(launchers).and_then(|()| forget(note));
    if made.is_err() {
        match change
            .take_back(launchers)
            .and_then(|open| open.map_or_else(|| forget(note), |_| Ok(())).map(|()| open))
        {
            Ok(None) => {}
            Ok(Some(open)) => tracing::warn!(target: "launch", launcher = open.name(),
                "a change that failed is taken back once the launcher is closed"),
            Err(e) => tracing::warn!(target: "launch", error = %format!("{e:#}"),
                "a change that failed could not be taken back yet"),
        }
    }
    made
}

fn forget(note: &Path) -> Result<()> {
    std::fs::remove_file(note).with_context(|| format!("remove {}", note.display()))
}

/// Take back the change in `note`, if there is one. Returns the launcher
/// that has to be closed for it.
fn take_back_noted(note: &Path, launchers: &Launchers) -> Result<Option<Launcher>> {
    if let Err(e) = std::fs::File::open(note)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e).with_context(|| format!("read {}", note.display()));
    }
    // A damaged note cannot be taken back, and must not stop every later
    // change: a copy of it is kept.
    let parse = |text: &str| toml::from_str::<LauncherChange>(text);
    let Some(change) = crate::whole_file::read(note, parse) else {
        return Ok(None);
    };
    let open = change.take_back(launchers)?;
    if open.is_none() {
        forget(note)?;
        tracing::info!(target: "launch", "a change to a launcher that did not finish was taken back");
    }
    Ok(open)
}

/// Take back what an earlier run of the program was changing when it ended.
/// Reads files; not for the main thread.
pub fn take_back_unfinished() {
    for launcher in [For::Steam, For::Heroic] {
        if let Err(e) = Turn::begin(launcher) {
            tracing::warn!(target: "launch", error = %format!("{e:#}"),
                "a change to a launcher that did not finish could not be taken back");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;

    type Record = BTreeMap<String, String>;

    /// Two Steam accounts and a Heroic file, a record and the note of a
    /// change that puts words in.
    struct Games {
        dir: tempfile::TempDir,
        open: Cell<bool>,
        /// The write of a launcher's file to refuse, counted from 1.
        refuse: Cell<usize>,
        writes: Cell<usize>,
        /// Opens the launcher once a write was refused.
        opens: Cell<bool>,
        written: RefCell<Vec<PathBuf>>,
    }

    const VDF: &str = "\"UserLocalConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"apps\"\n\t\t\t\t{\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n";

    impl Games {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            for account in ["a.vdf", "b.vdf"] {
                std::fs::write(dir.path().join(account), VDF).unwrap();
            }
            std::fs::write(dir.path().join("record.toml"), "\"Other.exe\" = \"kept\"\n").unwrap();
            Self {
                dir,
                open: Cell::new(false),
                refuse: Cell::new(0),
                writes: Cell::new(0),
                opens: Cell::new(false),
                written: RefCell::default(),
            }
        }

        fn at(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn change(&self) -> LauncherChange {
            LauncherChange {
                own: vec![
                    OwnFile::changed(self.at("record.toml"), |r: &mut Record| {
                        r.insert("Hades.exe".into(), "mangohud".into());
                    })
                    .unwrap(),
                ],
                steam: ["a.vdf", "b.vdf"]
                    .map(|account| crate::steam::Change {
                        config: self.at(account),
                        app: "10".into(),
                        before: String::new(),
                        after: "mangohud %command%".into(),
                    })
                    .into(),
                heroic: vec![HeroicFile {
                    launcher: Launcher::Heroic { flatpak: false },
                    file: self.at("game.json"),
                    before: None,
                    after: "{}".into(),
                    app: "hades".into(),
                    written: Written::default(),
                }],
            }
        }

        fn with<R>(&self, f: impl FnOnce(&Path, &Launchers) -> R) -> R {
            let may = |file: &Path| {
                self.writes.set(self.writes.get() + 1);
                if self.writes.get() == self.refuse.get() {
                    self.open.set(self.opens.get());
                    anyhow::bail!("refused");
                }
                anyhow::ensure!(!self.open.get(), "open");
                self.written.borrow_mut().push(file.to_path_buf());
                Ok(())
            };
            f(
                &self.at("note.toml"),
                &Launchers {
                    open: &|_| self.open.get(),
                    steam: &|config, app, value| {
                        may(config)?;
                        crate::steam::write_launch_options(config, app, value)
                    },
                    heroic: &|file, text| {
                        may(file)?;
                        Ok(std::fs::write(file, text)?)
                    },
                },
            )
        }

        /// Each launcher file's text for the game, then the record.
        fn state(&self) -> (Vec<String>, Record) {
            let mut there: Vec<String> = ["a.vdf", "b.vdf"]
                .iter()
                .map(|a| crate::steam::launch_options(&self.at(a), "10").unwrap_or_default())
                .collect();
            there.push(std::fs::read_to_string(self.at("game.json")).unwrap_or_default());
            let record = std::fs::read_to_string(self.at("record.toml")).unwrap();
            (there, toml::from_str(&record).unwrap())
        }

        fn assert_untouched(&self) {
            let (there, record) = self.state();
            assert_eq!(there, ["", "", ""]);
            assert_eq!(record, Record::from([("Other.exe".into(), "kept".into())]));
            assert!(!self.at("note.toml").exists());
        }
    }

    #[test]
    fn a_change_is_made_whole() {
        let games = Games::new();
        games
            .with(|note, launchers| make(note, games.change(), launchers))
            .unwrap();
        let (there, record) = games.state();
        assert_eq!(there, ["mangohud %command%", "mangohud %command%", "{}"]);
        assert_eq!(record.len(), 2);
        assert!(!games.at("note.toml").exists());
    }

    #[test]
    fn a_refused_write_leaves_everything_as_it_was() {
        for refuse in 1..=3 {
            let games = Games::new();
            games.refuse.set(refuse);
            games
                .with(|note, launchers| make(note, games.change(), launchers))
                .unwrap_err();
            games.assert_untouched();
        }
    }

    /// Guards: recovery: a program that ends at any write.
    #[test]
    fn an_interrupted_change_is_taken_back() {
        for reached in 0..=4 {
            let games = Games::new();
            let change = games.change();
            games.with(|note, launchers| {
                crate::mangohud::write_record(note, &change).unwrap();
                if reached > 0 {
                    change.own[0].write().unwrap();
                }
                for c in change.steam.iter().take(reached.max(1) - 1) {
                    (launchers.steam)(&c.config, &c.app, &c.after).unwrap();
                }
                if reached == 4 {
                    (launchers.heroic)(&change.heroic[0].file, &change.heroic[0].after).unwrap();
                }
                assert_eq!(take_back_noted(note, launchers).unwrap(), None);
            });
            games.assert_untouched();
        }
    }

    #[test]
    fn a_damaged_note_blocks_nothing() {
        let games = Games::new();
        let change = games.change();
        games.with(|note, launchers| {
            std::fs::write(note, "steam = [").unwrap();
            assert_eq!(take_back_noted(note, launchers).unwrap(), None);
            let kept = std::fs::read_to_string(format!("{}.unusable", note.display()));
            assert_eq!(kept.unwrap(), "steam = [");
            make(note, change, launchers).unwrap();
        });
    }

    #[test]
    fn a_launcher_opened_meanwhile_keeps_the_note() {
        let games = Games::new();
        games.refuse.set(2);
        games.opens.set(true);
        games.with(|note, launchers| {
            make(note, games.change(), launchers).unwrap_err();
            let (there, record) = games.state();
            assert_eq!(there[0], "mangohud %command%");
            assert!(record.contains_key("Hades.exe"), "its record stays with it");
            assert_eq!(
                take_back_noted(note, launchers).unwrap(),
                Some(Launcher::Steam)
            );
            games.open.set(false);
            assert_eq!(take_back_noted(note, launchers).unwrap(), None);
        });
        games.assert_untouched();
    }

    #[test]
    fn what_was_saved_meanwhile_stays() {
        let games = Games::new();
        let change = games.change();
        change.own[0].write().unwrap();
        let mut record = games.state().1;
        record.insert("Third.exe".into(), "since".into());
        std::fs::write(games.at("record.toml"), toml::to_string(&record).unwrap()).unwrap();
        games.with(|_, launchers| change.take_back(launchers).unwrap());
        let (_, record) = games.state();
        assert_eq!(
            record.keys().collect::<Vec<_>>(),
            ["Other.exe", "Third.exe"]
        );
    }

    #[test]
    fn options_edited_since_keep_the_edit() {
        let games = Games::new();
        let change = games.change();
        change.own[0].write().unwrap();
        let edited = "mangohud %command% -novid";
        crate::steam::write_launch_options(&games.at("a.vdf"), "10", edited).unwrap();
        games.with(|_, launchers| change.take_back(launchers).unwrap());
        let (there, record) = games.state();
        assert_eq!(there[0], "-novid");
        assert!(!record.contains_key("Hades.exe"));
    }

    #[test]
    fn an_undone_change_leaves_only_the_edit() {
        const PUT_IN: (&str, &str) = (
            "PROTON_LOG=1 mangohud %command%",
            "PROTON_LOG=1 gamescope -f -- mangohud %command%",
        );
        const TAKEN_OUT: (&str, &str) = ("DXVK_HUD=0 mangohud %command%", "");
        for ((before, after), now, back) in [
            (PUT_IN, PUT_IN.1, PUT_IN.0),
            (PUT_IN, PUT_IN.0, PUT_IN.0),
            (
                PUT_IN,
                "PROTON_LOG=1 gamescope -f -- mangohud %command% -novid",
                "PROTON_LOG=1 mangohud %command% -novid",
            ),
            (
                PUT_IN,
                "mangohud %command% -novid",
                "mangohud %command% -novid",
            ),
            (PUT_IN, "", ""),
            (TAKEN_OUT, "", "DXVK_HUD=0 mangohud %command%"),
            (TAKEN_OUT, "-novid", "DXVK_HUD=0 mangohud %command% -novid"),
            (
                TAKEN_OUT,
                "DXVK_HUD=0 mangohud %command% -novid",
                "DXVK_HUD=0 mangohud %command% -novid",
            ),
            (
                ("", "mangohud %command%"),
                "gamemoderun mangohud %command%",
                "gamemoderun %command%",
            ),
            (("", "mangohud %command%"), "-novid", "-novid"),
            (
                (
                    "gamescope -f -- %command%",
                    "gamescope -W 1280 -- %command%",
                ),
                "A=1 gamescope -W 1280 -- %command%",
                "A=1 gamescope -f -- %command%",
            ),
        ] {
            assert_eq!(options_without(now, before, after), back, "{now:?}");
        }
    }

    #[test]
    fn heroic_settings_changed_since_keep_the_change() {
        let wanted = crate::heroic_launch::Wanted {
            show_mangohud: true,
            env: vec![("ENABLE_VKBASALT".into(), "1".into())],
            ..crate::heroic_launch::Wanted::default()
        };
        let before = "{\n  \"hades\": {\n    \"maxSharpness\": 3\n  }\n}";
        let (after, written) = crate::heroic_launch::transform(
            before,
            "hades",
            &Written::default(),
            &wanted,
            &crate::heroic_launch::Defaults::default(),
        )
        .unwrap();
        let file = HeroicFile {
            launcher: Launcher::Heroic { flatpak: false },
            file: "game.json".into(),
            before: Some(before.into()),
            after: after.clone(),
            app: "hades".into(),
            written,
        };
        let sharper = |text: &str| text.replace(": 3", ": 5");
        assert_eq!(file.without(&after).as_deref(), Some(before));
        assert_eq!(file.without(&sharper(&after)), Some(sharper(before)));
        assert_eq!(file.without(&sharper(before)), Some(sharper(before)));
        assert_eq!(file.without("damaged").as_deref(), Some("damaged"));
    }

    #[test]
    fn a_change_that_changes_nothing_writes_nothing() {
        let games = Games::new();
        let written = std::fs::read_to_string(games.at("record.toml")).unwrap();
        for (file, text) in [("record.toml", written.as_str()), ("none.toml", "")] {
            let own = OwnFile::changed(games.at(file), |_: &mut Record| {}).unwrap();
            assert_eq!(own.after, text);
            assert!(!own.changes());
        }
    }

    #[test]
    fn nothing_changes_without_its_note() {
        let games = Games::new();
        // A folder where the note belongs.
        std::fs::create_dir(games.at("note.toml")).unwrap();
        games
            .with(|note, launchers| make(note, games.change(), launchers))
            .unwrap_err();
        assert_eq!(games.state().0, ["", "", ""]);
        assert!(games.written.borrow().is_empty());
    }
}
