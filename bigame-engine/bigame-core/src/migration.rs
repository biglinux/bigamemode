//! Moving profiles written by older Big Game Mode versions onto the new model.
//!
//! The profiles that ship with falcond (`profiles/`, `profiles/handheld/`,
//! `profiles/htpc/`) belong to the `falcond-profiles` package and are never
//! touched. Only `profiles/user/` is considered, and within it only files an
//! older Big Game Mode demonstrably wrote, recognizable by fields nothing else
//! writes (`cpu_governor`, `enabled`, …).
//!
//! Those profiles have two defects:
//!
//! 1. **Keyed on the game's title**, which falcond can never match, because
//!    falcond matches process names. `Arc Raiders.conf` with `name = "Arc
//!    Raiders"` does nothing; the process is `PioneerGame.exe`.
//! 2. **Fields falcond ignores**, some of them controls that looked like they
//!    worked: a per-game `cpu_governor` that nothing applied, and an `enabled`
//!    flag whose `false` left the profile active in falcond.
//!
//! The plan re-keys what can be resolved to an installed game's real
//! executable, keeping falcond's fields and those Big Game Mode still uses, and
//! reports the rest rather than
//! deleting it. Nothing is changed until [`plan`]'s result is executed, and
//! every file is copied to a backup first.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::games::DetectedGame;
use crate::text::{N_, Text};

/// The fields falcond reads from a profile (2.0.2's, then `dmem_protect`
/// and `disable_split_lock`, which 2.0.8 and later read), without
/// [`SCRIPT_FIELDS`]. Anything else is ignored by falcond, and is dropped on
/// migration.
pub const FALCOND_FIELDS: &[&str] = &[
    "name",
    "performance_mode",
    "scx_sched",
    "scx_sched_props",
    "vcache_mode",
    "idle_inhibit",
    "dmem_protect",
    "disable_split_lock",
];

/// What falcond runs with a game. The helper takes them only as the file it
/// replaces has them, so a profile with one keeps its file name.
pub(crate) const SCRIPT_FIELDS: &[&str] = &["start_script", "stop_script"];

/// Fields only an older Big Game Mode wrote, which nothing applies: their
/// presence identifies a file to migrate. (`gamescope` was a table.)
const DEAD_FIELDS: &[&str] = &["cpu_governor", "scx_custom_flags", "enabled", "gamescope"];

/// Big Game Mode's own per-game settings that the current version still writes
/// and reads; a migration keeps them. A file whose only extra fields are
/// these is a current file, not an old one.
const CURRENT_FIELDS: &[&str] = &[
    "fg_multiplier",
    "fg_flow_scale",
    "fg_perf_mode",
    "fg_quality",
    "fg_dll_path",
    "fg_hdr",
    "fg_present_mode",
    "gamescope_mode",
];

/// What to do with one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Re-key onto the game's real process, keeping only the fields in use.
    Rekey {
        /// The file now.
        file: PathBuf,
        /// Its `name` now (a title).
        from: String,
        /// The process falcond will match.
        to: String,
        /// The profile as it will be written.
        content: String,
    },
    /// Already keyed on a process; only the fields falcond ignores go.
    Clean {
        /// The file.
        file: PathBuf,
        /// Its `name`, kept.
        name: String,
        /// The profile as it will be written.
        content: String,
    },
    /// Not written by Big Game Mode, or already clean: left alone.
    Keep {
        /// The file.
        file: PathBuf,
        /// Why.
        reason: String,
    },
    /// Written by Big Game Mode, but only its owner can say what becomes of
    /// it.
    ByHand {
        /// The file.
        file: PathBuf,
        /// Why, naming the profile.
        why: Text,
    },
    /// Written by Big Game Mode, but no installed game matches its name.
    /// Reported, not deleted: the game may be on a disk that is not mounted.
    Unresolved {
        /// The file.
        file: PathBuf,
        /// Its `name`.
        name: String,
    },
}

/// `key = value` pairs of a profile, in order, comments dropped.
fn fields(content: &str) -> Vec<(String, String)> {
    crate::config::profile_settings(content)
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

/// The profile with only falcond's fields, and `name` set to `name`.
#[must_use]
pub fn falcond_only(content: &str, name: &str) -> String {
    let mut out = format!("name = \"{}\"\n", name.replace('"', ""));
    for (k, v) in fields(content) {
        if k != "name"
            && (FALCOND_FIELDS.contains(&k.as_str()) || CURRENT_FIELDS.contains(&k.as_str()))
        {
            let _ = writeln!(out, "{k} = {v}");
        }
    }
    out
}

/// Whether a name is already a process name rather than a title.
fn looks_like_process(name: &str, installed: &[DetectedGame]) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        || installed
            .iter()
            .any(|g| g.executables.iter().any(|e| e.eq_ignore_ascii_case(name)))
}

/// Decide what to do with one file.
#[must_use]
pub fn plan_file(file: &Path, content: &str, installed: &[DetectedGame]) -> Action {
    let pairs = fields(content);
    let has_old_bigame_fields = pairs.iter().any(|(k, _)| DEAD_FIELDS.contains(&k.as_str()));
    let Some(name) = crate::running::profile_name_field(content) else {
        return Action::Keep {
            file: file.to_path_buf(),
            reason: "has no name field".into(),
        };
    };
    if !has_old_bigame_fields {
        return Action::Keep {
            file: file.to_path_buf(),
            reason: "falcond fields only: nothing to migrate".into(),
        };
    }
    let scripts: Vec<&(String, String)> = pairs
        .iter()
        .filter(|(k, v)| SCRIPT_FIELDS.contains(&k.as_str()) && !v.trim_matches('"').is_empty())
        .collect();
    let process = looks_like_process(&name, installed);
    let kept = if process && stem(file) == name {
        crate::assignments::kept_lines(&name, content)
    } else {
        Vec::new()
    };
    if !scripts.iter().all(|(k, v)| kept.contains(&(k, v))) {
        return Action::ByHand {
            file: file.to_path_buf(),
            why: Text::with(
                N_("%s stays as it is: it runs a script, which Big Game Mode does not save"),
                [name],
            ),
        };
    }
    if process {
        let mut content = falcond_only(content, &name);
        for (k, v) in scripts {
            let _ = writeln!(content, "{k} = {v}");
        }
        return Action::Clean {
            file: file.to_path_buf(),
            content,
            name,
        };
    }
    let game = installed
        .iter()
        .find(|g| g.name.eq_ignore_ascii_case(&name) && g.has_real_executable());
    match game {
        Some(g) => Action::Rekey {
            file: file.to_path_buf(),
            to: g.profile_key().to_owned(),
            content: falcond_only(content, g.profile_key()),
            from: name,
        },
        None => Action::Unresolved {
            file: file.to_path_buf(),
            name,
        },
    }
}

/// Plan the migration of every file in `user_dir`.
#[must_use]
pub fn plan(user_dir: &Path, installed: &[DetectedGame]) -> Vec<Action> {
    let Ok(entries) = std::fs::read_dir(user_dir) else {
        return Vec::new();
    };
    let mut files: Vec<(PathBuf, Vec<u8>)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "conf"))
        .map(|p| {
            let content = std::fs::read(&p).unwrap_or_default();
            (p, content)
        })
        .collect();
    files.sort();
    let planned = files
        .iter()
        .filter_map(|(f, content)| {
            let content = std::str::from_utf8(content).ok()?;
            Some(plan_file(f, content, installed))
        })
        .collect();
    // One that is not text is not Big Game Mode's, and still not written over.
    let present: Vec<(PathBuf, String)> = files
        .into_iter()
        .map(|(f, content)| (f, String::from_utf8_lossy(&content).into_owned()))
        .collect();
    without_collisions(planned, &present)
}

/// `actions` without those that would land on another profile. falcond
/// matches a process to one profile (by name, ignoring case): saving over
/// another file, or two titles onto the same executable, would replace one
/// with the other.
fn without_collisions(actions: Vec<Action>, files: &[(PathBuf, String)]) -> Vec<Action> {
    let mut claimed: Vec<String> = Vec::new();
    actions
        .into_iter()
        .map(|action| {
            let (file, from, to) = match &action {
                Action::Rekey { file, from, to, .. } => (file, from, to),
                Action::Clean { file, name, .. } if stem(file) != *name => (file, name, name),
                _ => return action,
            };
            let taken_by_a_file = files.iter().any(|(other, content)| {
                other != file
                    && (stem(other).eq_ignore_ascii_case(to)
                        || crate::running::profile_name_field(content)
                            .is_some_and(|name| name.eq_ignore_ascii_case(to)))
            });
            if taken_by_a_file || claimed.iter().any(|c| c.eq_ignore_ascii_case(to)) {
                return Action::ByHand {
                    file: file.clone(),
                    why: Text::with(
                        N_("%s stays as it is: another profile already matches %s"),
                        [from, to],
                    ),
                };
            }
            claimed.push(to.clone());
            action
        })
        .collect()
}

fn stem(file: &Path) -> String {
    file.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Copy every profile in `user_dir` into a new timestamped directory under
/// `backup_root`, and return it.
///
/// # Errors
/// Returns an error if anything could not be copied. A migration must not
/// start without a complete backup.
pub fn backup(user_dir: &Path, backup_root: &Path) -> anyhow::Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dest = backup_root.join(format!("profiles-{stamp}"));
    std::fs::create_dir_all(backup_root)?;
    std::fs::create_dir(&dest)?;
    for entry in std::fs::read_dir(user_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "conf") {
            std::fs::copy(&path, dest.join(entry.file_name()))?;
        }
    }
    Ok(dest)
}

/// What [`apply`] did.
#[derive(Debug, Default)]
pub struct Migrated {
    /// One sentence per profile changed, refused or left to its owner.
    pub said: Vec<Text>,
    /// Whether one that should have changed did not, or only in part.
    pub failed: bool,
}

/// Carry out `plan` through the helper, after backing up `user_dir`. A
/// profile refused is left as it was.
///
/// # Errors
/// Returns an error if the backup fails, in which case nothing was changed,
/// or if the helper cannot be used, in which case the backup holds everything
/// as it was.
pub fn apply(plan: &[Action], user_dir: &Path, backup_root: &Path) -> anyhow::Result<Migrated> {
    let dest = backup(user_dir, backup_root)?;
    let proxy = crate::dbus_client::daemon_proxy_blocking()?;
    let mut done = Migrated::default();
    for action in plan {
        let (file, name, content, changed) = match action {
            Action::Rekey {
                file,
                from,
                to,
                content,
            } => (file, to, content, Text::with(N_("%s → %s"), [from, to])),
            Action::Clean {
                file,
                name,
                content,
            } => (
                file,
                name,
                content,
                Text::with(N_("%s: removed fields falcond ignores"), [name]),
            ),
            Action::ByHand { why, .. } => {
                done.said.push(why.clone());
                continue;
            }
            Action::Keep { .. } | Action::Unresolved { .. } => continue,
        };
        // Saved under the process it matches, as the helper requires, and
        // the old file deleted only then: a failure leaves both, not neither.
        let old = stem(file);
        let failure = match proxy.save_profile(name, content) {
            Err(e) => Some((N_("%s could not be fixed: %s"), vec![old], e)),
            Ok(()) if old == *name => None,
            Ok(()) => proxy.delete_profile(&old).err().map(|e| {
                (
                    N_("%s was saved as %s, but the old profile could not be removed: %s"),
                    vec![old, name.clone()],
                    e,
                )
            }),
        };
        match failure {
            None => done.said.push(changed),
            Some((_, _, e)) if crate::dbus_client::helper_failure(&e).is_some() => {
                return Err(e.into());
            }
            Some((said, mut names, e)) => {
                tracing::warn!(profile = %file.display(), error = %e, "profile not migrated");
                names.push(e.to_string());
                done.said.push(Text::with(said, names));
                done.failed = true;
            }
        }
    }
    tracing::info!(backup = %dest.display(), profiles = done.said.len(), "profiles migrated");
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::games::Source;

    fn game(name: &str, exe: &str) -> DetectedGame {
        DetectedGame {
            name: name.into(),
            source: Source::Steam,
            app_id: Some("1".into()),
            install_path: None,
            executables: vec![exe.into()],
            launch_file: None,
            cover: None,
            icon: None,
            launch_command: None,
            launcher: None,
        }
    }

    /// A profile as older Big Game Mode versions wrote it.
    const ARC: &str = "name = \"Arc Raiders\"\nperformance_mode = true\nscx_sched = none\nscx_sched_props = default\nvcache_mode = none\nidle_inhibit = false\ncpu_governor = \"\"\nscx_custom_flags = \"\"\nenabled = true\nfg_multiplier = 1\nfg_flow_scale = 100\nfg_perf_mode = false\n";

    #[test]
    fn a_title_keyed_profile_is_rekeyed_onto_the_real_process() {
        let installed = [game("ARC Raiders", "PioneerGame.exe")];
        let action = plan_file(Path::new("/p/user/Arc Raiders.conf"), ARC, &installed);
        let Action::Rekey { to, content, .. } = action else {
            panic!("expected a rekey, got {action:?}");
        };
        assert_eq!(to, "PioneerGame.exe");
        assert!(content.starts_with("name = \"PioneerGame.exe\"\n"));
        for dropped in ["cpu_governor", "enabled", "scx_custom_flags"] {
            assert!(
                !content.contains(dropped),
                "{dropped} is applied by nothing"
            );
        }
        // The per-game frame generation settings are still Big Game Mode's.
        assert!(content.contains("fg_multiplier = 1"), "{content}");
        assert!(
            content.contains("vcache_mode = none"),
            "an explicit value survives"
        );
    }

    #[test]
    fn a_profile_the_current_version_wrote_is_not_an_old_one() {
        // SOTTR.exe.conf as the profile offer saved it on the lab laptop.
        let current = "name = \"SOTTR.exe\"\nperformance_mode = true\nscx_sched = none\nscx_sched_props = gaming\nvcache_mode = none\nidle_inhibit = true\nfg_multiplier = 3\nfg_flow_scale = 100\ngamescope_mode = \"auto\"\n";
        assert!(matches!(
            plan_file(Path::new("/p/user/SOTTR.exe.conf"), current, &[]),
            Action::Keep { .. }
        ));
    }

    #[test]
    fn falconds_own_and_hand_written_profiles_are_left_alone() {
        let upstream = "name = \"Cyberpunk2077.exe\"\nscx_sched = none\nperformance_mode = true\n";
        assert!(matches!(
            plan_file(Path::new("/p/user/cp.conf"), upstream, &[]),
            Action::Keep { .. }
        ));
    }

    #[test]
    fn a_process_keyed_profile_is_only_cleaned() {
        let content = "name = \"cs2\"\nperformance_mode = true\nenabled = false\n";
        let installed = [game("Counter-Strike 2", "cs2")];
        let Action::Clean { name, content, .. } =
            plan_file(Path::new("/p/u/cs2.conf"), content, &installed)
        else {
            panic!("expected clean");
        };
        assert_eq!(name, "cs2");
        assert_eq!(content, "name = \"cs2\"\nperformance_mode = true\n");
    }

    #[test]
    fn an_unmatched_title_is_reported_not_deleted() {
        let action = plan_file(Path::new("/p/u/x.conf"), ARC, &[]);
        assert!(matches!(action, Action::Unresolved { .. }), "{action:?}");
    }

    #[test]
    fn falconds_newer_fields_survive_a_migration() {
        let content = format!("{ARC}dmem_protect = true\ndisable_split_lock = true\n");
        let installed = [game("ARC Raiders", "PioneerGame.exe")];
        let Action::Rekey { content, .. } =
            plan_file(Path::new("/p/user/Arc Raiders.conf"), &content, &installed)
        else {
            panic!("expected a rekey");
        };
        for kept in ["dmem_protect = true", "disable_split_lock = true"] {
            assert!(content.contains(kept), "{kept} lost: {content}");
        }
    }

    #[test]
    fn a_profile_with_a_script_is_left_to_its_owner() {
        let installed = [game("ARC Raiders", "PioneerGame.exe")];
        let planned = |script: &str| {
            plan_file(
                Path::new("/p/user/Arc Raiders.conf"),
                &format!("{ARC}{script}\n"),
                &installed,
            )
        };
        assert!(matches!(
            planned("stop_script = \"/home/u/stop.sh\""),
            Action::ByHand { .. }
        ));
        let Action::Rekey { content, .. } = planned("start_script = \"\"") else {
            panic!("an empty script is none");
        };
        assert!(!content.contains("start_script"), "{content}");
    }

    #[test]
    fn a_script_stays_in_its_own_file() {
        let content = "name = \"cs2\"\nstart_script = \"/home/u/go.sh\"\nenabled = false\n";
        let installed = [game("Counter-Strike 2", "cs2")];
        let planned = |file: &str| plan_file(Path::new(file), content, &installed);
        let Action::Clean { content, .. } = planned("/p/u/cs2.conf") else {
            panic!("expected clean");
        };
        assert_eq!(
            content,
            "name = \"cs2\"\nstart_script = \"/home/u/go.sh\"\n"
        );
        assert!(matches!(
            planned("/p/u/Counter-Strike.conf"),
            Action::ByHand { .. }
        ));
        // The helper takes no line from a file falcond may read otherwise.
        let with_table = format!("{content}[gamescope]\nenabled = true\n");
        assert!(matches!(
            plan_file(Path::new("/p/u/cs2.conf"), &with_table, &installed),
            Action::ByHand { .. }
        ));
    }

    #[test]
    fn a_profile_that_is_not_text_is_not_written_over() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Arc Raiders.conf"), ARC).unwrap();
        std::fs::write(
            dir.path().join("PioneerGame.exe.conf"),
            b"# caf\xe9\nname = \"PioneerGame.exe\"\n",
        )
        .unwrap();
        let installed = [game("ARC Raiders", "PioneerGame.exe")];
        let actions = plan(dir.path(), &installed);
        assert!(
            matches!(actions[..], [Action::ByHand { .. }]),
            "{actions:?}"
        );
    }

    #[test]
    fn a_clean_under_another_name_never_lands_on_a_profile() {
        let old = "name = \"Game.exe\"\nenabled = true\n";
        let clean = |file: &str, others: &[(&str, &str)]| {
            let read: Vec<(PathBuf, String)> = std::iter::once(&(file, old))
                .chain(others)
                .map(|(f, c)| (PathBuf::from(f), (*c).to_owned()))
                .collect();
            let action = plan_file(Path::new(file), old, &[]);
            without_collisions(vec![action], &read).remove(0)
        };
        let newer = "name = \"Game.exe\"\nperformance_mode = true\n";
        assert!(matches!(
            clean("/p/Old Title.conf", &[("/p/Game.exe.conf", newer)]),
            Action::ByHand { .. }
        ));
        // By the other file's name alone, which is what a save replaces.
        assert!(matches!(
            clean(
                "/p/Old Title.conf",
                &[("/p/Game.exe.conf", "name = \"x\"\n")]
            ),
            Action::ByHand { .. }
        ));
        assert!(matches!(
            clean("/p/Old Title.conf", &[]),
            Action::Clean { .. }
        ));
        // In its own file it replaces only itself.
        assert!(matches!(
            clean("/p/Game.exe.conf", &[("/p/copy.conf", newer)]),
            Action::Clean { .. }
        ));
    }

    #[test]
    fn a_rekey_never_lands_on_a_profile_already_there() {
        let root = std::env::temp_dir().join(format!(
            "bgm-mig-collide-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Arc Raiders.conf"), ARC).unwrap();
        // The user already has one for the executable, in another case.
        std::fs::write(
            root.join("pioneer.conf"),
            "name = \"pioneergame.exe\"\nperformance_mode = false\n",
        )
        .unwrap();
        let installed = [game("ARC Raiders", "PioneerGame.exe")];
        let actions = plan(&root, &installed);
        assert!(
            !actions.iter().any(|a| matches!(a, Action::Rekey { .. })),
            "{actions:?}"
        );
        // Two titles onto one executable: the first is re-keyed, not both.
        std::fs::remove_file(root.join("pioneer.conf")).unwrap();
        std::fs::write(
            root.join("Arc Raiders 2.conf"),
            ARC.replace("Arc Raiders", "ARC Raiders"),
        )
        .unwrap();
        let actions = plan(&root, &installed);
        let rekeys = actions
            .iter()
            .filter(|a| matches!(a, Action::Rekey { .. }))
            .count();
        assert_eq!(rekeys, 1, "{actions:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_backup_holds_every_file() {
        let root = std::env::temp_dir().join(format!("bgm-mig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let user = root.join("user");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("Arc Raiders.conf"), ARC).unwrap();
        std::fs::write(user.join("notes.txt"), "x").unwrap();
        let dest = backup(&user, &root.join("backup")).unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("Arc Raiders.conf")).unwrap(),
            ARC
        );
        assert!(!dest.join("notes.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
