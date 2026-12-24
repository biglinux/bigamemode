//! Whether AI Graphics is actually working in a running game — from what the
//! game has loaded and what `OptiScaler` wrote, never from what was saved.
//!
//! "Active" is claimed only when `OptiScaler`'s own log, written since this
//! game process started, says it created an upscaler. A configuration that
//! was saved but never loaded is "Configured"; a DLL that is loaded but has
//! not been asked to upscale (the game's upscaler is off) is "Loaded".

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;

use super::manifest::Manifest;
use super::optiscaler::{LogFindings, read_log};
use super::transaction::{FileState, verify};

/// How long a game may run before a missing DLL counts as "not detected".
pub const GRACE: Duration = Duration::from_secs(45);

/// What AI Graphics is doing for a game right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum Status {
    /// Big Game Mode has placed nothing in this game.
    NotInstalled,
    /// Installed and intact; the game is not running.
    Configured,
    /// Installed, but files are missing or were changed since (a game update,
    /// another tool) — Repair can put missing ones back.
    FilesChanged {
        /// Files that are not as placed.
        files: Vec<PathBuf>,
    },
    /// The game has just started; `OptiScaler` has not reported yet.
    Starting,
    /// Loaded into the game, but no upscaler created yet: the game's own
    /// upscaler (the input) is off in its menu.
    Loaded {
        /// `OptiScaler` version from its log.
        version: Option<String>,
    },
    /// Running and upscaling.
    Active {
        /// The backend it created (`fsr31`, `xess`, …).
        upscaler: String,
        /// `OptiScaler` version.
        version: Option<String>,
        /// The FSR 4 decision line, when `OptiScaler` logged one.
        fsr4: Option<String>,
        /// `Some(3)` when the log proves an FSR backend runs FSR 3.1 (it
        /// never proves FSR 4 — see [`LogFindings::fsr_generation`]).
        fsr_generation: Option<u8>,
        /// Whether its frame generation runs, when the log says
        /// ([`LogFindings::frame_generation`]).
        frame_generation: Option<bool>,
    },
    /// The game has been running for a while and the DLL is not in it.
    NotDetected,
    /// `OptiScaler` loaded and reported a failure.
    Failed {
        /// Its error lines.
        errors: Vec<String>,
    },
    /// The files were put back; a setting of the game's own that Apply
    /// changed could not be yet (its Wine prefix was in use). Restore tries
    /// again.
    SettingsLeft,
    /// Big Game Mode installed into another folder than the game's: the game
    /// was moved since (and the files did not move with it), or the record
    /// is not this game's. Nothing is changed until that is settled.
    Moved {
        /// The folder the record names.
        installed_in: PathBuf,
    },
    /// The record of what was installed cannot be read (damaged, or written
    /// by a newer Big Game Mode). Apply is refused: it would take the
    /// game's files for originals.
    Unreadable {
        /// Why.
        error: super::text::Text,
    },
}

/// What the game's own graphics path is doing, read from the running game.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NativeRuntime {
    /// Whether the running game has AMD's FSR 4 provider (`amdxcffx64.dll`)
    /// mapped: `Some(true)` with the game's FSR path upgraded, `Some(false)`
    /// when the game runs without it, `None` when the game is not running.
    pub fsr4_provider_loaded: Option<bool>,
    /// Whether the running game's environment carries `FSR4_UPGRADE=1` (or
    /// GE-Proton's `PROTON_FSR4_UPGRADE`); `None` when not running.
    pub fsr4_upgrade_env: Option<bool>,
}

/// [`NativeRuntime`] from a running game's mapped files.
#[must_use]
pub fn native_runtime(maps: Option<&str>) -> NativeRuntime {
    NativeRuntime {
        fsr4_provider_loaded: maps.map(|m| {
            mapped_paths(m).iter().any(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("amdxcffx64.dll"))
            })
        }),
        fsr4_upgrade_env: None,
    }
}

/// Paths of the files a process has mapped, from `/proc/<pid>/maps` text.
///
/// The path is everything after the fifth field: game folders often have
/// spaces in their names (`Shadow of the Tomb Raider/dxgi.dll`), so the line
/// cannot simply be split on whitespace.
#[must_use]
pub fn mapped_paths(maps: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = maps
        .lines()
        .filter_map(|line| {
            let mut rest = line;
            for _ in 0..5 {
                let t = rest.trim_start();
                let end = t.find(char::is_whitespace)?;
                rest = &t[end..];
            }
            let p = rest.trim();
            p.starts_with('/').then(|| PathBuf::from(p))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Whether the process `pid` has `wanted` mapped: a file, or any file in a
/// folder.
#[must_use]
pub fn has_mapped(pid: u32, wanted: &Path) -> bool {
    process_has_mapped(&Path::new("/proc").join(pid.to_string()), wanted)
}

/// [`has_mapped`] for the process whose `/proc` folder is `process`.
///
/// The kernel names a mapped file by its real path as the process sees it. In
/// a sandbox (Flatpak, Steam's runtime) that can be another path than here,
/// so a path that ends in the same name is looked up from inside and compared
/// by what it is.
pub(super) fn process_has_mapped(process: &Path, wanted: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(wanted) = std::fs::canonicalize(wanted) else {
        return false;
    };
    let Ok(maps) = std::fs::read_to_string(process.join("maps")) else {
        return false;
    };
    let mapped = mapped_paths(&maps);
    if mapped.iter().any(|m| m.starts_with(&wanted)) {
        return true;
    }
    let Ok(identity) = std::fs::metadata(&wanted).map(|m| (m.dev(), m.ino())) else {
        return false;
    };
    let named_alike: std::collections::BTreeSet<&Path> = mapped
        .iter()
        .flat_map(|m| m.ancestors())
        .filter(|a| a.file_name().is_some() && a.file_name() == wanted.file_name())
        .collect();
    named_alike
        .into_iter()
        .any(|a| super::ingame::seen_from(&process.join("root"), a) == Some(identity))
}

/// The status for a game.
///
/// `running` is the game's pid, the install folder's executable directory
/// (absolute) and how long the process has been running. `mapped` is
/// [`has_mapped`]; `log` reads `OptiScaler.log` if it was written after the
/// process started. Both are passed in so the logic can be tested without a
/// game.
#[must_use]
pub fn status(
    manifest: Option<&Manifest>,
    running: Option<(u32, &Path, Duration)>,
    mapped: &dyn Fn(u32, &Path) -> bool,
    log: &dyn Fn(&Path, Duration) -> Option<String>,
) -> Status {
    let Some(m) = manifest else {
        return Status::NotInstalled;
    };
    if m.settings_only() {
        return Status::SettingsLeft;
    }
    // A config its owner rewrote is not a fault: OptiScaler saves its ini on
    // every start. Only a missing file or a replaced binary is.
    let changed: Vec<PathBuf> = verify(m)
        .into_iter()
        .filter(|(_, s)| !matches!(s, FileState::Intact | FileState::Edited))
        .map(|(p, _)| p)
        .collect();
    let Some((pid, exe_dir, age)) = running else {
        return if changed.is_empty() {
            Status::Configured
        } else {
            Status::FilesChanged { files: changed }
        };
    };
    let proxy = m
        .entries
        .iter()
        .find(|e| {
            e.kind == super::manifest::FileKind::Binary && {
                let name = e
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase());
                name.is_some_and(|n| super::scan::PROXY_SLOTS.contains(&n.as_str()))
            }
        })
        .map(|e| m.install_root.join(&e.path));
    let loaded = proxy.is_some_and(|p| mapped(pid, &p));
    let findings: Option<LogFindings> = log(exe_dir, age).map(|t| read_log(&t));
    if let Some(f) = &findings {
        if !f.errors.is_empty() {
            return Status::Failed {
                errors: f.errors.clone(),
            };
        }
        if let Some(up) = f.current_upscaler() {
            return Status::Active {
                upscaler: up.to_owned(),
                version: f.version.clone(),
                fsr4: f.fsr4.clone(),
                fsr_generation: f.fsr_generation(),
                frame_generation: f.frame_generation,
            };
        }
    }
    if loaded || findings.as_ref().is_some_and(|f| f.version.is_some()) {
        return Status::Loaded {
            version: findings.and_then(|f| f.version),
        };
    }
    if age < GRACE {
        Status::Starting
    } else {
        Status::NotDetected
    }
}

/// Read `OptiScaler.log` in `exe_dir` ([`written_since`]).
#[must_use]
pub fn fresh_log(exe_dir: &Path, age: Duration) -> Option<String> {
    written_since(&exe_dir.join("OptiScaler.log"), age)
}

/// The two [`ends`] of the log at `path`, if it was written after a process
/// that has been running for `age` started: an older one describes another
/// run.
pub(super) fn written_since(path: &Path, age: Duration) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let started = SystemTime::now().checked_sub(age)?;
    // A little slack: the log's first line can be written in the same second.
    if modified + Duration::from_secs(2) < started {
        return None;
    }
    // The log can grow large at trace level: its start says what was loaded,
    // its end what is happening now.
    ends(path, 1 << 20)
}

/// The first and the last `limit` bytes of the file at `path`, as text, or
/// all of a file no longer than both: a character cut in two is replaced,
/// not an error.
fn ends(path: &Path, limit: u64) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut bytes = Vec::new();
    if len > 2 * limit {
        file.by_ref().take(limit).read_to_end(&mut bytes).ok()?;
        bytes.push(b'\n');
        file.seek(SeekFrom::Start(len - limit)).ok()?;
    }
    file.take(2 * limit).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// How long `pid` has been running, from `/proc`.
#[must_use]
pub fn process_age(pid: u32) -> Option<Duration> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 22 (starttime) counts after the command name, which is in
    // parentheses and may contain spaces.
    let after = &stat[stat.rfind(')')? + 2..];
    let start_ticks: u64 = after.split_whitespace().nth(19)?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()?
        .max(1);
    let uptime: f64 = std::fs::read_to_string("/proc/uptime")
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "clock ticks since boot are far below 2^53"
    )]
    let started = start_ticks as f64 / hz as f64;
    Some(Duration::from_secs_f64((uptime - started).max(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ends_of_a_long_log_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("OptiScaler.log");
        let log = "started ".to_owned() + &"é".repeat(10) + "the end";
        std::fs::write(&path, &log).unwrap();
        // Cut inside a two-byte character: replaced, the rest kept.
        assert_eq!(ends(&path, 8).unwrap(), "started \n\u{fffd}the end");
        assert_eq!(ends(&path, 18).unwrap(), log);
    }
    use crate::graphics::manifest::{Entry, FileKind, SCHEMA, Source, State, sha256_bytes};

    fn installed(root: &Path) -> Manifest {
        std::fs::write(root.join("dxgi.dll"), b"ours").unwrap();
        Manifest {
            schema: SCHEMA,
            game_key: "k".into(),
            process: None,
            title: None,
            install_root: root.to_path_buf(),
            source: Source::default(),
            started_at: 0,
            state: State::Installed,
            entries: vec![Entry {
                path: "dxgi.dll".into(),
                sha256: sha256_bytes(b"ours"),
                kind: FileKind::Binary,
                replaced: None,
            }],
            created_dirs: vec![],
            generated: vec![],
            previous: None,
            managed: true,
            settings: Vec::new(),
        }
    }

    const NO_MAPS: &dyn Fn(u32, &Path) -> bool = &|_, _| false;
    const NO_LOG: &dyn Fn(&Path, Duration) -> Option<String> = &|_, _| None;

    #[test]
    fn maps_paths_with_spaces_are_read_whole() {
        let maps = "7f00-7f10 r--p 00000000 08:01 1234   /games/Shadow of the Tomb Raider/dxgi.dll\n\
                    7f10-7f20 r-xp 00001000 08:01 1234   /games/Shadow of the Tomb Raider/dxgi.dll\n\
                    7f20-7f30 rw-p 00000000 00:00 0 \n\
                    7f30-7f40 r--p 00000000 00:00 0      [heap]\n";
        assert_eq!(
            mapped_paths(maps),
            [PathBuf::from("/games/Shadow of the Tomb Raider/dxgi.dll")]
        );
    }

    #[test]
    fn not_running_is_configured_or_files_changed() {
        let dir = tempfile::tempdir().unwrap();
        let m = installed(dir.path());
        assert_eq!(status(None, None, NO_MAPS, NO_LOG), Status::NotInstalled);
        assert_eq!(status(Some(&m), None, NO_MAPS, NO_LOG), Status::Configured);
        std::fs::remove_file(dir.path().join("dxgi.dll")).unwrap();
        assert_eq!(
            status(Some(&m), None, NO_MAPS, NO_LOG),
            Status::FilesChanged {
                files: vec!["dxgi.dll".into()]
            }
        );
    }

    #[test]
    fn an_ini_optiscaler_rewrote_is_not_a_changed_file() {
        use crate::graphics::transaction::{Game, PlannedFile, apply};
        let dir = tempfile::tempdir().unwrap();
        let (state, game) = (dir.path().join("state"), dir.path().join("game"));
        std::fs::create_dir_all(&game).unwrap();
        let ini = dir.path().join("OptiScaler.ini");
        std::fs::write(&ini, "[Upscalers]\nDx12Upscaler=fsr31\n").unwrap();
        let dxgi = dir.path().join("dxgi");
        std::fs::write(&dxgi, b"optiscaler").unwrap();
        let m = apply(
            &state,
            &Game {
                key: "steam-1",
                root: &game,
                process: Some("Game.exe"),
                title: None,
            },
            crate::graphics::manifest::Source::default(),
            &[
                PlannedFile {
                    path: "OptiScaler.ini".into(),
                    source: ini,
                    kind: crate::graphics::manifest::FileKind::Config,
                },
                PlannedFile {
                    path: "dxgi.dll".into(),
                    source: dxgi,
                    kind: crate::graphics::manifest::FileKind::Binary,
                },
            ],
            &[],
        )
        .unwrap();
        // What OptiScaler writes on its first start: the same settings in
        // its own layout.
        std::fs::write(
            game.join("OptiScaler.ini"),
            "[Upscalers]\nDx12Upscaler = fsr31\n",
        )
        .unwrap();
        assert_eq!(status(Some(&m), None, NO_MAPS, NO_LOG), Status::Configured);
        // A replaced binary still is.
        std::fs::write(game.join("dxgi.dll"), b"another tool").unwrap();
        assert_eq!(
            status(Some(&m), None, NO_MAPS, NO_LOG),
            Status::FilesChanged {
                files: vec!["dxgi.dll".into()]
            }
        );
    }

    #[test]
    fn active_needs_the_log_to_say_an_upscaler_was_created() {
        let dir = tempfile::tempdir().unwrap();
        let m = installed(dir.path());
        let exe = dir.path().to_path_buf();
        let dll = dir.path().join("dxgi.dll");
        let maps = move |_: u32, file: &Path| file == dll;
        let loaded_only =
            |_: &Path, _| Some("[1] [W] OptiScaler v0.9.4-final (x) loaded\n".to_owned());
        assert_eq!(
            status(
                Some(&m),
                Some((1, &exe, Duration::from_secs(90))),
                &maps,
                &loaded_only
            ),
            Status::Loaded {
                version: Some("0.9.4-final".into())
            }
        );
        let working = |_: &Path, _| {
            Some("[1] [W] OptiScaler v0.9.4-final (x) loaded\n[2] [I] f RDNA4: true, RDNA3: false, Fsr4Update: true\n[3] [I] f Creating new fsr31 upscaler\n".to_owned())
        };
        let Status::Active { upscaler, fsr4, .. } = status(
            Some(&m),
            Some((1, &exe, Duration::from_secs(90))),
            &maps,
            &working,
        ) else {
            panic!()
        };
        assert_eq!(upscaler, "fsr31");
        assert!(fsr4.unwrap().contains("Fsr4Update: true"));
    }

    #[test]
    fn a_mapped_file_is_known_through_links_and_sandboxes() {
        let dir = tempfile::tempdir().unwrap();
        let games = dir.path().canonicalize().unwrap().join("games");
        for game in ["Game", "other/Game"] {
            std::fs::create_dir_all(games.join(game)).unwrap();
            std::fs::write(games.join(game).join("dxgi.dll"), b"x").unwrap();
        }
        // The library as `~/.steam/steam` reaches it.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&games, &link).unwrap();
        // One process sees the files as they are here, the other with the
        // library as its root.
        for (root, shown) in [
            (Path::new("/"), games.display().to_string()),
            (games.as_path(), String::new()),
        ] {
            let process = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(root, process.path().join("root")).unwrap();
            let mapping = format!("7f00-7f10 r-xp 0 08:01 1 {shown}/Game/dxgi.dll\n");
            std::fs::write(process.path().join("maps"), mapping).unwrap();
            for (wanted, has) in [
                ("Game", true),
                ("Game/dxgi.dll", true),
                ("other/Game", false),
                ("other/Game/dxgi.dll", false),
                ("gone/Game", false),
            ] {
                assert_eq!(
                    process_has_mapped(process.path(), &link.join(wanted)),
                    has,
                    "{wanted} from {}",
                    root.display()
                );
            }
        }
    }

    #[test]
    fn a_failure_line_wins_and_absence_after_the_grace_period_is_not_detected() {
        let dir = tempfile::tempdir().unwrap();
        let m = installed(dir.path());
        let exe = dir.path().to_path_buf();
        let failed = |_: &Path, _| {
            Some("[1] [E] f can't load amd_fidelityfx_dx12.dll methods!\n[2] [I] f Creating new fsr31 upscaler\n".to_owned())
        };
        assert!(matches!(
            status(
                Some(&m),
                Some((1, &exe, Duration::from_secs(90))),
                NO_MAPS,
                &failed
            ),
            Status::Failed { .. }
        ));
        assert_eq!(
            status(
                Some(&m),
                Some((1, &exe, Duration::from_secs(5))),
                NO_MAPS,
                NO_LOG
            ),
            Status::Starting
        );
        assert_eq!(
            status(
                Some(&m),
                Some((1, &exe, Duration::from_secs(90))),
                NO_MAPS,
                NO_LOG
            ),
            Status::NotDetected
        );
    }

    #[test]
    fn a_log_from_an_earlier_run_is_not_read_as_this_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("OptiScaler.log"), "old").unwrap();
        // A process that started "now" has not written this log.
        let t = std::fs::File::options()
            .write(true)
            .open(dir.path().join("OptiScaler.log"))
            .unwrap();
        t.set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        assert_eq!(fresh_log(dir.path(), Duration::from_secs(10)), None);
        assert_eq!(
            fresh_log(dir.path(), Duration::from_secs(7200)).as_deref(),
            Some("old")
        );
    }

    #[test]
    fn this_process_has_an_age() {
        let age = process_age(std::process::id()).unwrap();
        assert!(age < Duration::from_secs(24 * 3600));
    }
}
