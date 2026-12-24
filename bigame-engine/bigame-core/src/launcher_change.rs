//! One change to what Steam or Heroic keeps for a game, made together with
//! Big Game Mode's own record and settings of it, or not at all.
//!
//! What is about to change is noted first, then Big Game Mode's own files are
//! written, then the launcher's. A change that fails is taken back at once. One
//! the program did not live to finish, or that could not be taken back because
//! its launcher had been opened, is taken back from the note before the next
//! change ([`Turn::begin`]) and when the program starts ([`take_back_unfinished`]).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::launchers::Launcher;

/// Held from reading what a change starts from until it is made.
static CHANGING: Mutex<()> = Mutex::new(());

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
    pub(crate) fn changed<T: Serialize + serde::de::DeserializeOwned + Default>(
        file: PathBuf,
        change: impl FnOnce(&mut T),
    ) -> Result<Self> {
        let before = read(&file)?;
        let mut value: T = match &before {
            Some(text) => {
                toml::from_str(text).with_context(|| format!("parse {}", file.display()))?
            }
            None => T::default(),
        };
        change(&mut value);
        Ok(Self {
            after: toml::to_string_pretty(&value)?,
            before,
            file,
        })
    }

    fn changes(&self) -> bool {
        table(self.before.as_deref()).ok() != table(Some(&self.after)).ok()
    }

    fn write(&self) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        crate::mangohud::replace_file(&self.file, self.after.as_bytes())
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
        crate::mangohud::replace_file(&self.file, toml::to_string_pretty(&now)?.as_bytes())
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
    /// first. One changed again since it was written stays, and so does Big
    /// Game Mode's record, since its words may still be there. Returns the
    /// launcher that is open and has to be closed for it.
    fn take_back(&self, launchers: &Launchers) -> Result<Option<Launcher>> {
        let mut changed_since = false;
        for c in &self.steam {
            match crate::steam::launch_options(&c.config, &c.app) {
                Some(now) if now == c.after => {
                    if (launchers.open)(Launcher::Steam) {
                        return Ok(Some(Launcher::Steam));
                    }
                    (launchers.steam)(&c.config, &c.app, &c.before)?;
                }
                Some(now) => changed_since |= now != c.before,
                None => {}
            }
        }
        for h in &self.heroic {
            match (read(&h.file)?, &h.before) {
                (Some(now), before) if now == h.after => {
                    if (launchers.open)(h.launcher) {
                        return Ok(Some(h.launcher));
                    }
                    match before {
                        Some(text) => (launchers.heroic)(&h.file, text)?,
                        None => std::fs::remove_file(&h.file)
                            .with_context(|| format!("remove {}", h.file.display()))?,
                    }
                }
                (Some(now), before) => changed_since |= Some(&now) != before.as_ref(),
                (None, _) => {}
            }
        }
        if changed_since {
            tracing::warn!(target: "launch",
                "a game's settings changed since a change that did not finish; its record is kept");
            return Ok(None);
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
    /// Returns an error when an unfinished change cannot be read or taken
    /// back; it is then still noted.
    pub(crate) fn begin(launcher: For) -> Result<Begun> {
        let alone = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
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
    let Some(text) = read(note)? else {
        return Ok(None);
    };
    let change: LauncherChange =
        toml::from_str(&text).with_context(|| format!("parse {}", note.display()))?;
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
    fn options_edited_since_keep_their_record() {
        let games = Games::new();
        let change = games.change();
        change.own[0].write().unwrap();
        let edited = "mangohud %command% -novid";
        crate::steam::write_launch_options(&games.at("a.vdf"), "10", edited).unwrap();
        games.with(|_, launchers| change.take_back(launchers).unwrap());
        let (there, record) = games.state();
        assert_eq!(there[0], edited);
        assert!(record.contains_key("Hades.exe"));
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
