//! Placing files in a game's folder as one transaction, and taking them out
//! again.
//!
//! Apply runs in this order, so that at every point a failure — or a crash —
//! leaves something that can be undone:
//!
//! 1. **check** every target: plain relative path, inside the game folder,
//!    no symlink anywhere on the way;
//! 2. **back up** every file that will be replaced, and verify each copy by
//!    hash, before anything in the game folder changes;
//! 3. **journal**: write the manifest in state [`State::Applying`], listing
//!    what is about to be placed and where each original went;
//! 4. **place** each file: copied beside its target under a temporary name,
//!    synced, then renamed over the target (a rename is atomic, so a target
//!    is always either the old file or the whole new one);
//! 5. **validate**: hash every placed file;
//! 6. **commit**: rewrite the manifest as [`State::Installed`].
//!
//! Any error in 4–5 rolls back at once. A manifest still in `Applying` when
//! Big Game Mode starts means an apply was cut short; [`recover`] rolls it back.
//!
//! Removal trusts the manifest and the hashes, never file names: a file is
//! taken out only if it is still exactly what was placed. A *binary* that has
//! changed since belongs to whatever changed it and is replaced only when the
//! user asks ([`Changed::Replace`]), a copy of it kept; a *config*
//! that has changed is Big Game Mode's own file with the user's edits in it, so
//! the edited copy is kept before the file is removed.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::error::UserError;
use crate::text::{Arg, N_, Text};

use super::manifest::{
    self, Backup, Entry, FileKind, Manifest, SCHEMA, Source, State, resolve_inside, sha256_file,
};

/// The game a transaction is for.
#[derive(Debug, Clone, Copy)]
pub struct Game<'a> {
    /// Stable key ([`manifest::game_key`]).
    pub key: &'a str,
    /// Install folder every path is relative to.
    pub root: &'a Path,
    /// The process name it runs as, when known.
    pub process: Option<&'a str>,
    /// The game's title, when known.
    pub title: Option<&'a str>,
}

/// A file to place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    /// Target, relative to the game's install folder.
    pub path: PathBuf,
    /// The file to copy there (in Big Game Mode's cache or a staging folder).
    pub source: PathBuf,
    /// Binary or configuration.
    pub kind: FileKind,
}

/// What happened to one file on removal or rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOutcome {
    /// Removed; nothing was there before.
    Removed(PathBuf),
    /// The original was put back.
    Restored(PathBuf),
    /// Already gone; the original (if any) was put back.
    WasMissing(PathBuf),
    /// A binary that changed since it was placed: left where it is. The copy
    /// of the file it had replaced, when there was one, is kept at the second
    /// path.
    KeptChanged(PathBuf, Option<PathBuf>),
    /// Behind a folder that is a link now, so it was left where it is. It may
    /// still be the file that was placed, and stays recorded.
    Unreachable(PathBuf),
    /// A config the user (or its tool) edited: the edited copy was kept at
    /// the second path before the file was removed or restored.
    EditedCopyKept(PathBuf, PathBuf),
    /// A binary that changed since it was placed, taken out as
    /// [`Changed::Replace`] asks: a copy of it was kept at the second path.
    ChangedCopyKept(PathBuf, PathBuf),
    /// The folder of a file that replaced one of the game's is not in the
    /// game any more: the original has nowhere to go back to, and its copy
    /// is kept at the second path.
    OriginalKept(PathBuf, PathBuf),
}

/// What becomes of a binary in the game that is not the one placed there: it
/// may be another program's, so the user is asked first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Changed {
    /// It stays as it is.
    Leave,
    /// A copy of it is kept, and what belongs there takes its place.
    Replace,
}

/// What [`repair_files`] did.
#[derive(Debug, Clone, Default)]
pub struct Repaired {
    /// The files put back.
    pub placed: Vec<PathBuf>,
    /// The binaries that are not the ones placed, and were left alone.
    pub changed: Vec<PathBuf>,
    /// The files that could not be put back, and why.
    pub failed: Vec<(PathBuf, Text)>,
    /// Where the originals are that a removal does not put back any more: the
    /// replaced binary goes back instead.
    pub originals: Vec<PathBuf>,
}

/// What [`verify`] found for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    /// Present and exactly as placed.
    Intact,
    /// Not there.
    Missing,
    /// The very file it had replaced is back in its place (a file check by
    /// Steam): nothing is lost by placing ours again.
    Original,
    /// A binary that is there, but different: something else replaced it
    /// (a game update, another tool).
    Changed,
    /// A configuration file that is there, but different: its owner rewrote
    /// it. `OptiScaler` saves its ini whenever it starts (in its own
    /// `key = value` layout) and whenever a setting changes in its overlay,
    /// so this is what an installed game looks like after it has run once —
    /// not a fault, and nothing for Repair to do.
    Edited,
}

/// Hold the lock of `game_key`'s changes until the file returned is dropped,
/// waiting while another change holds it.
///
/// Every change to a game's files runs under it — apply, update, restore,
/// repair, the recovery at start: two at once (a double click, the page and
/// the Profiles menu, Restore while the recovery still runs) would each back
/// up what the other had just placed as the game's original, and the real
/// original would be gone with the first removal. A lock taken by `flock` is
/// one per opening of the file, so it also keeps two threads of one process
/// apart, and it goes with the process that holds it.
///
/// The lock files are kept apart from the games' folders, which a removal
/// deletes once empty, and are never deleted: a waiter would go on to lock
/// the deleted file while the next change locks a new one.
///
/// # Errors
/// Returns an error if the lock file cannot be created or locked.
pub fn lock(state_dir: &Path, game_key: &str) -> Result<std::fs::File> {
    manifest::check_relative(Path::new(game_key))?;
    let dir = state_dir.join(".locks");
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let path = dir.join(game_key);
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("lock {}", path.display()))?;
    manifest::flock(&f, libc::LOCK_EX).with_context(|| format!("lock {}", path.display()))?;
    Ok(f)
}

/// Create a backup folder for an apply that starts at `now`, named after
/// the second it starts in — which the manifest records to find it again —
/// or the first later second whose folder is not there yet. A folder left
/// from an earlier install in the same second holds originals a removal
/// kept (files another program changed since); sharing it, this install's
/// removal would delete them with its own backups.
fn new_backup_root(state_dir: &Path, game_key: &str, now: u64) -> Result<(u64, PathBuf)> {
    let parent = Manifest::backup_dir(state_dir, game_key);
    std::fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;
    for at in now..now.saturating_add(1000) {
        let root = parent.join(at.to_string());
        match std::fs::create_dir(&root) {
            Ok(()) => return Ok((at, root)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("create {}", root.display())),
        }
    }
    bail!("no free backup folder in {}", parent.display())
}

/// Copy `src` over `target` atomically: a temporary file in the target's own
/// folder (same filesystem, so the rename is atomic), synced, then renamed.
/// `there` is the hash of the file it takes the place of, `None` for none:
/// whatever else is there by then belongs to another program, and stays.
fn place(src: &Path, target: &Path, there: Option<&str>) -> Result<()> {
    let name = target
        .file_name()
        .context("target has no file name")?
        .to_string_lossy();
    let tmp = target.with_file_name(format!(".{name}.bigame-new"));
    // The game folder is not ours: a file (or a symlink to anything) may
    // already sit under the temporary name. Removing it does not follow a
    // link, and the new file is created exclusively, never through one.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", tmp.display())),
    }
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .with_context(|| format!("create {}", tmp.display()))?;
        let mut from = std::fs::File::open(src)?;
        std::io::copy(&mut from, &mut out)
            .with_context(|| format!("copy {} → {}", src.display(), tmp.display()))?;
        // Only the content is needed, and a drive mounted with another owner
        // (NTFS, exFAT) refuses a change of mode.
        if let Err(e) = out.set_permissions(from.metadata()?.permissions()) {
            tracing::warn!(target: "graphics", file = %tmp.display(), error = %e,
                "the file's mode could not be set");
        }
        out.sync_all()?;
    }
    let moved = move_over(&tmp, target, there);
    if moved.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    moved
}

/// The last step of [`place`].
#[expect(
    clippy::disallowed_methods,
    reason = "kept: places a verified copy only over the file expected"
)]
fn move_over(tmp: &Path, target: &Path, there: Option<&str>) -> Result<()> {
    ensure_still(target, there)?;
    if there.is_none() {
        // Unlike a rename, a link never takes the place of a file that came
        // to be there since. FAT and exFAT have none.
        match std::fs::hard_link(tmp, target) {
            Ok(()) => {
                return std::fs::remove_file(tmp)
                    .with_context(|| format!("remove {}", tmp.display()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!(changed_meanwhile(target))
            }
            Err(_) => {}
        }
    }
    std::fs::rename(tmp, target)
        .with_context(|| format!("rename {} → {}", tmp.display(), target.display()))
}

fn changed_meanwhile(target: &Path) -> UserError {
    UserError::with(
        N_("another program changed %s meanwhile; it was left as it is"),
        [target.display().to_string()],
    )
}

/// Refuse to go on when `target` is not the file whose hash is `there` any
/// more, or is there at all with `None`.
fn ensure_still(target: &Path, there: Option<&str>) -> Result<()> {
    let now = hash_if_present(target).map_err(|e| changed_meanwhile(target).caused_by(e))?;
    if now.as_deref() != there {
        bail!(changed_meanwhile(target));
    }
    Ok(())
}

fn hash_if_present(path: &Path) -> Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => bail!("{} is a symlink", path.display()),
        Ok(m) if !m.is_file() => bail!("{} is not a regular file", path.display()),
        Ok(_) => Ok(Some(sha256_file(path)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// What is at one of a manifest's paths when it is taken out.
enum Found {
    /// Nothing.
    Missing,
    /// A plain file, with its hash.
    File(String),
    /// A symlink at the path, or something that is not a plain file: a mod
    /// manager deploys its files as links. Not Big Game Mode's to follow or
    /// remove, and nothing of Big Game Mode's is there any more.
    Foreign,
    /// Behind a folder on the way that is a symlink now: what is there may
    /// still be the file that was placed, and the link is not Big Game
    /// Mode's to follow.
    Unreachable,
}

/// What is at `rel` under `root`, and the path it was looked for at.
///
/// # Errors
/// Returns an error for a path that is not plain and relative (it could
/// name something outside the game), or a file that cannot be read.
fn found_at(root: &Path, rel: &Path) -> Result<(PathBuf, Found)> {
    manifest::check_relative(rel)?;
    let Ok(target) = resolve_inside(root, rel) else {
        let on_the_way = rel
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .is_some_and(|p| resolve_inside(root, p).is_err());
        let found = if on_the_way {
            Found::Unreachable
        } else {
            Found::Foreign
        };
        return Ok((root.join(rel), found));
    };
    let target = as_spelled(target)?;
    let found = match std::fs::symlink_metadata(&target) {
        Ok(m) if m.file_type().is_symlink() || !m.is_file() => Found::Foreign,
        Ok(_) => Found::File(sha256_file(&target)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Missing,
        // A folder on the way is a file now: the game's, whatever it is.
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => Found::Foreign,
        Err(e) => return Err(e).with_context(|| format!("read {}", target.display())),
    };
    Ok((target, found))
}

/// Sync a folder, so the renames and deletions in it are on disk.
fn sync_dir(dir: &Path) -> Result<()> {
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .with_context(|| format!("sync {}", dir.display()))
}

/// Sync the copy at `file` and every folder above it up to `top`: each one
/// can be new, and a new folder's entry is in its parent. For a copy whose
/// source is deleted next, which a power cut would otherwise lose.
fn sync_copy(file: &Path, top: &Path) -> Result<()> {
    std::fs::File::open(file)
        .and_then(|f| f.sync_all())
        .with_context(|| format!("sync {}", file.display()))?;
    for dir in file.ancestors().skip(1) {
        sync_dir(dir)?;
        if dir == top {
            break;
        }
    }
    Ok(())
}

/// The name a file of `target`'s name already has on disk, when it is
/// there in another letter case. Windows file names ignore case, so to the
/// game `AMD_FidelityFX_DX12.dll` is the slot `amd_fidelityfx_dx12.dll`
/// names: it is that file that is backed up and replaced, never a second one
/// placed beside it (which of the two Wine would load is not defined).
///
/// # Errors
/// Returns an error when the folder cannot be listed, or holds the name in
/// more than one spelling.
fn spelling_on_disk(target: &Path) -> Result<Option<std::ffi::OsString>> {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
        return Ok(None);
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("list {}", dir.display())),
    };
    let name = name.to_string_lossy();
    let mut found: Vec<std::ffi::OsString> = entries
        .flatten()
        .map(|e| e.file_name())
        .filter(|n| n.to_string_lossy().eq_ignore_ascii_case(&name))
        .collect();
    if found.len() > 1 {
        bail!(UserError::with(
            N_(
                "%s is in the game's folder more than once, in different letter case; remove one of them first"
            ),
            [target.display().to_string()]
        ));
    }
    Ok(found.pop())
}

/// `target`, or the file that has its name in another letter case when none
/// has it as written: a game update can bring its own spelling.
///
/// # Errors
/// As [`spelling_on_disk`].
fn as_spelled(target: PathBuf) -> Result<PathBuf> {
    match std::fs::symlink_metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Ok(target),
    }
    Ok(match spelling_on_disk(&target)? {
        Some(name) => target.with_file_name(name),
        None => target,
    })
}

/// Copy the game's file `target`, whose hash is `sha256`, to `rel` in
/// `folder` under `state_dir`: on disk and checked, so what is in the game
/// can go. After a power cut the rename that replaces it can persist while an
/// unsynced copy does not.
fn back_up(
    state_dir: &Path,
    target: &Path,
    rel: &Path,
    folder: &Path,
    sha256: String,
) -> Result<Backup> {
    let path = folder.join(rel);
    std::fs::create_dir_all(path.parent().context("backup path has no parent")?)?;
    let size =
        std::fs::copy(target, &path).with_context(|| format!("back up {}", target.display()))?;
    sync_copy(&path, state_dir)?;
    if sha256_file(&path)? != sha256 {
        bail!(UserError::with(
            N_("the backup of %s does not match the original"),
            [target.display().to_string()]
        ));
    }
    Ok(Backup { path, sha256, size })
}

/// Back up every file that `files` will replace, whose hashes are
/// `originals`, verified by hash. A failure removes the partial backup.
fn back_up_originals(
    files: &[PlannedFile],
    targets: &[(PathBuf, String)],
    originals: Vec<Option<String>>,
    backup_root: &Path,
    state_dir: &Path,
) -> Result<Vec<Entry>> {
    let copied = (|| -> Result<Vec<Entry>> {
        let mut entries = Vec::with_capacity(files.len());
        for ((f, (target, new_sha)), original) in files.iter().zip(targets).zip(originals) {
            let replaced = original
                .map(|sha256| back_up(state_dir, target, &f.path, backup_root, sha256))
                .transpose()?;
            entries.push(Entry {
                path: f.path.clone(),
                sha256: new_sha.clone(),
                kind: f.kind,
                replaced,
            });
        }
        Ok(entries)
    })();
    if copied.is_err() {
        let _ = std::fs::remove_dir_all(backup_root);
    }
    copied
}

/// Folders under `install_root` that placing `files` will create, shallowest
/// first.
fn dirs_to_create(install_root: &Path, files: &[PlannedFile]) -> Vec<PathBuf> {
    let mut created = Vec::new();
    for f in files {
        let mut rel = PathBuf::new();
        for c in f.path.parent().into_iter().flat_map(Path::components) {
            rel.push(c);
            if !install_root.join(&rel).exists() && !created.contains(&rel) {
                created.push(rel.clone());
            }
        }
    }
    created
}

/// The game's own settings a record of `game_key` still keeps, which a new
/// install takes over.
///
/// # Errors
/// Returns an error when files are recorded: they are taken out first.
pub fn ensure_free(state_dir: &Path, game_key: &str) -> Result<Vec<super::ingame::SettingChange>> {
    match Manifest::load(state_dir, game_key)? {
        Some(left) if left.state == State::Installed && left.entries.is_empty() => {
            Ok(left.settings)
        }
        Some(existing) => bail!(already_installed(existing)),
        None => Ok(Vec::new()),
    }
}

fn already_installed(existing: Manifest) -> UserError {
    UserError::with(
        N_("%s already has %s %s installed (%s); remove it first"),
        [
            existing.game_key,
            existing.source.component,
            existing.source.version,
            format!("{:?}", existing.state),
        ],
    )
}

/// Refuse when another record has files in the folder of `game`: one of those
/// would be backed up as the game's original.
fn ensure_only_record(state_dir: &Path, game: &Game<'_>) -> Result<()> {
    for d in std::fs::read_dir(state_dir).into_iter().flatten().flatten() {
        let key = d.file_name().to_string_lossy().into_owned();
        if key == game.key {
            continue;
        }
        match Manifest::load(state_dir, &key) {
            Ok(Some(m)) if !m.entries.is_empty() && m.is_for(game.root) => {
                bail!(already_installed(m))
            }
            Ok(_) => {}
            Err(e) => {
                let named = Manifest::peek(state_dir, &key);
                if named.is_some_and(|(_, root)| manifest::same_folder(&root, game.root)) {
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

/// Remove the folder of `game_key` under `state_dir`, once nothing is left in
/// it.
pub(super) fn remove_empty_folder(state_dir: &Path, game_key: &str) {
    let _ = std::fs::remove_dir(Manifest::backup_dir(state_dir, game_key));
    let _ = std::fs::remove_dir(state_dir.join(game_key));
}

/// Place `files` in `install_root` as one transaction.
///
/// Refuses when the game already has files installed: an update is a
/// removal followed by an apply, so the original of every file is always the
/// file that was there before Big Game Mode, not a previous Big Game Mode
/// payload. A manifest that only keeps the game's own settings (a removal
/// that could not put them back yet) is taken over: the new journal carries
/// them, so they are never without a record.
///
/// # Errors
/// Returns an error — with the game folder as it was — when a check fails, a
/// backup cannot be made and verified, or placing or validating fails.
pub fn apply(
    state_dir: &Path,
    game: &Game<'_>,
    source: Source,
    files: &[PlannedFile],
    generated: &[PathBuf],
) -> Result<Manifest> {
    let (game_key, install_root) = (game.key, game.root);
    let settings = ensure_free(state_dir, game_key)?;
    ensure_only_record(state_dir, game)?;
    if files.is_empty() {
        bail!(UserError::plain(N_("nothing to install")));
    }
    // 1. Check, and hash what will be placed. A file already there under
    // another letter case is the one replaced.
    let mut files = files.to_vec();
    let mut targets = Vec::with_capacity(files.len());
    for f in &mut files {
        let mut target = resolve_inside(install_root, &f.path)?;
        if let Some(name) = spelling_on_disk(&target)?
            && Some(name.as_os_str()) != target.file_name()
        {
            f.path.set_file_name(&name);
            target = resolve_inside(install_root, &f.path)?;
        }
        if !f.source.is_file() {
            bail!("missing payload file {}", f.source.display());
        }
        targets.push((target, sha256_file(&f.source)?));
    }
    let files = files.as_slice();
    let mut seen = std::collections::HashSet::new();
    for f in files {
        if !seen.insert(f.path.to_string_lossy().to_ascii_lowercase()) {
            // Windows file names are case-insensitive: dxgi.dll and DXGI.dll
            // are one slot to the game.
            bail!("{} is listed twice", f.path.display());
        }
    }
    let originals = targets
        .iter()
        .map(|(t, _)| hash_if_present(t))
        .collect::<Result<Vec<_>>>()?;
    let created_dirs = dirs_to_create(install_root, files);

    // Run-time files of the component that are not there yet; one that is
    // already there belongs to someone else and is not listed.
    let mut fresh = Vec::new();
    for g in generated {
        let t = resolve_inside(install_root, g)?;
        if std::fs::symlink_metadata(&t).is_err() {
            fresh.push(g.clone());
        }
    }

    // 2. Back up originals, verified, before anything changes.
    let (started_at, backup_root) = new_backup_root(state_dir, game_key, crate::unix_now())?;
    let entries = back_up_originals(files, &targets, originals, &backup_root, state_dir)
        .inspect_err(|_| remove_empty_folder(state_dir, game_key))?;

    let m = Manifest {
        schema: SCHEMA,
        game_key: game_key.to_owned(),
        process: game.process.map(str::to_owned),
        title: game.title.map(str::to_owned),
        install_root: install_root.to_path_buf(),
        source,
        started_at,
        state: State::Applying,
        entries,
        created_dirs,
        generated: fresh,
        previous: None,
        managed: true,
        settings,
    };
    // Any failure from here on rolls back.
    let installed = (|| -> Result<Manifest> {
        // 3. Journal.
        m.save(state_dir)?;
        tracing::info!(target: "graphics", game = game_key, files = files.len(), "backup created; applying");
        // 4–5. Place and validate.
        for d in &m.created_dirs {
            let dir = resolve_inside(install_root, d)?;
            std::fs::create_dir_all(&dir)?;
        }
        for ((f, (target, _)), e) in files.iter().zip(&targets).zip(&m.entries) {
            let there = e.replaced.as_ref().map(|b| b.sha256.as_str());
            place(&f.source, target, there)?;
        }
        for (e, (target, _)) in m.entries.iter().zip(&targets) {
            if sha256_file(target)? != e.sha256 {
                bail!(UserError::with(
                    N_("%s does not match what was placed"),
                    [target.display().to_string()]
                ));
            }
        }
        // 6. Commit.
        let installed = Manifest {
            state: State::Installed,
            ..m.clone()
        };
        installed.save(state_dir)?;
        Ok(installed)
    })();
    if let Err(e) = &installed {
        tracing::warn!(target: "graphics", game = game_key, error = %e, "apply failed; rolling back");
        rollback(state_dir, &m, Changed::Leave).context("rollback after a failed apply")?;
    }
    let m = installed
        .map_err(|e| UserError::plain(N_("apply failed and was rolled back")).caused_by(e))?;
    tracing::info!(target: "graphics", game = game_key, component = %m.source.component,
        version = %m.source.version, "graphics files installed and verified");
    Ok(m)
}

/// Put back the file `e` records in the game of `m`, or take it out when it
/// replaced none. A configuration with the user's edits, and a changed binary
/// that is to be replaced, are first copied into `edited`, a folder under
/// `state_dir`, and listed in [`kept`].
fn put_back(
    state_dir: &Path,
    m: &Manifest,
    e: &Entry,
    edited: &Path,
    changed: Changed,
) -> Result<FileOutcome> {
    let (target, found) = found_at(&m.install_root, &e.path)?;
    let original = e.replaced.as_ref();
    let left = || FileOutcome::KeptChanged(e.path.clone(), original.map(|b| b.path.clone()));
    let current = match found {
        Found::Unreachable => {
            tracing::warn!(target: "graphics", file = %target.display(),
                "behind a link now; left in place and still recorded");
            return Ok(FileOutcome::Unreachable(e.path.clone()));
        }
        Found::Foreign => {
            tracing::warn!(target: "graphics", file = %target.display(),
                "a link or not a plain file now; left in place");
            return Ok(left());
        }
        Found::Missing => None,
        Found::File(h) => Some(h),
    };
    // Leftover of an interrupted `place`.
    if let Some(n) = target.file_name().map(|n| n.to_string_lossy().into_owned()) {
        let _ = std::fs::remove_file(target.with_file_name(format!(".{n}.bigame-new")));
    }
    let ours = current.as_deref() == Some(e.sha256.as_str());
    let still_original = original.is_some_and(|b| current.as_deref() == Some(b.sha256.as_str()));
    // A game update can delete a whole folder (an Unreal plugin's): made
    // again for the original, it would be one the game no longer has.
    let folder_gone = current.is_none() && target.parent().is_some_and(|dir| !dir.is_dir());
    if let (true, Some(b)) = (folder_gone, original) {
        tracing::warn!(target: "graphics", file = %target.display(),
            "its folder is not in the game any more; the original is kept");
        return Ok(FileOutcome::OriginalKept(e.path.clone(), b.path.clone()));
    }
    if still_original {
        // Never replaced (an apply interrupted before this file).
        return Ok(FileOutcome::Restored(e.path.clone()));
    }
    let Some(current) = current.filter(|_| !ours) else {
        restore_or_remove(&target, original, ours.then_some(e.sha256.as_str()))?;
        return Ok(if !ours {
            FileOutcome::WasMissing(e.path.clone())
        } else if original.is_some() {
            FileOutcome::Restored(e.path.clone())
        } else {
            FileOutcome::Removed(e.path.clone())
        });
    };
    if (e.kind, changed) == (FileKind::Binary, Changed::Leave) {
        tracing::warn!(target: "graphics", file = %target.display(),
            "changed since it was installed; left in place");
        return Ok(left());
    }
    let keep = back_up(state_dir, &target, &e.path, edited, current)?;
    // Listed before the file goes: a later attempt finds the original in its
    // place and nothing that names the copy.
    list_kept(state_dir, m, &[(e.path.clone(), keep.path.clone())]);
    restore_or_remove(&target, original, Some(&keep.sha256))?;
    Ok(match e.kind {
        FileKind::Binary => FileOutcome::ChangedCopyKept(e.path.clone(), keep.path),
        FileKind::Config => FileOutcome::EditedCopyKept(e.path.clone(), keep.path),
    })
}

/// A new folder for the copies one change to the game `key` keeps, named
/// apart from any other's: two in the same second would otherwise write over
/// each other's copies.
fn edited_folder(state_dir: &Path, key: &str) -> PathBuf {
    Manifest::backup_dir(state_dir, key).join(manifest::unique_name(&format!(
        "edited-{}-",
        crate::unix_now()
    )))
}

/// Take the run-time file `rel` out of the game `m` is for, its last content
/// kept for a support report.
fn take_out_generated(state_dir: &Path, m: &Manifest, rel: &Path) -> Result<()> {
    let Ok(target) = resolve_inside(&m.install_root, rel) else {
        return Ok(());
    };
    if !std::fs::symlink_metadata(&target).is_ok_and(|md| md.is_file()) {
        return Ok(());
    }
    let keep = state_dir.join(&m.game_key).join("last-run").join(rel);
    if let Some(parent) = keep.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::copy(&target, &keep);
    std::fs::remove_file(&target).with_context(|| format!("remove {}", target.display()))
}

/// Keep in the record of `m` only the files a rollback left in the game,
/// with the folders the install created around them; delete the record when
/// neither a file nor a game setting is left in it.
fn record_what_is_left(
    state_dir: &Path,
    m: &Manifest,
    entries: Vec<Entry>,
    generated: Vec<PathBuf>,
) -> Result<()> {
    if entries.is_empty() && generated.is_empty() {
        if m.settings.is_empty() {
            Manifest::delete(state_dir, &m.game_key)?;
        } else {
            Manifest {
                state: State::Installed,
                entries,
                created_dirs: Vec::new(),
                generated,
                ..m.clone()
            }
            .save(state_dir)?;
        }
        // The configured payload copies are only needed while installed
        // (Repair and Apply read the staged ini); one a crash left goes too.
        let game = std::fs::read_dir(state_dir.join(&m.game_key));
        for dir in game.into_iter().flatten().flatten() {
            if dir.file_name().to_string_lossy().starts_with("staging") {
                let _ = std::fs::remove_dir_all(dir.path());
            }
        }
        return Ok(());
    }
    let left = entries.iter().map(|e| &e.path).chain(&generated);
    let created_dirs = m
        .created_dirs
        .iter()
        .filter(|d| left.clone().any(|path| path.starts_with(d)))
        .cloned()
        .collect();
    // The state stays: an apply cut short is tried again at the next start.
    Manifest {
        entries,
        created_dirs,
        generated,
        ..m.clone()
    }
    .save(state_dir)
}

/// Undo `m` file by file, whatever state it is in, then delete it.
///
/// Used for failed and interrupted applies, and by [`remove`]. For each
/// entry: a file that is exactly what was placed is taken out and the
/// original put back; a missing file gets its original back; a changed
/// binary goes as `changed` says; a link, or anything that is not a plain
/// file, is left alone; a changed config is kept as a copy first. What is
/// left alone, or has no folder in the game to go back to, keeps its
/// original's backup, listed in [`kept`].
///
/// A manifest that still has game settings to put back is not deleted: it is
/// saved with its files gone from it, so the settings do not lose their
/// record. So are the entries behind a folder that became a symlink, where
/// the file may still be the one placed, and those that could not be put
/// back: the next attempt starts from what is left.
///
/// # Errors
/// Returns an error if the game's folder is not there (it was moved, or its
/// drive is not mounted: every file would read as missing, and nothing
/// would be undone), or a file cannot be restored or removed; every other
/// file is put back all the same.
pub fn rollback(state_dir: &Path, m: &Manifest, changed: Changed) -> Result<Vec<FileOutcome>> {
    let files_recorded = !m.entries.is_empty() || !m.generated.is_empty();
    if files_recorded && !m.install_root.is_dir() {
        bail!(UserError::with(
            N_("the game's folder %s is not there; nothing was changed"),
            [m.install_root.display().to_string()]
        ));
    }
    let mut outcomes = Vec::new();
    // The originals' copies with nothing left to go back to the game for.
    let mut spent = Vec::new();
    let mut kept_now = Vec::new();
    let mut touched = std::collections::BTreeSet::new();
    let mut touch = |rel: &Path| {
        if let Some(dir) = m.install_root.join(rel).parent() {
            touched.insert(dir.to_path_buf());
        }
    };
    // What stays recorded after this rollback, and why.
    let mut left = Vec::new();
    let mut generated_left = Vec::new();
    let mut failed: Vec<(&Path, anyhow::Error)> = Vec::new();
    let edited_root = edited_folder(state_dir, &m.game_key);
    for e in &m.entries {
        let outcome = match put_back(state_dir, m, e, &edited_root, changed) {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(target: "graphics", file = %e.path.display(),
                    error = %format!("{error:#}"), "not put back; still recorded");
                left.push(e.clone());
                failed.push((&e.path, error));
                continue;
            }
        };
        match &outcome {
            FileOutcome::Unreachable(_) => left.push(e.clone()),
            FileOutcome::KeptChanged(_, None) => {}
            FileOutcome::KeptChanged(_, Some(copy)) | FileOutcome::OriginalKept(_, copy) => {
                kept_now.push((e.path.clone(), copy.clone()));
            }
            FileOutcome::EditedCopyKept(_, copy) | FileOutcome::ChangedCopyKept(_, copy) => {
                kept_now.push((e.path.clone(), copy.clone()));
                spent.extend(&e.replaced);
                touch(&e.path);
            }
            FileOutcome::Removed(_) | FileOutcome::Restored(_) | FileOutcome::WasMissing(_) => {
                spent.extend(&e.replaced);
                touch(&e.path);
            }
        }
        outcomes.push(outcome);
    }
    for g in &m.generated {
        match take_out_generated(state_dir, m, g) {
            Ok(()) => touch(g),
            Err(error) => {
                generated_left.push(g.clone());
                failed.push((g, error));
            }
        }
    }
    for d in m.created_dirs.iter().rev() {
        if let Ok(dir) = resolve_inside(&m.install_root, d) {
            // Only if empty: anything the game or the user put there stays.
            let _ = std::fs::remove_dir(dir);
        }
    }
    // The game's folder can be on another filesystem than the state: the
    // originals put back are on disk before the record of them and their
    // backups go.
    for dir in touched.iter().filter(|d| d.is_dir()) {
        sync_dir(dir)?;
    }
    list_kept(state_dir, m, &kept_now);
    record_what_is_left(state_dir, m, left, generated_left)?;
    // One by one: a copy an earlier attempt kept can lie beside them.
    let backups = Manifest::backup_dir(state_dir, &m.game_key);
    for backup in spent {
        let _ = std::fs::remove_file(&backup.path);
        let folders = backup.path.ancestors().skip(1);
        for dir in folders.take_while(|dir| dir.starts_with(&backups)) {
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
    remove_empty_folder(state_dir, &m.game_key);
    tracing::info!(target: "graphics", game = %m.game_key, files = outcomes.len(),
        failed = failed.len(), "graphics rollback completed");
    not_put_back(failed, &kept_now).map_or(Ok(outcomes), Err)
}

/// `why`, and where the copies kept all the same are.
pub(super) fn with_copies<'a>(why: Text, copies: impl Iterator<Item = &'a Path>) -> UserError {
    let copies: Vec<_> = copies.map(|copy| copy.display().to_string()).collect();
    if copies.is_empty() {
        return why.into();
    }
    UserError::with(
        N_("%s. Copies were kept: %s"),
        [Arg::Text(why), copies.join(", ").into()],
    )
}

/// The error naming the files in `failed`, caused by the first one's, and the
/// copies in `kept`.
fn not_put_back(
    failed: Vec<(&Path, anyhow::Error)>,
    kept: &[(PathBuf, PathBuf)],
) -> Option<anyhow::Error> {
    let names: Vec<_> = failed
        .iter()
        .map(|(p, _)| p.display().to_string())
        .collect();
    let (_, first) = failed.into_iter().next()?;
    let why = Text::with(
        N_("these files could not be put back, and Restore tries them again: %s"),
        [names.join(", ")],
    );
    let copies = kept.iter().map(|(_, copy)| copy.as_path());
    Some(with_copies(why, copies).caused_by(first).into())
}

/// A copy Big Game Mode keeps after a removal: the original of a file someone
/// else changed since (nothing in the game refers to it any more), or a
/// configuration with the user's edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    /// The game's key.
    pub game_key: String,
    /// The game's title, when known.
    #[serde(default)]
    pub title: Option<String>,
    /// The file in the game, relative to its folder.
    pub file: PathBuf,
    /// The copy, absolute.
    pub copy: PathBuf,
    /// Unix time of the removal.
    pub at: u64,
}

fn kept_path(state_dir: &Path) -> PathBuf {
    state_dir.join("kept.json")
}

/// Every copy kept after a removal, oldest first, whose copy is still there.
#[must_use]
pub fn kept(state_dir: &Path) -> Vec<Kept> {
    std::fs::read_to_string(kept_path(state_dir))
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Kept>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|k| k.copy.exists())
        .collect()
}

/// [`remember_kept`]; a list that cannot be written does not stop a change:
/// the copies are there without it.
fn list_kept(state_dir: &Path, m: &Manifest, now: &[(PathBuf, PathBuf)]) {
    if !now.is_empty()
        && let Err(e) = remember_kept(state_dir, m, now)
    {
        tracing::warn!(target: "graphics", game = %m.game_key, error = %format!("{e:#}"),
                "the list of kept copies could not be written");
    }
}

#[expect(clippy::disallowed_methods, reason = "kept: sets a damaged file aside")]
fn remember_kept(state_dir: &Path, m: &Manifest, now: &[(PathBuf, PathBuf)]) -> Result<()> {
    // One list for every game, and a game's lock only keeps changes to that
    // game apart: two games restored at once would each write the list
    // without the other's copies.
    let _list = lock(state_dir, ".kept")?;
    let path = kept_path(state_dir);
    let mut all = match std::fs::read(&path).map(|t| serde_json::from_slice::<Vec<Kept>>(&t)) {
        Ok(Ok(_)) => kept(state_dir),
        // The copies it named are still on disk: it is set aside, not replaced.
        Ok(Err(e)) => {
            let aside = state_dir.join(manifest::unique_name("kept.json.damaged-"));
            tracing::warn!(target: "graphics", error = %e, aside = %aside.display(),
                "the list of kept copies is damaged and was set aside");
            std::fs::rename(&path, aside)?;
            Vec::new()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let at = crate::unix_now();
    for (file, copy) in now {
        if all.iter().any(|k| k.copy == *copy) {
            continue;
        }
        all.push(Kept {
            game_key: m.game_key.clone(),
            title: m.title.clone(),
            file: file.clone(),
            copy: copy.clone(),
            at,
        });
    }
    crate::whole_file::save(&path, serde_json::to_string_pretty(&all)?)
}

/// Put `original` in the place of `target`, whose hash is `there`, or take
/// that file out where there is no original.
fn restore_or_remove(target: &Path, original: Option<&Backup>, there: Option<&str>) -> Result<()> {
    if let Some(b) = original {
        if manifest::sha256_file(&b.path)? != b.sha256 {
            bail!(UserError::with(
                N_("backup %s is damaged; not restoring it"),
                [b.path.display().to_string()]
            ));
        }
        return place(&b.path, target, there);
    }
    ensure_still(target, there)?;
    if there.is_some() {
        std::fs::remove_file(target)?;
    }
    Ok(())
}

/// Take out everything the game's manifest lists, restoring originals.
///
/// # Errors
/// Returns an error if there is no manifest, or a file cannot be restored.
pub fn remove(state_dir: &Path, game_key: &str) -> Result<Vec<FileOutcome>> {
    let m = Manifest::load(state_dir, game_key)?.ok_or_else(|| {
        UserError::with(N_("Big Game Mode has installed nothing in %s"), [game_key])
    })?;
    rollback(state_dir, &m, Changed::Leave)
}

/// Roll back every manifest left in [`State::Applying`] — applies cut short by
/// a crash or power loss.
///
/// # Errors
/// Returns an error if the state folder cannot be listed.
pub fn recover(state_dir: &Path) -> Result<Vec<(String, Result<Vec<FileOutcome>>)>> {
    let mut done = Vec::new();
    let dirs = match std::fs::read_dir(state_dir) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(done),
        Err(e) => return Err(e).with_context(|| format!("list {}", state_dir.display())),
    };
    for d in dirs.flatten() {
        let key = d.file_name().to_string_lossy().into_owned();
        let applying =
            |m: &Option<Manifest>| m.as_ref().is_some_and(|m| m.state == State::Applying);
        if !Manifest::load(state_dir, &key).is_ok_and(|m| applying(&m)) {
            continue;
        }
        // An apply of this process may be running (the page is open while
        // this runs at start): read again once it is done, under the lock.
        let Ok(_lock) = lock(state_dir, &key) else {
            continue;
        };
        if let Ok(Some(m)) = Manifest::load(state_dir, &key)
            && m.state == State::Applying
        {
            tracing::warn!(target: "graphics", game = %key, "interrupted apply found; rolling back");
            done.push((key, rollback(state_dir, &m, Changed::Leave)));
        }
    }
    Ok(done)
}

/// What identifies one version of a file for [`hash_for_status`]: device,
/// inode, size, modification time and change time. The change time cannot be
/// set from user space, so a file rewritten in place with its old
/// modification time restored (`cp -p`, `touch -r`) still counts as changed.
type FileKey = (u64, u64, u64, std::time::SystemTime, i64, i64);

/// Hashes [`verify`] computed, by path, with the file's key when it was
/// hashed.
type HashCache = std::collections::HashMap<PathBuf, (FileKey, String)>;

static VERIFY_HASHES: std::sync::Mutex<Option<HashCache>> = std::sync::Mutex::new(None);

/// [`hash_if_present`] for status reads, remembered while the file's key
/// stays the same.
///
/// The status of an installed game is read every few seconds (Home, Details)
/// and each read checked every placed file; the `OptiScaler` DLL and AMD's
/// FSR runtime alone are 55 MB, hashed again on every read. A file replaced
/// or rewritten gets a new key, so it is hashed again. The lock is not held
/// while hashing, so one slow file does not hold up every other reader.
/// [`repair_files`] picks what to do from it, and [`place`] hashes what it
/// replaces again.
fn hash_for_status(path: &Path) -> Result<Option<String>> {
    use std::os::unix::fs::MetadataExt;
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => bail!("{} is a symlink", path.display()),
        Ok(m) if !m.is_file() => bail!("{} is not a regular file", path.display()),
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let key: FileKey = (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.modified()?,
        meta.ctime(),
        meta.ctime_nsec(),
    );
    let hit = with_hash_cache(|cache| {
        cache
            .get(path)
            .filter(|(k, _)| *k == key)
            .map(|(_, hash)| hash.clone())
    });
    if hit.is_some() {
        return Ok(hit);
    }
    let hash = sha256_file(path)?;
    with_hash_cache(|cache| cache.insert(path.to_path_buf(), (key, hash.clone())));
    Ok(Some(hash))
}

fn with_hash_cache<R>(f: impl FnOnce(&mut HashCache) -> R) -> R {
    let mut cache = VERIFY_HASHES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(cache.get_or_insert_with(HashCache::new))
}

/// Check every file of `m` against what was placed. One that is there but
/// cannot be read, or became a link, is not what was placed: it is
/// [`FileState::Changed`].
#[must_use]
pub fn verify(m: &Manifest) -> Vec<(PathBuf, FileState)> {
    m.entries
        .iter()
        .map(|e| {
            let found = resolve_inside(&m.install_root, &e.path)
                .and_then(as_spelled)
                .and_then(|t| hash_for_status(&t));
            let original = e.replaced.as_ref().map(|b| b.sha256.as_str());
            let state = match found {
                Ok(None) => FileState::Missing,
                Ok(Some(h)) if h == e.sha256 => FileState::Intact,
                Ok(Some(_)) if e.kind == FileKind::Config => FileState::Edited,
                Ok(Some(h)) if Some(h.as_str()) == original => FileState::Original,
                Ok(Some(_)) | Err(_) => FileState::Changed,
            };
            (e.path.clone(), state)
        })
        .collect()
}

/// Whether the changed file at `path` is a plain file, so [`Changed::Replace`]
/// can take its place: a link stays, whoever made it.
fn is_replaceable(m: &Manifest, path: &Path) -> bool {
    resolve_inside(&m.install_root, path)
        .and_then(as_spelled)
        .is_ok_and(|t| std::fs::symlink_metadata(t).is_ok_and(|md| md.is_file()))
}

/// The binaries of `m` that are not the ones placed any more and that
/// [`Changed::Replace`] would replace.
#[must_use]
pub fn replaceable(m: &Manifest) -> Vec<PathBuf> {
    verify(m)
        .into_iter()
        .filter(|(path, state)| *state == FileState::Changed && is_replaceable(m, path))
        .map(|(path, _)| path)
        .collect()
}

/// The binaries of `m` that are not the ones placed any more, and that
/// installing `next` instead would replace. What is not in `next` stays in
/// the game, whoever changed it.
///
/// # Errors
/// Returns an error when `next` cannot take the place of what is installed: a
/// folder of either is a link now, or the game has one of the names in two
/// spellings, or as something that is not a file that can be read.
pub fn replaced_by(m: &Manifest, next: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let root = &m.install_root;
    for e in &m.entries {
        if let Some(dir) = e.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            resolve_inside(root, dir)?;
        }
    }
    for path in next {
        let target = resolve_inside(root, path)?;
        let target = match spelling_on_disk(&target)? {
            Some(name) => target.with_file_name(name),
            None => continue,
        };
        let is_file = std::fs::symlink_metadata(&target).is_ok_and(|md| md.is_file());
        if !is_file || std::fs::File::open(&target).is_err() {
            bail!(UserError::with(
                N_(
                    "%s cannot be read or is not a file, so it cannot be replaced; nothing was changed"
                ),
                [target.display().to_string()]
            ));
        }
    }
    let is_next = |path: &PathBuf| {
        let mut next = next.iter();
        next.any(|n| n.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
    };
    Ok(replaceable(m).into_iter().filter(is_next).collect())
}

/// Put back files of `m` that are missing, from `payload` (the same files the
/// install used, from Big Game Mode's cache), and with [`Changed::Replace`]
/// the binaries that are not the ones placed. Each of those becomes what a
/// removal puts back: it is what the game has now, and the file it had before
/// can be of an older version of the game. A changed config holds the user's
/// settings and stays; so does a link.
///
/// # Errors
/// Returns an error, with nothing placed, if a payload does not match the
/// manifest or a folder of the game's is not there. A file that then cannot
/// be placed is in [`Repaired::failed`].
pub fn repair_files(
    state_dir: &Path,
    m: &Manifest,
    payload: &[PlannedFile],
    changed: Changed,
) -> Result<Repaired> {
    if !m.install_root.is_dir() {
        bail!(UserError::with(
            N_("the game's folder %s is not there; nothing was changed"),
            [m.install_root.display().to_string()]
        ));
    }
    // Everything checked before anything is placed.
    let mut done = Repaired::default();
    let mut todo = Vec::new();
    for (path, state) in verify(m) {
        match state {
            FileState::Intact | FileState::Edited => continue,
            FileState::Missing | FileState::Original => {}
            FileState::Changed => {
                if changed == Changed::Leave || !is_replaceable(m, &path) {
                    done.changed.push(path);
                    continue;
                }
            }
        }
        let (at, entry) = m
            .entries
            .iter()
            .enumerate()
            .find(|(_, e)| e.path == path)
            .context("entry vanished")?;
        let src = payload
            .iter()
            .find(|p| p.path == path)
            .with_context(|| format!("no payload for {}", path.display()))?;
        if sha256_file(&src.source)? != entry.sha256 {
            bail!(UserError::with(
                N_("the cached copy of %s is not what was installed"),
                [path.display().to_string()]
            ));
        }
        // Only a folder the install itself created is made again; any other
        // is the game's, and its absence means the game is not what the
        // manifest describes.
        let rel_dir = path.parent().unwrap_or_else(|| Path::new(""));
        let ours = |d: &PathBuf| rel_dir.starts_with(d);
        let target = as_spelled(resolve_inside(&m.install_root, &path)?)?;
        let parent = target.parent().context("target has no folder")?;
        if !parent.is_dir() && !m.created_dirs.iter().any(ours) {
            bail!(UserError::with(
                N_("the game's folder %s is not there; nothing was changed"),
                [parent.display().to_string()]
            ));
        }
        todo.push((at, target, src.source.clone(), state));
    }
    let mut m = m.clone();
    let folder = edited_folder(state_dir, &m.game_key);
    for (at, target, source, state) in todo {
        let path = m.entries[at].path.clone();
        match place_again(state_dir, &mut m, at, &target, &source, state, &folder) {
            Ok(original) => {
                done.originals.extend(original);
                done.placed.push(path);
            }
            Err(e) => {
                tracing::warn!(target: "graphics", file = %target.display(),
                    error = %format!("{e:#}"), "not put back");
                done.failed.push((path, crate::error::describe(&e)));
            }
        }
    }
    Ok(done)
}

/// Put `source` at `target` for the entry `at` of `m`. A file in `state`
/// [`FileState::Changed`] is copied into `folder` and recorded as what a
/// removal puts back; where the original it stands in for is, is returned.
fn place_again(
    state_dir: &Path,
    m: &mut Manifest,
    at: usize,
    target: &Path,
    source: &Path,
    state: FileState,
    folder: &Path,
) -> Result<Option<PathBuf>> {
    let path = m.entries[at].path.clone();
    let in_folder = |d: &&PathBuf| path.parent().is_some_and(|p| p.starts_with(d));
    for d in m.created_dirs.iter().filter(in_folder) {
        let dir = resolve_inside(&m.install_root, d)?;
        if !dir.is_dir() {
            std::fs::create_dir(&dir).with_context(|| format!("create {}", dir.display()))?;
        }
    }
    if state != FileState::Changed {
        let original = m.entries[at].replaced.as_ref();
        let there = original.filter(|_| state != FileState::Missing);
        place(source, target, there.map(|b| b.sha256.as_str()))?;
        return Ok(None);
    }
    let now = hash_if_present(target)?.context("the changed file is gone")?;
    let taken = back_up(state_dir, target, &path, folder, now.clone())?;
    let taken_copy = taken.path.clone();
    let earlier = m.entries[at].replaced.replace(taken);
    let original = earlier.as_ref().map(|b| b.path.clone());
    if let Some(copy) = &original {
        list_kept(state_dir, m, &[(path, copy.clone())]);
    }
    // Saved before the file goes: cut short here, a removal finds it in its
    // place, as recorded.
    let placed = m
        .save(state_dir)
        .and_then(|()| place(source, target, Some(&now)));
    if let Err(e) = placed {
        // The changed file is still in the game: what a removal puts back is
        // the original again.
        m.entries[at].replaced = earlier;
        if let Err(unsaved) = m.save(state_dir) {
            tracing::warn!(target: "graphics", game = %m.game_key,
                error = %format!("{unsaved:#}"), "the record still names the changed file's copy");
            let why = crate::error::describe(&e);
            return Err(with_copies(why, original.iter().map(PathBuf::as_path))
                .caused_by(e)
                .into());
        }
        let _ = std::fs::remove_file(taken_copy);
        return Err(e);
    }
    Ok(original)
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "moves what the tests move")]
mod tests {
    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        state: PathBuf,
        game: PathBuf,
        payload: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let game = dir.path().join("game");
        let payload = dir.path().join("payload");
        for d in [&state, &game, &payload] {
            std::fs::create_dir_all(d).unwrap();
        }
        Fixture {
            _dir: dir,
            state,
            game,
            payload,
        }
    }

    fn g(fx: &Fixture) -> Game<'_> {
        Game {
            key: "g",
            root: &fx.game,
            process: Some("Game.exe"),
            title: Some("Game"),
        }
    }

    fn src() -> Source {
        Source {
            component: "optiscaler".into(),
            backend: "optiscaler".into(),
            version: "1".into(),
            url: None,
            archive_sha256: None,
        }
    }

    fn planned(fx: &Fixture, rel: &str, bytes: &[u8], kind: FileKind) -> PlannedFile {
        let source = fx.payload.join(rel.replace('/', "_"));
        std::fs::write(&source, bytes).unwrap();
        PlannedFile {
            path: rel.into(),
            source,
            kind,
        }
    }

    fn read(p: &Path) -> Vec<u8> {
        std::fs::read(p).unwrap()
    }

    #[test]
    fn apply_backs_up_replaces_and_remove_puts_everything_back() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original dxgi").unwrap();
        let files = [
            planned(&fx, "dxgi.dll", b"optiscaler dxgi", FileKind::Binary),
            planned(&fx, "OptiScaler.ini", b"[Upscalers]", FileKind::Config),
            planned(
                &fx,
                "D3D12_Optiscaler/D3D12Core.dll",
                b"core",
                FileKind::Binary,
            ),
        ];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        assert_eq!(m.state, State::Installed);
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"optiscaler dxgi");
        assert!(fx.game.join("D3D12_Optiscaler/D3D12Core.dll").is_file());
        assert_eq!(
            verify(&m)
                .iter()
                .filter(|(_, s)| *s == FileState::Intact)
                .count(),
            3
        );
        let backup = m.entries[0].replaced.as_ref().unwrap();
        assert_eq!(read(&backup.path), b"original dxgi");

        let out = remove(&fx.state, "g").unwrap();
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original dxgi");
        assert!(!fx.game.join("OptiScaler.ini").exists());
        assert!(
            !fx.game.join("D3D12_Optiscaler").exists(),
            "created folder removed"
        );
        assert!(out.contains(&FileOutcome::Restored("dxgi.dll".into())));
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
        assert!(
            !fx.state.join("g").exists(),
            "nothing of the game is left in the state"
        );
    }

    #[test]
    fn a_binary_changed_by_someone_else_is_left_alone_on_removal() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::write(fx.game.join("dxgi.dll"), b"reshade installed later").unwrap();
        let out = remove(&fx.state, "g").unwrap();
        let [FileOutcome::KeptChanged(path, Some(copy))] = &out[..] else {
            panic!("{out:?}");
        };
        assert_eq!(path, Path::new("dxgi.dll"));
        assert_eq!(read(copy), b"original");
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"reshade installed later");
    }

    #[test]
    fn an_edited_config_is_kept_as_a_copy_before_it_is_removed() {
        let fx = fixture();
        let files = [planned(&fx, "OptiScaler.ini", b"a=1", FileKind::Config)];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::write(fx.game.join("OptiScaler.ini"), b"a=2 (user)").unwrap();
        let out = remove(&fx.state, "g").unwrap();
        let FileOutcome::EditedCopyKept(_, copy) = &out[0] else {
            panic!("{out:?}")
        };
        assert_eq!(read(copy), b"a=2 (user)");
        assert!(!fx.game.join("OptiScaler.ini").exists());
        // The kept copy keeps its folder.
        assert!(copy.is_file());
    }

    #[test]
    fn a_file_deleted_by_a_game_update_gets_its_original_back() {
        let fx = fixture();
        std::fs::write(fx.game.join("winmm.dll"), b"original").unwrap();
        apply(
            &fx.state,
            &g(&fx),
            src(),
            &[planned(&fx, "winmm.dll", b"ours", FileKind::Binary)],
            &[],
        )
        .unwrap();
        std::fs::remove_file(fx.game.join("winmm.dll")).unwrap();
        assert_eq!(
            remove(&fx.state, "g").unwrap(),
            [FileOutcome::WasMissing("winmm.dll".into())]
        );
        assert_eq!(read(&fx.game.join("winmm.dll")), b"original");
    }

    #[test]
    fn an_original_whose_folder_is_gone_is_kept_and_the_rest_undone() {
        let fx = fixture();
        std::fs::create_dir(fx.game.join("plugin")).unwrap();
        std::fs::write(fx.game.join("plugin/ffx.dll"), b"original ffx").unwrap();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let files = [
            planned(&fx, "plugin/ffx.dll", b"ours", FileKind::Binary),
            planned(&fx, "dxgi.dll", b"ours too", FileKind::Binary),
        ];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // A game update takes the whole folder out.
        std::fs::remove_dir_all(fx.game.join("plugin")).unwrap();
        let out = remove(&fx.state, "g").unwrap();
        let FileOutcome::OriginalKept(rel, copy) = &out[0] else {
            panic!("{out:?}")
        };
        assert_eq!(rel, Path::new("plugin/ffx.dll"));
        assert_eq!(read(copy), b"original ffx");
        assert_eq!(out[1], FileOutcome::Restored("dxgi.dll".into()));
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original");
        assert!(!fx.game.join("plugin").exists());
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
        assert_eq!(
            kept(&fx.state)
                .iter()
                .map(|k| k.copy.clone())
                .collect::<Vec<_>>(),
            std::slice::from_ref(copy)
        );
        // Update and Apply changes go on from there.
        apply(&fx.state, &g(&fx), src(), &files[1..], &[]).unwrap();
    }

    #[test]
    fn a_failure_while_placing_rolls_back_what_was_already_placed() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        // The checks pass (the target does not exist yet), but nothing can be
        // created in a read-only folder: the failure comes after dxgi.dll has
        // already been placed.
        let ro = fx.game.join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        let files = [
            planned(&fx, "dxgi.dll", b"ours", FileKind::Binary),
            planned(&fx, "ro/nvngx.dll", b"ours", FileKind::Binary),
        ];
        let err = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap_err();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(format!("{err:#}").contains("rolled back"), "{err:#}");
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original");
        assert!(!ro.join("nvngx.dll").exists());
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
    }

    #[test]
    fn a_target_that_cannot_exist_fails_before_anything_changes() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        std::fs::write(fx.game.join("blocker"), b"a file, not a folder").unwrap();
        std::fs::create_dir(fx.game.join("winmm.dll")).unwrap();
        for bad in ["blocker/nvngx.dll", "winmm.dll"] {
            let files = [
                planned(&fx, "dxgi.dll", b"ours", FileKind::Binary),
                planned(&fx, bad, b"ours", FileKind::Binary),
            ];
            assert!(apply(&fx.state, &g(&fx), src(), &files, &[]).is_err());
            assert_eq!(read(&fx.game.join("dxgi.dll")), b"original");
            assert!(!fx.state.join("g").exists(), "{bad}: no backup either");
        }
    }

    #[test]
    fn an_apply_that_cannot_be_recorded_leaves_no_backup() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let backups = Manifest::backup_dir(&fx.state, "g");
        std::fs::create_dir_all(&backups).unwrap();
        let mode = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(fx.state.join("g"), mode).unwrap();
        };
        mode(0o555);
        let applied = apply(&fx.state, &g(&fx), src(), &files, &[]);
        mode(0o755);
        assert!(applied.is_err());
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original");
        assert_eq!(std::fs::read_dir(&backups).unwrap().count(), 0);
    }

    #[test]
    fn a_folder_another_record_has_files_in_is_refused() {
        let fx = fixture();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let first = Game {
            key: "steam-1",
            ..g(&fx)
        };
        apply(&fx.state, &first, src(), &files, &[]).unwrap();
        let again = || apply(&fx.state, &g(&fx), src(), &files, &[]);
        assert!(again().is_err());
        // Nor when that record is of a newer version.
        let path = Manifest::path(&fx.state, "steam-1");
        let ours = std::fs::read(&path).unwrap();
        let text = String::from_utf8(ours.clone()).unwrap();
        std::fs::write(&path, text.replace("\"schema\": 1", "\"schema\": 2")).unwrap();
        assert!(again().is_err());
        assert!(!fx.state.join("g").exists());
        std::fs::write(&path, ours).unwrap();
        remove(&fx.state, "steam-1").unwrap();
        again().unwrap();
    }

    #[test]
    fn an_apply_cut_short_is_rolled_back_by_recover() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let mut m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // Pretend the process died after placing but before committing.
        m.state = State::Applying;
        m.save(&fx.state).unwrap();
        std::fs::write(fx.game.join(".dxgi.dll.bigame-new"), b"half").unwrap();
        let done = recover(&fx.state).unwrap();
        assert_eq!(done.len(), 1);
        assert!(done[0].1.is_ok());
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original");
        assert!(!fx.game.join(".dxgi.dll.bigame-new").exists());
    }

    #[test]
    fn nothing_escapes_the_game_folder() {
        let fx = fixture();
        std::os::unix::fs::symlink(&fx.payload, fx.game.join("bin")).unwrap();
        for rel in ["../outside.dll", "/etc/x.dll", "bin/dxgi.dll"] {
            let f = PlannedFile {
                path: rel.into(),
                source: planned(&fx, "x.dll", b"x", FileKind::Binary).source,
                kind: FileKind::Binary,
            };
            assert!(
                apply(&fx.state, &g(&fx), src(), &[f], &[]).is_err(),
                "{rel}"
            );
        }
        assert!(!fx.payload.join("dxgi.dll").exists());
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
    }

    #[test]
    fn a_symlink_under_the_temporary_name_is_not_written_through() {
        let fx = fixture();
        let victim = fx.payload.join("victim.txt");
        std::fs::write(&victim, b"keep me").unwrap();
        std::os::unix::fs::symlink(&victim, fx.game.join(".dxgi.dll.bigame-new")).unwrap();
        let f = planned(&fx, "dxgi.dll", b"new dll", FileKind::Binary);
        apply(&fx.state, &g(&fx), src(), &[f], &[]).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep me");
        let placed = fx.game.join("dxgi.dll");
        assert!(
            !std::fs::symlink_metadata(&placed)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&placed).unwrap(), b"new dll");
    }

    #[test]
    fn a_second_apply_and_duplicate_slots_are_refused() {
        let fx = fixture();
        let a = planned(&fx, "dxgi.dll", b"a", FileKind::Binary);
        let b = PlannedFile {
            path: "DXGI.dll".into(),
            ..a.clone()
        };
        assert!(apply(&fx.state, &g(&fx), src(), &[a.clone(), b], &[]).is_err());
        apply(&fx.state, &g(&fx), src(), std::slice::from_ref(&a), &[]).unwrap();
        assert!(apply(&fx.state, &g(&fx), src(), &[a], &[]).is_err());
    }

    #[test]
    fn a_log_the_component_writes_is_removed_with_it_but_a_pre_existing_one_is_not() {
        let fx = fixture();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let logs = [PathBuf::from("OptiScaler.log")];
        apply(&fx.state, &g(&fx), src(), &files, &logs).unwrap();
        std::fs::write(fx.game.join("OptiScaler.log"), b"run log").unwrap();
        remove(&fx.state, "g").unwrap();
        assert!(!fx.game.join("OptiScaler.log").exists());
        assert_eq!(
            read(&fx.state.join("g/last-run/OptiScaler.log")),
            b"run log"
        );

        // A log that was there before the install is not ours.
        std::fs::write(fx.game.join("OptiScaler.log"), b"someone else's").unwrap();
        let m = apply(&fx.state, &g(&fx), src(), &files, &logs).unwrap();
        assert!(m.generated.is_empty());
        remove(&fx.state, "g").unwrap();
        assert_eq!(read(&fx.game.join("OptiScaler.log")), b"someone else's");
    }

    #[test]
    fn a_file_rewritten_after_a_status_read_is_hashed_again() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("dxgi.dll");
        std::fs::write(&f, b"one").unwrap();
        let first = hash_for_status(&f).unwrap().unwrap();
        assert_eq!(hash_for_status(&f).unwrap().unwrap(), first, "remembered");
        // Replaced the way a tool or a game update replaces a file: a new
        // file renamed over it (new inode), same size.
        let tmp = dir.path().join("new");
        std::fs::write(&tmp, b"two").unwrap();
        std::fs::rename(&tmp, &f).unwrap();
        assert_ne!(hash_for_status(&f).unwrap().unwrap(), first);
        std::fs::remove_file(&f).unwrap();
        assert!(hash_for_status(&f).unwrap().is_none());
    }

    #[test]
    fn repair_puts_back_only_what_is_missing() {
        let fx = fixture();
        let files = [
            planned(&fx, "dxgi.dll", b"ours", FileKind::Binary),
            planned(&fx, "OptiScaler.ini", b"cfg", FileKind::Config),
        ];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::remove_file(fx.game.join("dxgi.dll")).unwrap();
        std::fs::write(fx.game.join("OptiScaler.ini"), b"user edit").unwrap();
        assert_eq!(
            repair_files(&fx.state, &m, &files, Changed::Leave)
                .unwrap()
                .placed,
            [PathBuf::from("dxgi.dll")]
        );
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"ours");
        assert_eq!(read(&fx.game.join("OptiScaler.ini")), b"user edit");
    }

    #[test]
    fn a_changed_binary_is_replaced_only_when_asked() {
        let fx = fixture();
        let dll = fx.game.join("dxgi.dll");
        std::fs::write(&dll, b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::write(&dll, b"reshade").unwrap();

        let left = repair_files(&fx.state, &m, &files, Changed::Leave).unwrap();
        assert_eq!(left.changed, [PathBuf::from("dxgi.dll")]);
        assert_eq!(read(&dll), b"reshade");

        let done = repair_files(&fx.state, &m, &files, Changed::Replace).unwrap();
        assert_eq!(done.placed, [PathBuf::from("dxgi.dll")]);
        assert_eq!(read(&dll), b"ours");
        assert_eq!(read(&done.originals[0]), b"original");

        std::fs::write(&dll, b"reshade 2").unwrap();
        let m = Manifest::load(&fx.state, "g").unwrap().unwrap();
        let out = rollback(&fx.state, &m, Changed::Replace).unwrap();
        let [FileOutcome::ChangedCopyKept(_, copy)] = out.as_slice() else {
            panic!("{out:?}");
        };
        assert_eq!(read(copy), b"reshade 2");
        assert_eq!(read(&dll), b"reshade", "what the repair replaced");
        assert_eq!(kept(&fx.state).len(), 2);
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
    }

    #[test]
    fn a_game_updates_files_outlive_a_repair() {
        let fx = fixture();
        std::fs::write(fx.game.join("ffx.dll"), b"ffx 1").unwrap();
        let files = ["ffx.dll", "dxgi.dll"].map(|n| planned(&fx, n, b"ours", FileKind::Binary));
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // The update brings a newer one, and one the game did not have.
        std::fs::write(fx.game.join("ffx.dll"), b"ffx 2").unwrap();
        std::fs::write(fx.game.join("dxgi.dll"), b"the game's own now").unwrap();
        let done = repair_files(&fx.state, &m, &files, Changed::Replace).unwrap();
        assert_eq!(done.placed.len(), 2);
        assert_eq!(read(&fx.game.join("ffx.dll")), b"ours");
        remove(&fx.state, "g").unwrap();
        assert_eq!(read(&fx.game.join("ffx.dll")), b"ffx 2");
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"the game's own now");
        let [older] = kept(&fx.state).try_into().unwrap();
        assert_eq!(read(&older.copy), b"ffx 1");
        assert_eq!(done.originals, [older.copy]);
    }

    #[test]
    fn the_exact_original_back_is_no_ones_change() {
        let fx = fixture();
        let dll = fx.game.join("dxgi.dll");
        std::fs::write(&dll, b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // Steam's file check.
        std::fs::write(&dll, b"original").unwrap();
        assert_eq!(verify(&m)[0].1, FileState::Original);
        assert!(replaceable(&m).is_empty());
        let done = repair_files(&fx.state, &m, &files, Changed::Leave).unwrap();
        assert_eq!(done.placed, [PathBuf::from("dxgi.dll")]);
        assert!(kept(&fx.state).is_empty());
        assert_eq!(
            remove(&fx.state, "g").unwrap(),
            [FileOutcome::Restored("dxgi.dll".into())]
        );
        assert_eq!(read(&dll), b"original");
    }

    #[test]
    fn a_change_in_another_letter_case_is_seen() {
        let fx = fixture();
        let names = |fx: &Fixture| -> Vec<_> {
            let dir = std::fs::read_dir(&fx.game).unwrap();
            dir.map(|e| e.unwrap().file_name()).collect()
        };
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::remove_file(fx.game.join("dxgi.dll")).unwrap();
        std::fs::write(fx.game.join("DXGI.dll"), b"theirs").unwrap();
        assert_eq!(replaceable(&m), [PathBuf::from("dxgi.dll")]);
        repair_files(&fx.state, &m, &files, Changed::Replace).unwrap();
        assert_eq!(names(&fx), ["DXGI.dll"]);
        assert_eq!(read(&fx.game.join("DXGI.dll")), b"ours");
        let m = Manifest::load(&fx.state, "g").unwrap().unwrap();
        assert_eq!(verify(&m)[0].1, FileState::Intact);

        // Beside ours: which one the game loads is not guessed.
        std::fs::write(fx.game.join("dxgi.dll"), b"another").unwrap();
        assert!(replaced_by(&m, &["Dxgi.dll".into()]).is_err());
        std::fs::remove_file(fx.game.join("dxgi.dll")).unwrap();
        assert!(replaced_by(&m, &["Dxgi.dll".into()]).unwrap().is_empty());
        remove(&fx.state, "g").unwrap();
        assert_eq!(names(&fx), ["DXGI.dll"]);
        assert_eq!(read(&fx.game.join("DXGI.dll")), b"theirs");
    }

    #[test]
    fn a_file_that_came_meanwhile_stays() {
        let fx = fixture();
        let new = planned(&fx, "x.dll", b"ours", FileKind::Binary).source;
        let target = fx.game.join("dxgi.dll");
        std::fs::write(&target, b"theirs").unwrap();
        let other = manifest::sha256_bytes(b"original");
        for there in [None, Some(other.as_str())] {
            let err = place(&new, &target, there).unwrap_err();
            assert!(err.to_string().contains("meanwhile"), "{err:#}");
            assert_eq!(read(&target), b"theirs");
        }
        assert_eq!(std::fs::read_dir(&fx.game).unwrap().count(), 1);
        let theirs = manifest::sha256_bytes(b"theirs");
        place(&new, &target, Some(&theirs)).unwrap();
        assert_eq!(read(&target), b"ours");
    }

    #[test]
    fn a_repair_says_what_it_did_beside_what_failed() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        let shut = fx.game.join("shut");
        std::fs::create_dir(&shut).unwrap();
        let files = ["shut/ffx.dll", "dxgi.dll"].map(|n| planned(&fx, n, b"x", FileKind::Binary));
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        for f in &files {
            std::fs::remove_file(fx.game.join(&f.path)).unwrap();
        }
        let set = |mode| {
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set(0o555);
        let done = repair_files(&fx.state, &m, &files, Changed::Leave).unwrap();
        set(0o755);
        assert_eq!(done.placed, [PathBuf::from("dxgi.dll")]);
        assert_eq!(done.failed.len(), 1);
        assert_eq!(done.failed[0].0, Path::new("shut/ffx.dll"));
    }

    #[test]
    fn a_failed_repair_still_restores_the_original() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        let dll = fx.game.join("dxgi.dll");
        std::fs::write(&dll, b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::write(&dll, b"reshade").unwrap();
        let set = |mode| {
            std::fs::set_permissions(&fx.game, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set(0o555);
        let done = repair_files(&fx.state, &m, &files, Changed::Replace).unwrap();
        set(0o755);
        assert_eq!(done.failed.len(), 1);
        assert_eq!(read(&dll), b"reshade");
        let m = Manifest::load(&fx.state, "g").unwrap().unwrap();
        assert_eq!(replaceable(&m), [PathBuf::from("dxgi.dll")]);
        rollback(&fx.state, &m, Changed::Replace).unwrap();
        assert_eq!(read(&dll), b"original");
        let [copy] = kept(&fx.state).try_into().unwrap();
        assert_eq!(read(&copy.copy), b"reshade");
    }

    #[test]
    fn a_file_written_during_a_restore_stays() {
        let fx = fixture();
        let dll = fx.game.join("dxgi.dll");
        std::fs::write(&dll, b"the update's").unwrap();
        for there in [None, Some(manifest::sha256_bytes(b"reshade"))] {
            let err = restore_or_remove(&dll, None, there.as_deref()).unwrap_err();
            assert!(err.to_string().contains("meanwhile"), "{err:#}");
            assert_eq!(read(&dll), b"the update's");
        }
        restore_or_remove(&dll, None, Some(&manifest::sha256_bytes(b"the update's"))).unwrap();
        assert!(!dll.exists());
        restore_or_remove(&dll, None, None).unwrap();
    }

    #[test]
    fn what_cannot_be_replaced_stops_an_update_first() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::create_dir(fx.game.join("Folder.dll")).unwrap();
        let shut = fx.game.join("shut.dll");
        std::fs::write(&shut, b"theirs").unwrap();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        for name in ["folder.dll", "shut.dll"] {
            assert!(replaced_by(&m, &[name.into()]).is_err(), "{name}");
        }
        assert!(replaced_by(&m, &["new.dll".into()]).unwrap().is_empty());
    }

    #[test]
    fn a_damaged_backup_is_never_restored() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let m = apply(
            &fx.state,
            &g(&fx),
            src(),
            &[planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)],
            &[],
        )
        .unwrap();
        std::fs::write(&m.entries[0].replaced.as_ref().unwrap().path, b"corrupt").unwrap();
        assert!(remove(&fx.state, "g").is_err());
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"ours", "left as it was");
        assert!(
            Manifest::load(&fx.state, "g").unwrap().is_some(),
            "kept for a retry"
        );
    }

    #[test]
    fn a_file_that_cannot_go_back_does_not_hold_up_the_rest() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        let shut = fx.game.join("shut");
        std::fs::create_dir(&shut).unwrap();
        for name in ["winmm.dll", "dxgi.dll", "shut/ffx.dll"] {
            std::fs::write(fx.game.join(name), format!("original {name}")).unwrap();
        }
        let files = [
            planned(&fx, "winmm.dll", b"ours", FileKind::Binary),
            planned(&fx, "shut/ffx.dll", b"ours too", FileKind::Binary),
            planned(&fx, "dxgi.dll", b"ours as well", FileKind::Binary),
            planned(&fx, "new/OptiScaler.ini", b"a=1", FileKind::Config),
        ];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        let backup = m.entries[0].replaced.as_ref().unwrap().path.clone();
        std::fs::write(&backup, b"corrupt").unwrap();
        let set = |mode| {
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set(0o555);
        let err = format!("{:#}", remove(&fx.state, "g").unwrap_err());
        set(0o755);
        assert!(err.contains("winmm.dll, shut/ffx.dll"), "{err}");
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original dxgi.dll");
        assert!(!fx.game.join("new").exists());
        let left = Manifest::load(&fx.state, "g").unwrap().unwrap();
        assert_eq!(left.entries, m.entries[..2]);
        assert!(left.created_dirs.is_empty());

        // The next Restore finishes, and touches nothing it already put back.
        std::fs::write(&backup, b"original winmm.dll").unwrap();
        std::fs::write(fx.game.join("dxgi.dll"), b"a game update").unwrap();
        remove(&fx.state, "g").unwrap();
        for name in ["winmm.dll", "shut/ffx.dll"] {
            let original = format!("original {name}");
            assert_eq!(read(&fx.game.join(name)), original.as_bytes());
        }
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"a game update");
        assert!(!fx.state.join("g").exists());
    }

    #[test]
    fn an_original_comes_back_with_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let fx = fixture();
        let game_file = fx.game.join("dxgi.dll");
        std::fs::write(&game_file, b"original").unwrap();
        std::fs::set_permissions(&game_file, std::fs::Permissions::from_mode(0o755)).unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        remove(&fx.state, "g").unwrap();
        let mode = std::fs::metadata(&game_file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn a_game_folder_that_is_not_there_is_never_read_as_all_files_missing() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // The library's drive is not mounted, or the game moved away.
        let away = fx.game.with_file_name("away");
        std::fs::rename(&fx.game, &away).unwrap();
        let err = remove(&fx.state, "g").unwrap_err();
        assert!(format!("{err:#}").contains("is not there"), "{err:#}");
        assert!(!fx.game.exists(), "nothing made where the game was");
        assert!(Manifest::load(&fx.state, "g").unwrap().is_some(), "kept");
        assert_eq!(read(&away.join("dxgi.dll")), b"ours");
    }

    #[test]
    fn repair_makes_again_only_folders_the_install_created() {
        let fx = fixture();
        std::fs::create_dir(fx.game.join("bin")).unwrap();
        let files = [
            planned(&fx, "bin/dxgi.dll", b"ours", FileKind::Binary),
            planned(&fx, "made/x.dll", b"x", FileKind::Binary),
        ];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        assert_eq!(m.created_dirs, [PathBuf::from("made")]);
        // A folder of the game's gone: nothing is placed, nor made.
        std::fs::remove_dir_all(fx.game.join("bin")).unwrap();
        std::fs::remove_dir_all(fx.game.join("made")).unwrap();
        assert!(repair_files(&fx.state, &m, &files, Changed::Leave).is_err());
        assert!(!fx.game.join("bin").exists() && !fx.game.join("made").exists());
        // Its own folder is made again.
        std::fs::create_dir(fx.game.join("bin")).unwrap();
        repair_files(&fx.state, &m, &files, Changed::Leave).unwrap();
        assert_eq!(read(&fx.game.join("made/x.dll")), b"x");
        assert_eq!(read(&fx.game.join("bin/dxgi.dll")), b"ours");
    }

    #[test]
    fn a_file_already_there_in_another_letter_case_is_the_one_replaced() {
        let fx = fixture();
        std::fs::write(fx.game.join("AMD_FidelityFX_DX12.dll"), b"the game's").unwrap();
        let files = [planned(
            &fx,
            "amd_fidelityfx_dx12.dll",
            b"ours",
            FileKind::Binary,
        )];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        let names: Vec<String> = std::fs::read_dir(&fx.game)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["AMD_FidelityFX_DX12.dll"],
            "no second file beside it"
        );
        assert_eq!(m.entries[0].path, PathBuf::from("AMD_FidelityFX_DX12.dll"));
        assert!(m.entries[0].replaced.is_some(), "backed up");
        remove(&fx.state, "g").unwrap();
        assert_eq!(
            read(&fx.game.join("AMD_FidelityFX_DX12.dll")),
            b"the game's"
        );

        // Two spellings already: which one the game loads is not guessed.
        std::fs::write(fx.game.join("amd_fidelityfx_dx12.dll"), b"another").unwrap();
        assert!(apply(&fx.state, &g(&fx), src(), &files, &[]).is_err());
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
    }

    #[test]
    fn a_link_where_a_file_was_placed_is_left_alone_and_the_rest_is_undone() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        std::fs::create_dir(fx.game.join("bin")).unwrap();
        let files = [
            planned(&fx, "bin/OptiScaler.ini", b"cfg", FileKind::Config),
            planned(&fx, "dxgi.dll", b"ours", FileKind::Binary),
        ];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // A mod manager links the folder elsewhere.
        let elsewhere = fx.payload.join("bin-elsewhere");
        std::fs::rename(fx.game.join("bin"), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, fx.game.join("bin")).unwrap();
        let out = remove(&fx.state, "g").unwrap();
        assert!(out.contains(&FileOutcome::Unreachable("bin/OptiScaler.ini".into())));
        assert!(out.contains(&FileOutcome::Restored("dxgi.dll".into())));
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original");
        assert_eq!(
            read(&elsewhere.join("OptiScaler.ini")),
            b"cfg",
            "not followed"
        );
        // What is behind the link may still be OptiScaler: the game stays
        // recorded as changed, with that file alone.
        let left = Manifest::load(&fx.state, "g").unwrap().unwrap();
        assert_eq!(left.state, State::Installed);
        assert_eq!(
            left.entries
                .iter()
                .map(|e| e.path.clone())
                .collect::<Vec<_>>(),
            [PathBuf::from("bin/OptiScaler.ini")]
        );
        // The folder is a folder again: the next Restore finishes.
        std::fs::remove_file(fx.game.join("bin")).unwrap();
        std::fs::rename(&elsewhere, fx.game.join("bin")).unwrap();
        assert_eq!(
            remove(&fx.state, "g").unwrap(),
            [FileOutcome::Removed("bin/OptiScaler.ini".into())]
        );
        assert!(!fx.game.join("bin/OptiScaler.ini").exists());
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
    }

    #[test]
    fn a_link_in_place_of_the_file_itself_ends_the_record() {
        let fx = fixture();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // A mod manager deployed its own dxgi.dll as a link: nothing of
        // Big Game Mode's is left there to keep a record of.
        std::fs::remove_file(fx.game.join("dxgi.dll")).unwrap();
        std::os::unix::fs::symlink(fx.payload.join("dxgi.dll"), fx.game.join("dxgi.dll")).unwrap();
        assert_eq!(
            remove(&fx.state, "g").unwrap(),
            [FileOutcome::KeptChanged("dxgi.dll".into(), None)]
        );
        assert!(Manifest::load(&fx.state, "g").unwrap().is_none());
    }

    #[test]
    fn a_backup_folder_from_the_same_second_is_never_shared() {
        let fx = fixture();
        // Originals an earlier removal kept, in folders named after the
        // seconds this apply may start in.
        let now = crate::unix_now();
        let backups = Manifest::backup_dir(&fx.state, "g");
        for at in now..now + 10 {
            std::fs::create_dir_all(backups.join(at.to_string())).unwrap();
            std::fs::write(backups.join(at.to_string()).join("dxgi.dll"), b"kept").unwrap();
        }
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        assert!(m.started_at >= now + 10, "{}", m.started_at);
        let backup = m.entries[0].replaced.as_ref().unwrap();
        assert!(
            backup
                .path
                .starts_with(backups.join(m.started_at.to_string()))
        );
        remove(&fx.state, "g").unwrap();
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"original");
        for at in now..now + 10 {
            assert_eq!(
                read(&backups.join(at.to_string()).join("dxgi.dll")),
                b"kept"
            );
        }
        assert!(!backups.join(m.started_at.to_string()).exists());
    }

    #[test]
    fn edited_configs_two_removals_keep_are_never_written_over() {
        let fx = fixture();
        let files = [planned(&fx, "OptiScaler.ini", b"a=1", FileKind::Config)];
        let mut copies = Vec::new();
        for edit in [b"a=2", b"a=3"] {
            apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
            std::fs::write(fx.game.join("OptiScaler.ini"), edit).unwrap();
            let out = remove(&fx.state, "g").unwrap();
            let [FileOutcome::EditedCopyKept(_, copy)] = out.as_slice() else {
                panic!("{out:?}")
            };
            copies.push(copy.clone());
        }
        assert_ne!(copies[0], copies[1]);
        assert_eq!(read(&copies[0]), b"a=2");
        assert_eq!(read(&copies[1]), b"a=3");
    }

    #[test]
    fn a_games_lock_keeps_a_second_change_waiting() {
        let fx = fixture();
        let first = lock(&fx.state, "g").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let state = fx.state.clone();
        let waiter = std::thread::spawn(move || {
            let _second = lock(&state, "g").unwrap();
            tx.send(()).unwrap();
        });
        // Another game is not held up.
        drop(lock(&fx.state, "other").unwrap());
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "a second lock of one game was given while the first was held"
        );
        drop(first);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        waiter.join().unwrap();
        // Not a folder a removal or the recovery takes for a game's.
        assert!(Manifest::load(&fx.state, ".locks").unwrap().is_none());
        assert!(lock(&fx.state, "../g").is_err());
    }

    #[test]
    fn what_is_kept_after_a_removal_is_listed() {
        let fx = fixture();
        std::fs::write(fx.game.join("dxgi.dll"), b"original").unwrap();
        let files = [
            planned(&fx, "dxgi.dll", b"ours", FileKind::Binary),
            planned(&fx, "OptiScaler.ini", b"a=1", FileKind::Config),
        ];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::write(fx.game.join("dxgi.dll"), b"reshade").unwrap();
        std::fs::write(fx.game.join("OptiScaler.ini"), b"a=2").unwrap();
        remove(&fx.state, "g").unwrap();
        let kept = kept(&fx.state);
        assert_eq!(kept.len(), 2, "{kept:?}");
        let original = kept
            .iter()
            .find(|k| k.file == Path::new("dxgi.dll"))
            .unwrap();
        assert_eq!(read(&original.copy), b"original");
        assert_eq!(original.title.as_deref(), Some("Game"));
        assert!(
            kept.iter()
                .any(|k| k.file == Path::new("OptiScaler.ini") && read(&k.copy) == b"a=2")
        );
    }

    #[test]
    fn a_second_restore_leaves_what_the_first_one_kept() {
        let fx = fixture();
        let names = ["dxgi.dll", "ffx.dll"];
        for name in names {
            std::fs::write(fx.game.join(name), b"original").unwrap();
        }
        let files = names.map(|name| planned(&fx, name, b"ours", FileKind::Binary));
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::write(fx.game.join("dxgi.dll"), b"reshade").unwrap();
        // The original of the other cannot be read this once.
        let backup = &m.entries[1].replaced.as_ref().unwrap().path;
        std::fs::write(backup, b"unreadable").unwrap();
        let err = remove(&fx.state, "g").unwrap_err().to_string();
        let [first] = kept(&fx.state).try_into().unwrap();
        assert!(err.contains("ffx.dll"), "{err}");
        assert!(err.contains(&first.copy.display().to_string()), "{err}");

        std::fs::write(backup, b"original").unwrap();
        remove(&fx.state, "g").unwrap();
        assert_eq!(read(&fx.game.join("ffx.dll")), b"original");
        assert_eq!(kept(&fx.state), std::slice::from_ref(&first));
        assert_eq!(read(&first.copy), b"original");
        assert!(!backup.exists());
    }

    #[test]
    fn a_damaged_list_of_kept_copies_is_set_aside() {
        let fx = fixture();
        let files = [planned(&fx, "OptiScaler.ini", b"a=1", FileKind::Config)];
        apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        std::fs::write(fx.game.join("OptiScaler.ini"), b"a=2").unwrap();
        std::fs::write(kept_path(&fx.state), b"[{\"copy\": \"/where/it/is").unwrap();
        remove(&fx.state, "g").unwrap();
        assert_eq!(kept(&fx.state).len(), 1);
        let aside: Vec<Vec<u8>> = std::fs::read_dir(&fx.state)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("kept.json.damaged-")
            })
            .map(|e| read(&e.path()))
            .collect();
        assert_eq!(aside, [b"[{\"copy\": \"/where/it/is"]);
    }

    #[test]
    fn repair_leaves_what_it_cannot_read() {
        let fx = fixture();
        let files = [
            planned(&fx, "dxgi.dll", b"ours", FileKind::Binary),
            planned(&fx, "nvngx.dll", b"ours too", FileKind::Binary),
        ];
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        // Another tool's: a folder and a link where the files were.
        std::fs::remove_file(fx.game.join("dxgi.dll")).unwrap();
        std::fs::create_dir(fx.game.join("dxgi.dll")).unwrap();
        std::fs::remove_file(fx.game.join("nvngx.dll")).unwrap();
        std::os::unix::fs::symlink("/elsewhere.dll", fx.game.join("nvngx.dll")).unwrap();
        assert!(verify(&m).iter().all(|(_, s)| *s == FileState::Changed));
        let done = repair_files(&fx.state, &m, &files, Changed::Replace).unwrap();
        assert!(done.placed.is_empty(), "{done:?}");
        assert_eq!(done.changed.len(), m.entries.len());
        assert!(fx.game.join("nvngx.dll").is_symlink());
    }

    #[test]
    fn the_games_own_settings_stay_recorded_until_they_are_put_back() {
        let fx = fixture();
        let files = [planned(&fx, "dxgi.dll", b"ours", FileKind::Binary)];
        let mut m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        let change = super::super::ingame::SettingChange {
            file: fx.payload.join("pfx/user.reg"),
            key: r"Software\Game".into(),
            value: "XESS".into(),
            set: 3,
            original: Some(0),
        };
        m.settings = vec![change.clone()];
        m.save(&fx.state).unwrap();
        // An update's removal: the files go, the setting's record stays.
        remove(&fx.state, "g").unwrap();
        assert!(!fx.game.join("dxgi.dll").exists());
        let left = Manifest::load(&fx.state, "g").unwrap().unwrap();
        assert!(left.settings_only());
        assert_eq!(left.settings, std::slice::from_ref(&change));
        // The next apply takes the record over, settings and all.
        let m = apply(&fx.state, &g(&fx), src(), &files, &[]).unwrap();
        assert_eq!(m.settings, [change]);
        assert_eq!(read(&fx.game.join("dxgi.dll")), b"ours");
    }
}
