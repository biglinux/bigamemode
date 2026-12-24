//! The user profile directory of the falcond installed.
//!
//! Each falcond build reads one directory ([`profiles::user_dir`]), so an
//! update to another build can leave the profiles saved until then in one
//! nothing reads. They are moved to the one it reads.

use std::collections::HashSet;
use std::path::Path;

use bigame_core::falcond_compat::{BINARY, Build};
use bigame_core::profiles;
use tracing::{info, warn};

use crate::validate;

/// The most a profile file may hold to be read; the helper writes less.
const MAX_PROFILE_BYTES: u64 = 64 * 1024;

/// Create the directory the installed falcond reads, which it watches only
/// if it exists when it starts, and move there the profiles it does not
/// read. Returns whether any moved.
pub fn settle() -> bool {
    if Build::of(Path::new(BINARY)).is_none() {
        return false;
    }
    let dir = profiles::user_dir();
    if let Err(e) = std::fs::create_dir_all(dir) {
        warn!(dir = %dir.display(), error = %e, "falcond's user profile directory could not be created");
        return false;
    }
    let unread = profiles::unread();
    if unread.is_empty() {
        return false;
    }
    let root_names = validate::root_process_names(Path::new("/proc"));
    let mut moved = false;
    for file in unread {
        match move_profile(&file, dir, &root_names) {
            Ok(()) => {
                info!(from = %file.display(), to = %dir.display(), "profile moved to where falcond reads it");
                moved = true;
            }
            Err(e) => {
                warn!(file = %file.display(), reason = %e, "falcond does not read this profile");
            }
        }
    }
    moved
}

/// The content of a profile's `file`, through no link.
fn read(file: &Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(file).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_PROFILE_BYTES {
        return Err("it is not a profile file".into());
    }
    std::fs::read_to_string(file).map_err(|e| e.to_string())
}

/// Validate `payload` to be saved as `name`'s profile in `dir`. The file it
/// replaces there, when it can be read, may lend it settings
/// ([`validate::profile_over`]).
///
/// # Errors
/// Returns an error saying what in `payload` is refused.
pub fn may_save(name: &str, payload: &str, dir: &Path) -> Result<(), String> {
    let replaced = read(&dir.join(format!("{name}.conf"))).unwrap_or_default();
    validate::profile_over(name, payload, &replaced)
}

/// The name and content of `file`, if nothing but Big Game Mode's own settings
/// is in it: what becomes of a profile that runs scripts as root is the
/// administrator's decision.
fn read_saved(file: &Path) -> Result<(&str, String), String> {
    let name = file
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("its name is not text")?;
    validate::profile_name(name)?;
    let content = read(file)?;
    validate::profile_payload(&content)?;
    validate::profile_name_matches(name, &content)?;
    Ok((name, content))
}

/// Move `file` into `dir`, if it is a [saved](read_saved) one. One already
/// there stays.
fn move_profile(file: &Path, dir: &Path, root_names: &HashSet<String>) -> Result<(), String> {
    let (name, content) = read_saved(file)?;
    validate::not_a_root_process(name, root_names)?;
    let target = dir.join(format!("{name}.conf"));
    if target.symlink_metadata().is_ok() {
        return Err(format!("{} is already there", target.display()));
    }
    crate::write_atomic(&target, content.as_bytes(), 0o644).map_err(|e| format!("{e:#}"))?;
    // The only copy from here on: it has to be on the disk first.
    for written in [&target, dir] {
        std::fs::File::open(written)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())?;
    }
    std::fs::remove_file(file).map_err(|e| e.to_string())
}

/// Delete `name`'s profile from `read`, the directory falcond reads, and from
/// the others in `dirs` when it is one [`settle`] would move back. Returns
/// whether there was one.
pub fn delete(name: &str, read: &Path, dirs: &[&Path]) -> std::io::Result<bool> {
    let mut found = false;
    for dir in dirs {
        let file = dir.join(format!("{name}.conf"));
        if *dir != read && read_saved(&file).is_err() {
            continue;
        }
        match std::fs::remove_file(file) {
            Ok(()) => found = true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_repeats_a_script_only_over_a_file_that_has_it() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let hooked = |name: &str| format!("name = \"{name}\"\nstart_script = \"/opt/x\"\n");
        std::fs::write(dir.join("Game.exe.conf"), hooked("Game.exe")).unwrap();
        assert_eq!(may_save("Game.exe", &hooked("Game.exe"), dir), Ok(()));
        assert!(may_save("Game.exe", &hooked("Else.exe"), dir).is_err());

        std::fs::write(dir.join("elsewhere"), hooked("Link.exe")).unwrap();
        std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join("Link.exe.conf")).unwrap();
        let mut large = hooked("Large.exe");
        large.push_str(&"#".repeat(64 * 1024));
        std::fs::write(dir.join("Large.exe.conf"), large).unwrap();
        for name in ["New.exe", "Link.exe", "Large.exe"] {
            assert!(may_save(name, &hooked(name), dir).is_err(), "{name}");
            let plain = format!("name = \"{name}\"\n");
            assert_eq!(may_save(name, &plain, dir), Ok(()));
        }
    }

    #[test]
    fn a_profile_moves_only_as_it_could_be_saved() {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let put = |name: &str, content: &str| {
            let file = from.join(name);
            std::fs::write(&file, content).unwrap();
            file
        };

        let game = "name = \"Game.exe\"\nperformance_mode = true\n";
        let file = put("Game.exe.conf", game);
        let root_names = HashSet::from(["rootd".to_owned()]);
        move_profile(&file, &to, &root_names).unwrap();
        assert!(!file.exists());
        assert_eq!(
            std::fs::read_to_string(to.join("Game.exe.conf")).unwrap(),
            game
        );

        let newer = put("Game.exe.conf", "name = \"Game.exe\"\n");
        let script = put(
            "Hook.exe.conf",
            "name = \"Hook.exe\"\nstart_script = \"/tmp/x\"\n",
        );
        let link = from.join("Link.exe.conf");
        std::os::unix::fs::symlink(&newer, &link).unwrap();
        let daemon = put("rootd.conf", "name = \"rootd\"\n");
        let other = put("Other.exe.conf", "name = \"Else.exe\"\n");
        for file in [&newer, &script, &link, &daemon, &other] {
            assert!(
                move_profile(file, &to, &root_names).is_err(),
                "{}",
                file.display()
            );
            assert!(file.symlink_metadata().is_ok(), "left where it was");
        }
        assert_eq!(
            std::fs::read_to_string(to.join("Game.exe.conf")).unwrap(),
            game
        );
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), 1);

        // Both copies go, or the older one would be moved in later.
        assert!(delete("Game.exe", &to, &[&from, &to]).unwrap());
        assert!(!newer.exists() && !to.join("Game.exe.conf").exists());
        assert!(!delete("Game.exe", &to, &[&from, &to]).unwrap());
        // A root process of that name may be gone the next time it is moved.
        assert!(delete("rootd", &to, &[&from, &to]).unwrap());
        // Nobody named the administrator's, in a directory falcond ignores.
        assert!(!delete("Hook.exe", &to, &[&from, &to]).unwrap());
        assert!(script.exists());
    }
}
