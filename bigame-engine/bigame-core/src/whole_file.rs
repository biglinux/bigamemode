//! Writing a file whole or not at all: settings, state and launchers' files
//! are all saved through here.
//!
//! The text goes to a temporary of its own beside the file and is renamed
//! over it, so a reader sees the old file or the new one, never half of one,
//! and two writers never share a temporary. The file keeps its permissions,
//! and a dotfile manager's symlink (stow, chezmoi) stays a symlink: the file
//! it points to is the one replaced.

use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result};

/// Save Big Game Mode's own settings and records at `path`, whose folder is
/// created when it is not there. Not synced: some are written on the way to a
/// game, where a sync can wait seconds for a disk busy with a download.
///
/// # Errors
/// Returns an error when the folder or the file cannot be written; the file
/// is then as it was.
pub fn save(path: &Path, content: impl AsRef<[u8]>) -> Result<()> {
    let dir = path.parent().context("path has no parent folder")?;
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    replace(path, content.as_ref(), false)
}

/// Replace `path`, a file of another program or the only copy of something,
/// and have it on disk: after a power cut it is the old file or the new one.
/// Its folder has to be there.
///
/// # Errors
/// Returns an error when the file cannot be written; it is then as it was.
pub(crate) fn replace_synced(path: &Path, content: &[u8]) -> Result<()> {
    replace(path, content, true)
}

#[expect(clippy::disallowed_methods, reason = "every file is renamed over here")]
fn replace(path: &Path, content: &[u8], is_synced: bool) -> Result<()> {
    static SEQUENCE: AtomicU32 = AtomicU32::new(0);
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let dir = path.parent().context("path has no parent folder")?;
    let name = path
        .file_name()
        .context("path has no file name")?
        .to_string_lossy();
    let tmp = dir.join(format!(
        ".{name}.bigame-{}-{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mode = std::fs::metadata(&path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(mode.unwrap_or(0o644))
        .open(&tmp)
        .and_then(|mut f| {
            // The umask narrowed the mode it was created with.
            if let Some(mode) = mode {
                f.set_permissions(std::fs::Permissions::from_mode(mode))?;
            }
            f.write_all(content)?;
            if is_synced { f.sync_all() } else { Ok(()) }
        });
    let renamed = written
        .with_context(|| format!("write {}", tmp.display()))
        .and_then(|()| {
            std::fs::rename(&tmp, &path).with_context(|| format!("replace {}", path.display()))
        });
    if let Err(e) = renamed {
        if let Err(cleanup) = std::fs::remove_file(&tmp)
            && cleanup.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %tmp.display(), error = %cleanup, "could not remove a temporary file");
        }
        return Err(e);
    }
    // The file is in place; only the rename's durability is at stake.
    if is_synced && let Err(e) = std::fs::File::open(dir).and_then(|d| d.sync_all()) {
        tracing::warn!(path = %dir.display(), error = %e, "could not flush a folder");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_replaced_file_keeps_its_mode_and_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles/game.yml");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "old\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.path().join("game.yml");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        save(&link, "saved\n").unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "saved\n");
        replace_synced(&link, b"synced\n").unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "synced\n");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(names(dir.path()), ["dotfiles", "game.yml"]);
        assert_eq!(names(real.parent().unwrap()), ["game.yml"]);
    }

    #[test]
    fn writers_at_once_leave_one_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new/settings.toml");
        std::thread::scope(|s| {
            for i in 0..8 {
                let file = &file;
                s.spawn(move || save(file, format!("{i}\n")).unwrap());
            }
        });
        let last = std::fs::read_to_string(&file).unwrap();
        assert!(last.trim().parse::<u32>().unwrap() < 8);
        assert_eq!(names(file.parent().unwrap()), ["settings.toml"]);
    }

    #[test]
    fn a_write_that_fails_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        // A folder cannot be renamed over.
        let taken = dir.path().join("taken");
        std::fs::create_dir_all(taken.join("kept")).unwrap();
        save(&taken, "x").unwrap_err();
        assert_eq!(names(dir.path()), ["taken"]);
        assert_eq!(names(&taken), ["kept"]);
        // Another program's folder is not made up.
        let gone = dir.path().join("gone/config.yml");
        replace_synced(&gone, b"x").unwrap_err();
        assert!(!gone.parent().unwrap().exists());
    }
}
