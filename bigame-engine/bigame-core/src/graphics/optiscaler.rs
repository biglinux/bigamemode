//! `OptiScaler`: getting a release, configuring it for one game, and reading
//! back whether it is working.
//!
//! `OptiScaler` (github.com/optiscaler/OptiScaler, GPL-3.0) sits between a
//! game and its upscaler: it takes the upscaler the game already supports
//! (DLSS, `XeSS` or FSR — the *input*) and runs another in its place (the
//! *output*), and can add frame generation. It is loaded by the game as a
//! proxy DLL — normally `dxgi.dll`, which Proton already loads natively from
//! the game folder — with its settings in `OptiScaler.ini` beside it.
//!
//! Big Game Mode never ships it. A release is downloaded from the project's own
//! GitHub releases when the user asks for it, checked against a known SHA-256
//! (or the digest GitHub publishes for a newer release), unpacked into
//! Big Game Mode's cache once, and copied from there into each game through
//! [`super::transaction`], which backs up whatever it replaces.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::manifest::{self, FileKind, check_relative, sha256_file};
use super::transaction::PlannedFile;
use crate::error::UserError;
use crate::text::N_;

/// Component id used in manifests and the cache.
pub const COMPONENT: &str = "optiscaler";

/// Largest archive accepted.
const MAX_ARCHIVE: u64 = 300 << 20;
/// Largest total size an archive may unpack to.
const MAX_UNPACKED: u64 = 1 << 30;

/// One `OptiScaler` release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// Git tag (`v0.9.4`).
    pub tag: String,
    /// Version (`0.9.4`).
    pub version: String,
    /// Release asset file name.
    pub asset: String,
    /// SHA-256 of the asset.
    pub sha256: String,
    /// Size of the asset in bytes.
    pub size: u64,
    /// Publication date (`YYYY-MM-DD`).
    pub published: String,
}

impl Release {
    /// The release Big Game Mode was tested with — the version a profile gets
    /// unless the user picks another. Hash and size as published by GitHub
    /// for the asset (`sha256:` digest), checked against a download.
    #[must_use]
    pub fn recommended() -> Self {
        Self {
            tag: "v0.9.4".into(),
            version: "0.9.4".into(),
            asset: "Optiscaler_0.9.4-final.20260718._MM.7z".into(),
            sha256: "575cb4df866116093df75af607e37fd70e10f5163e0f23fd5c804142e80ef0ad".into(),
            size: 55_016_448,
            published: "2026-07-18".into(),
        }
    }

    /// Download URL on the project's GitHub releases.
    #[must_use]
    pub fn url(&self) -> String {
        format!(
            "https://github.com/optiscaler/OptiScaler/releases/download/{}/{}",
            self.tag, self.asset
        )
    }
}

/// Every usable stable release in the GitHub API response for
/// `repos/optiscaler/OptiScaler/releases`, newest first.
///
/// The asset is found by extension, not by name (its suffix changes between
/// releases), and must be the only `.7z`. Only a release that GitHub marks
/// as neither a draft nor a pre-release, and whose asset carries a SHA-256
/// digest, is accepted — without a published digest there is nothing to
/// check a download against. One that fails these checks is left out, not
/// guessed at.
///
/// # Errors
/// Returns an error if the response is not a JSON list of releases.
pub fn parse_releases(json: &str) -> Result<Vec<Release>> {
    let list: Vec<ApiRelease> = serde_json::from_str(json).context("GitHub releases JSON")?;
    let mut out: Vec<Release> = list
        .into_iter()
        .filter_map(|r| release_from_api(r).ok())
        .collect();
    out.sort_by(|a, b| compare_versions(&b.version, &a.version));
    out.dedup_by(|a, b| a.version == b.version);
    Ok(out)
}

/// Order two release versions (`0.9.4`, `0.10.0`, `0.9.2a`) by their numeric
/// parts, then by the rest.
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn parts(v: &str) -> Vec<(u64, String)> {
        v.trim_start_matches('v')
            .split(['.', '-'])
            .map(|p| {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                (
                    digits.parse().unwrap_or(0),
                    p[digits.len()..].to_ascii_lowercase(),
                )
            })
            .collect()
    }
    parts(a).cmp(&parts(b))
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    assets: Vec<ApiAsset>,
}

fn release_from_api(api: ApiRelease) -> Result<Release> {
    ensure!(
        !api.draft && !api.prerelease,
        "{} is not a stable release",
        api.tag_name
    );
    let archives: Vec<&ApiAsset> = api
        .assets
        .iter()
        .filter(|a| {
            Path::new(&a.name)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("7z"))
        })
        .collect();
    ensure!(
        archives.len() == 1,
        "expected one .7z asset in {}, found {}",
        api.tag_name,
        archives.len()
    );
    let a = archives[0];
    let sha = a
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .with_context(|| format!("{} has no SHA-256 digest to check against", a.name))?;
    ensure!(
        a.name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "unexpected asset name {:?}",
        a.name
    );
    Ok(Release {
        version: api.tag_name.trim_start_matches('v').to_owned(),
        tag: api.tag_name,
        asset: a.name.clone(),
        sha256: sha.to_ascii_lowercase(),
        size: a.size,
        published: api
            .published_at
            .unwrap_or_default()
            .chars()
            .take(10)
            .collect(),
    })
}

/// Big Game Mode's cache for `OptiScaler` releases, shared by every game.
#[must_use]
pub fn cache_dir() -> PathBuf {
    crate::paths::cache_home().join("bigame-mode/graphics/optiscaler")
}

/// A release that is in the cache, checked and unpacked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cached {
    /// The release.
    pub release: Release,
    /// Where it was unpacked.
    pub dir: PathBuf,
    /// Where it was downloaded from.
    pub url: String,
    /// Unix time of the download.
    pub downloaded_at: u64,
    /// License of `OptiScaler` itself; bundled components carry their own
    /// licenses in the release's `Licenses/` folder.
    pub license: String,
    /// SHA-256 of every unpacked file, by its path in the release: checked
    /// each time the copy is used, so a file deleted or damaged since is
    /// unpacked again instead of being placed in a game, or missed for good.
    #[serde(default)]
    pub files: std::collections::BTreeMap<String, String>,
}

impl Cached {
    /// The manifest source for installs from this release.
    #[must_use]
    pub fn source(&self) -> manifest::Source {
        manifest::Source {
            component: COMPONENT.into(),
            backend: super::backend::Backend::OptiScaler.id().into(),
            version: self.release.version.clone(),
            url: Some(self.url.clone()),
            archive_sha256: Some(self.release.sha256.clone()),
        }
    }
}

/// Whether `name` is a plain file name: no directory part, not hidden, so
/// joining it to a cache directory stays in that directory.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\'])
}

fn record_path(cache: &Path, release: &Release) -> PathBuf {
    cache.join(&release.version).join("release.json")
}

/// The cached copy of `release`, if it is there, is the same release, and
/// every file in it is as it was unpacked.
#[must_use]
pub fn cached(cache: &Path, release: &Release) -> Option<Cached> {
    let text = std::fs::read_to_string(record_path(cache, release)).ok()?;
    let c: Cached = serde_json::from_str(&text).ok()?;
    if c.release.sha256 != release.sha256 || !c.files.contains_key("OptiScaler.dll") {
        return None;
    }
    let intact = c.files.iter().all(|(rel, sha)| {
        let path = c.dir.join(rel);
        std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            && sha256_file(&path).is_ok_and(|h| h == *sha)
    });
    if !intact {
        tracing::warn!(target: "graphics", version = %release.version,
            "the cached OptiScaler release changed since it was unpacked; unpacking it again");
    }
    intact.then_some(c)
}

/// SHA-256 of every file under `dir`, by its path relative to it.
fn hash_tree(dir: &Path) -> Result<std::collections::BTreeMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            let e = e?;
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                let rel = e.path().strip_prefix(dir)?.to_string_lossy().into_owned();
                out.insert(rel, sha256_file(&e.path())?);
            }
        }
    }
    Ok(out)
}

/// Hold the lock of one release's cache folder until the file returned is
/// dropped: two fetches of a release at once (two pages, a page and a
/// profile) would share its download and its unpacked folder.
fn lock(dir: &Path) -> Result<std::fs::File> {
    let f = lock_file(dir).with_context(|| format!("lock {}", dir.display()))?;
    manifest::flock(&f, libc::LOCK_EX).with_context(|| format!("lock {}", dir.display()))?;
    Ok(f)
}

fn lock_file(dir: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))
}

/// Keep every release in `cache` until the file returned is dropped: a change
/// takes one from it and records it in the game's manifest only at the end.
///
/// # Errors
/// Returns an error if the cache folder cannot be made or locked.
pub fn hold(cache: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(cache).with_context(|| format!("create {}", cache.display()))?;
    let f = std::fs::File::open(cache).with_context(|| format!("open {}", cache.display()))?;
    manifest::flock(&f, libc::LOCK_SH).with_context(|| format!("lock {}", cache.display()))?;
    Ok(f)
}

/// The cache for [`prune_cache`] alone, until the file returned is dropped;
/// `None` while a change holds it ([`hold`]).
#[must_use]
pub fn hold_alone(cache: &Path) -> Option<std::fs::File> {
    let f = std::fs::File::open(cache).ok()?;
    manifest::flock(&f, libc::LOCK_EX | libc::LOCK_NB).ok()?;
    Some(f)
}

/// The cached copy of version `version`, whatever release it came from —
/// how a game's installed version is found again without the network.
#[must_use]
pub fn cached_version(cache: &Path, version: &str) -> Option<Cached> {
    if version.is_empty() || version.contains(['/', '\\']) || version.starts_with('.') {
        return None;
    }
    let text = std::fs::read_to_string(cache.join(version).join("release.json")).ok()?;
    let c: Cached = serde_json::from_str(&text).ok()?;
    (c.release.version == version && c.dir.join("OptiScaler.dll").is_file()).then_some(c)
}

/// Check an archive listing before anything is extracted.
///
/// `verbose` is `bsdtar -tvf` output (for entry types), `names` is
/// `bsdtar -tf` output (one name per line, as stored). Both list the same
/// entries in the same order. Only regular files and directories with plain
/// relative names are accepted: no absolute paths, no `..`, no symlinks,
/// hard links or devices.
///
/// # Errors
/// Returns an error naming the first entry that is not acceptable.
pub fn check_listing(verbose: &str, names: &str) -> Result<Vec<PathBuf>> {
    let kinds: Vec<char> = verbose.lines().filter_map(|l| l.chars().next()).collect();
    let names: Vec<&str> = names.lines().collect();
    ensure!(
        kinds.len() == names.len() && !names.is_empty(),
        "archive listing is inconsistent ({} types, {} names)",
        kinds.len(),
        names.len()
    );
    let mut out = Vec::with_capacity(names.len());
    for (kind, name) in kinds.into_iter().zip(names) {
        let rel = Path::new(name.trim_end_matches('/'));
        check_relative(rel).with_context(|| format!("archive entry {name:?}"))?;
        match kind {
            '-' | 'd' => out.push(rel.to_path_buf()),
            other => bail!("archive entry {name:?} is not a plain file or folder (type {other:?})"),
        }
    }
    Ok(out)
}

/// The total size `bsdtar -tvf` lists (its fifth column, as `ls -l`), or
/// `None` when a line does not read as one.
fn listed_size(verbose: &str) -> Option<u64> {
    verbose
        .lines()
        .map(|l| l.split_whitespace().nth(4)?.parse::<u64>().ok())
        .try_fold(0u64, |total, size| total.checked_add(size?))
}

pub(super) fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("run {program}"))?;
    ensure!(
        out.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Unpack `archive` into `dest` (which must not exist), checking its listing
/// first and what was written after.
///
/// `bsdtar` (libarchive, which pacman itself depends on) reads the 7-Zip
/// format `OptiScaler` is released in. It is given argument vectors, never a
/// shell line, and told not to restore owners or permissions.
///
/// # Errors
/// Returns an error — and removes anything partly written — if the listing
/// or the result is not acceptable or `bsdtar` fails.
pub fn extract_safely(archive: &Path, dest: &Path) -> Result<()> {
    extract_up_to(archive, dest, MAX_UNPACKED, listed_size)
}

/// [`extract_safely`] with its size limit, and what reads the size an archive
/// says it unpacks to: an archive can say less than it holds.
#[expect(clippy::disallowed_methods, reason = "kept: an unpacked folder")]
fn extract_up_to(
    archive: &Path,
    dest: &Path,
    max: u64,
    listed: fn(&str) -> Option<u64>,
) -> Result<()> {
    ensure!(!dest.exists(), "{} already exists", dest.display());
    let verbose = run("bsdtar", &["-tvf".as_ref(), archive.as_os_str()])?;
    let names = run("bsdtar", &["-tf".as_ref(), archive.as_os_str()])?;
    check_listing(&verbose, &names)?;
    // The sizes it lists, checked before anything is written; what was
    // written is checked again after.
    if let Some(listed) = listed(&verbose) {
        ensure!(listed <= max, "archive lists {listed} bytes");
    }
    let tmp = dest.with_extension("unpacking");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let result = (|| -> Result<()> {
        run(
            "bsdtar",
            &[
                "-xf".as_ref(),
                archive.as_os_str(),
                "-C".as_ref(),
                tmp.as_os_str(),
                "--no-same-owner".as_ref(),
                "--no-same-permissions".as_ref(),
            ],
        )?;
        // What was written, not only what was listed.
        let mut total = 0u64;
        let mut stack = vec![tmp.clone()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir)?.flatten() {
                let ft = e.file_type()?;
                if ft.is_dir() {
                    stack.push(e.path());
                } else if ft.is_file() {
                    total += e.metadata()?.len();
                } else {
                    bail!("unpacked {} is not a plain file", e.path().display());
                }
            }
        }
        ensure!(total <= max, "archive unpacks to {total} bytes");
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    result
}

/// Download `release` into the cache, check it, and unpack it — or return
/// the copy already there.
///
/// `curl` (which pacman also depends on) is run with an argument vector:
/// HTTPS only, following redirects only to HTTPS (GitHub serves assets from
/// its CDN), failing on HTTP errors, and refusing more than the expected
/// size. The file is hashed before anything else looks at it.
///
/// # Errors
/// Returns an error if the download fails or does not match the release.
pub fn fetch(cache: &Path, release: &Release) -> Result<Cached> {
    fetch_with(cache, release, &|part, url| {
        run("curl", &download_args(&release.size.to_string(), part, url)).map(drop)
    })
}

/// [`fetch`], with `get` to download a URL to a file.
fn fetch_with(
    cache: &Path,
    release: &Release,
    get: &dyn Fn(&Path, &str) -> Result<()>,
) -> Result<Cached> {
    if let Some(c) = cached(cache, release) {
        return Ok(c);
    }
    ensure!(
        release.size <= MAX_ARCHIVE,
        "release asset is {} bytes",
        release.size
    );
    ensure!(
        plain_name(&release.version) && plain_name(&release.asset),
        "release {:?} has an unusable name ({:?})",
        release.tag,
        release.asset
    );
    let dir = cache.join(&release.version);
    std::fs::create_dir_all(&dir)?;
    let _lock = lock(&dir)?;
    // Another fetch may have finished while this one waited.
    if let Some(c) = cached(cache, release) {
        return Ok(c);
    }
    let url = release.url();
    let archive = dir.join(&release.asset);
    // The archive is kept beside what it unpacked to: a damaged copy is
    // unpacked again from it, once it still hashes as published.
    if archive.is_file() && check_hash(release, &archive).is_ok() {
        tracing::info!(target: "graphics", version = %release.version,
            "unpacking the kept OptiScaler archive again");
    } else {
        download(release, &url, &dir, &archive, get)?;
    }
    let unpacked = dir.join("files");
    match std::fs::remove_dir_all(&unpacked) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", unpacked.display())),
    }
    extract_safely(&archive, &unpacked)?;
    let c = Cached {
        release: release.clone(),
        files: hash_tree(&unpacked)?,
        dir: unpacked,
        url,
        downloaded_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        license: "GPL-3.0".into(),
    };
    crate::whole_file::save(
        &record_path(cache, release),
        serde_json::to_string_pretty(&c)?,
    )?;
    tracing::info!(target: "graphics", version = %release.version, "OptiScaler downloaded and verified");
    Ok(c)
}

/// Download `release` from `url` to `archive`, checked by its hash before
/// it is given that name.
#[expect(clippy::disallowed_methods, reason = "kept: a download, checked first")]
fn download(
    release: &Release,
    url: &str,
    dir: &Path,
    archive: &Path,
    get: &dyn Fn(&Path, &str) -> Result<()>,
) -> Result<()> {
    let part = dir.join("download.part");
    match std::fs::remove_file(&part) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", part.display())),
    }
    tracing::info!(target: "graphics", %url, "downloading OptiScaler");
    get(&part, url)?;
    if let Err(e) = check_hash(release, &part) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, archive)?;
    Ok(())
}

/// What `curl` is run with to download `url` to `part`, refusing more than
/// `size` bytes.
fn download_args<'a>(size: &'a str, part: &'a Path, url: &'a str) -> [&'a std::ffi::OsStr; 20] {
    [
        // First, or it is ignored: no ~/.curlrc may change what this does.
        "--disable".as_ref(),
        "--fail".as_ref(),
        "--silent".as_ref(),
        "--show-error".as_ref(),
        "--location".as_ref(),
        "--proto".as_ref(),
        "=https".as_ref(),
        "--proto-redir".as_ref(),
        "=https".as_ref(),
        "--max-filesize".as_ref(),
        size.as_ref(),
        // A stalled server fails the download instead of hanging it.
        "--connect-timeout".as_ref(),
        "20".as_ref(),
        "--speed-limit".as_ref(),
        "1024".as_ref(),
        "--speed-time".as_ref(),
        "60".as_ref(),
        "--output".as_ref(),
        part.as_os_str(),
        url.as_ref(),
    ]
}

/// Refuse a file that is not the asset `release` publishes.
fn check_hash(release: &Release, file: &Path) -> Result<()> {
    let got = sha256_file(file)?;
    ensure!(
        got == release.sha256,
        UserError::with(
            N_("download does not match %s: SHA-256 %s"),
            [release.tag.clone(), got]
        )
    );
    Ok(())
}

/// Remove from the cache the releases no install needs, and return the bytes
/// freed.
///
/// A release stays when its version is in `keep` (installed in a game, or
/// the one Go back returns to) or it was downloaded less than `recent` ago
/// (an Apply that has fetched it but not yet recorded it); it stays whole,
/// archive included, which Repair unpacks again from. Every other complete
/// release goes, unless a fetch holds its lock. A folder that is not a
/// complete release (a download in progress) is left alone. Go back to a
/// release removed here downloads it again and checks it, so pruning costs a
/// download, never an install.
#[must_use]
pub fn prune_cache(cache: &Path, keep: &[String], recent: std::time::Duration) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let Ok(dir) = std::fs::read_dir(cache) else {
        return 0;
    };
    let mut freed = 0;
    for e in dir.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let version = e.file_name().to_string_lossy().into_owned();
        let Some(c) = cached_version(cache, &version) else {
            continue;
        };
        if keep.contains(&version) || now.saturating_sub(c.downloaded_at) < recent.as_secs() {
            continue;
        }
        let Some(_lock) = try_lock(&e.path()) else {
            continue;
        };
        let size = tree_size(&e.path());
        if std::fs::remove_dir_all(e.path()).is_ok() {
            freed += size;
        }
    }
    freed
}

/// [`lock`] without waiting: `None` while a fetch holds the folder.
fn try_lock(dir: &Path) -> Option<std::fs::File> {
    let f = lock_file(dir).ok()?;
    manifest::flock(&f, libc::LOCK_EX | libc::LOCK_NB).ok()?;
    Some(f)
}

fn tree_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => total += e.metadata().map_or(0, |m| m.len()),
                _ => {}
            }
        }
    }
    total
}

/// The value of `key` in `[section]` of an ini text (the first uncommented
/// occurrence), compared case-insensitively as `OptiScaler` does.
#[must_use]
pub fn get_ini(text: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(name) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            inside = name.trim().eq_ignore_ascii_case(section);
            continue;
        }
        if !inside || t.starts_with(';') || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            return Some(v.trim().to_owned());
        }
    }
    None
}

/// Set `key` in `[section]` of an ini text, keeping everything else —
/// comments, order, the user's other settings — as it was.
///
/// The key is replaced where it is (the first uncommented occurrence in that
/// section), added at the end of the section if absent, and the section is
/// appended if missing. Keys and sections compare case-insensitively, as
/// `OptiScaler`'s ini reader does.
#[must_use]
pub fn set_ini(text: &str, section: &str, key: &str, value: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let header = |l: &str| {
        let t = l.trim();
        (t.starts_with('[') && t.ends_with(']')).then(|| t[1..t.len() - 1].trim().to_owned())
    };
    let start = lines
        .iter()
        .position(|l| header(l).is_some_and(|h| h.eq_ignore_ascii_case(section)));
    let new_line = format!("{key}={value}");
    match start {
        None => {
            if lines.last().is_some_and(|l| !l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(format!("[{section}]"));
            lines.push(new_line);
        }
        Some(s) => {
            let end = lines[s + 1..]
                .iter()
                .position(|l| header(l).is_some())
                .map_or(lines.len(), |i| s + 1 + i);
            let existing = (s + 1..end).find(|&i| {
                let t = lines[i].trim_start();
                !t.starts_with(';')
                    && !t.starts_with('#')
                    && t.split_once('=')
                        .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
            });
            if let Some(i) = existing {
                lines[i] = new_line;
            } else {
                // After the last non-blank line of the section.
                let at = (s + 1..end)
                    .rev()
                    .find(|&i| !lines[i].trim().is_empty())
                    .map_or(s + 1, |i| i + 1);
                lines.insert(at, new_line);
            }
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// The graphics API the game renders with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Api {
    /// Direct3D 11.
    Dx11,
    /// Direct3D 12.
    Dx12,
    /// Vulkan.
    Vulkan,
}

/// Which of the game's own upscalers `OptiScaler` takes over — the one to
/// select in the game's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    /// The game's DLSS. On AMD and Intel the game hides it unless it is told
    /// the GPU is NVIDIA, so this enables `OptiScaler`'s spoofing.
    Dlss,
    /// The game's `XeSS`.
    Xess,
    /// The game's FSR 2/3.
    Fsr,
}

impl Input {
    /// Its name, as the game's menu shows it.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Dlss => "DLSS",
            Self::Xess => "XeSS",
            Self::Fsr => "FSR",
        }
    }
}

/// What `OptiScaler` runs in place of the game's upscaler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Output {
    /// AMD FSR through `OptiScaler`'s FSR 3.1 backend, which runs FSR 4 on
    /// RDNA 3 and 4 (`Fsr4Update`) and FSR 3.1 elsewhere.
    Fsr,
    /// Intel `XeSS` (the release's `libxess`).
    Xess,
    /// NVIDIA DLSS — NVIDIA GPUs only, with the game's own DLSS runtime.
    Dlss,
}

/// Frame generation through `OptiScaler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameGen {
    /// None.
    Off,
    /// `OptiFG`: generated from the upscaler's inputs, output by FSR frame
    /// generation.
    OptiFgFsr,
}

/// How `OptiScaler` is set up for one game.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the GPU and the game, each read on its own"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
    /// DLL slot it loads through (`dxgi.dll`).
    pub proxy: String,
    /// The game's API.
    pub api: Api,
    /// The game's upscaler to take over.
    pub input: Input,
    /// What to run instead.
    pub output: Output,
    /// Frame generation.
    pub frame_gen: FrameGen,
    /// Whether the GPU is NVIDIA (spoofing is never needed then).
    pub nvidia: bool,
    /// Whether the GPU runs DLSS (an RTX card). `OptiScaler` turns its DLSS
    /// path on for *any* NVIDIA GPU when the game ships `nvngx_dlss.dll`
    /// (`dllmain.cpp`, v0.9.4); on a GTX the driver refuses DLSS and the game
    /// exits at start. So on NVIDIA without DLSS it is turned off, and
    /// `OptiScaler` takes the path it takes on AMD and Intel.
    #[serde(default)]
    pub dlss: bool,
    /// Show `OptiScaler`'s FSR 4 watermark, which says whether FSR 4 really
    /// runs or fell back to FSR 3 — for validation.
    pub watermark: bool,
    /// The game ships its own `libxess.dll` beside the executable. It is
    /// never replaced: `OptiScaler` runs `XeSS` with the game's copy.
    #[serde(default)]
    pub game_xess: bool,
}

/// The ini settings for `o`, as `(section, key, value)`.
///
/// Everything not listed stays at the release's `auto`. Two are always set:
/// the log goes to a file at info level — that file is how Big Game Mode knows
/// `OptiScaler` really loaded and what it runs — and `OptiScaler` does not
/// check the internet for updates from inside the game: updates are
/// Big Game Mode's, and the user's decision.
#[must_use]
pub fn ini_settings(o: &Options) -> Vec<(&'static str, &'static str, String)> {
    let mut s = vec![
        ("Log", "LogToFile", "true".to_owned()),
        ("Log", "LogLevel", "2".to_owned()),
        ("Hotfix", "CheckForUpdate", "false".to_owned()),
    ];
    let backend = match o.output {
        Output::Fsr => match o.api {
            // Vulkan's own FSR 3.1 backend, with the runtime that is placed
            // for it (`amd_fidelityfx_vk.dll`).
            Api::Dx12 | Api::Vulkan => "fsr31",
            // Through D3D12 interop, which is what reaches FSR 4; the DX12
            // runtimes are placed for it.
            Api::Dx11 => "fsr31_12",
        },
        Output::Xess => match o.api {
            Api::Dx11 => "xess_12",
            Api::Dx12 | Api::Vulkan => "xess",
        },
        Output::Dlss => "dlss",
    };
    let key = match o.api {
        Api::Dx11 => "Dx11Upscaler",
        Api::Dx12 => "Dx12Upscaler",
        Api::Vulkan => "VulkanUpscaler",
    };
    s.push(("Upscalers", key, backend.to_owned()));
    // DLSS inputs are hidden by the game on AMD/Intel unless the GPU is
    // reported as NVIDIA. For XeSS or FSR inputs, spoofing only risks sending
    // the game down NVIDIA code paths, so it is turned off.
    let spoof = o.input == Input::Dlss && !o.nvidia;
    s.push(("Spoofing", "Dxgi", spoof.to_string()));
    if o.nvidia && !o.dlss {
        s.push(("DLSS", "Enabled", "false".to_owned()));
    }
    if o.watermark && o.output == Output::Fsr {
        s.push(("FSR", "Fsr4EnableWatermark", "true".to_owned()));
    }
    // OptiFG is a DirectX 12 frame generator: its runtime is placed only for
    // a DX12 game, and it is switched on only there.
    match (o.frame_gen, o.api) {
        (FrameGen::Off, _) | (FrameGen::OptiFgFsr, Api::Dx11 | Api::Vulkan) => {
            s.push(("FrameGen", "Enabled", "false".to_owned()));
        }
        (FrameGen::OptiFgFsr, Api::Dx12) => {
            s.push(("FrameGen", "Enabled", "true".to_owned()));
            s.push(("FrameGen", "FGInput", "upscaler".to_owned()));
            s.push(("FrameGen", "FGOutput", "fsrfg".to_owned()));
        }
    }
    s
}

/// Release files `o` needs, beside `OptiScaler.dll` and its ini.
///
/// The smallest set that works: the game's own upscaler DLLs are left alone
/// unless the output needs a newer one (`OptiScaler` hooks whichever
/// `libxess.dll` the game has loaded, so `XeSS` *input* needs none), the
/// game's own `libxess.dll` is never replaced (Intel's license allows no
/// modification, and `OptiScaler` uses the game's), and the
/// `D3D12_Optiscaler` Agility SDK copy — licensed by Microsoft for Windows
/// only, and of no use under VKD3D-Proton, which implements D3D12 — is
/// never copied.
#[must_use]
pub fn release_files(o: &Options) -> Vec<&'static str> {
    let mut f = Vec::new();
    match (o.output, o.api) {
        (Output::Fsr, Api::Vulkan) => f.push("amd_fidelityfx_vk.dll"),
        (Output::Fsr, _) => {
            f.push("amd_fidelityfx_dx12.dll");
            f.push("amd_fidelityfx_upscaler_dx12.dll");
        }
        (Output::Xess, Api::Dx11) if o.game_xess => f.push("libxess_dx11.dll"),
        (Output::Xess, Api::Dx11) => f.extend(["libxess.dll", "libxess_dx11.dll"]),
        (Output::Xess, _) if o.game_xess => {}
        (Output::Xess, _) => f.push("libxess.dll"),
        (Output::Dlss, _) => {}
    }
    if o.frame_gen == FrameGen::OptiFgFsr && o.api == Api::Dx12 {
        f.push("amd_fidelityfx_dx12.dll");
        f.push("amd_fidelityfx_framegeneration_dx12.dll");
    }
    if o.input == Input::Dlss && !o.nvidia {
        f.extend(["fakenvapi.dll", "fakenvapi.ini"]);
    }
    f.sort_unstable();
    f.dedup();
    f
}

/// One `key = value` of an ini, with its section.
pub type IniValue = (String, String, String);

/// Every setting in an ini text, the first of each key in its section.
fn ini_values(text: &str) -> Vec<IniValue> {
    let mut out: Vec<IniValue> = Vec::new();
    let mut section = String::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(name) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            name.trim().clone_into(&mut section);
            continue;
        }
        if t.starts_with(';') || t.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let (k, v) = (k.trim(), v.trim());
            let seen = out
                .iter()
                .any(|(s, key, _)| s.eq_ignore_ascii_case(&section) && key.eq_ignore_ascii_case(k));
            if !k.is_empty() && !seen {
                out.push((section.clone(), k.to_owned(), v.to_owned()));
            }
        }
    }
    out
}

/// The settings `edited` (an `OptiScaler.ini` as the game left it) has that
/// `installed` (the one Big Game Mode placed) does not have, or has with
/// another value: what the user changed in `OptiScaler`'s overlay, which
/// saves to its ini. Layout, comments and case are not changes.
#[must_use]
pub fn ini_edits(installed: &str, edited: &str) -> Vec<IniValue> {
    ini_values(edited)
        .into_iter()
        .filter(|(s, k, v)| get_ini(installed, s, k).is_none_or(|old| !old.eq_ignore_ascii_case(v)))
        .collect()
}

/// The files to place for `o` from a cached release: `OptiScaler.dll` under
/// its slot name, a configured `OptiScaler.ini` (written to `staging`), and
/// [`release_files`]. Paths are relative to the install folder, in
/// `exe_dir_rel` (where the game's executable is).
///
/// `carry` is what the user changed in the ini that is being replaced
/// ([`ini_edits`]): it is kept in the new one, except the settings
/// Big Game Mode owns ([`ini_settings`]), which follow the choice.
///
/// # Errors
/// Returns an error if the release lacks a needed file or the ini cannot be
/// written.
pub fn payload(
    cached: &Cached,
    o: &Options,
    exe_dir_rel: &Path,
    staging: &Path,
    carry: &[IniValue],
) -> Result<Vec<PlannedFile>> {
    check_relative(&exe_dir_rel.join(&o.proxy))?;
    let mut files = vec![PlannedFile {
        path: exe_dir_rel.join(&o.proxy),
        source: cached.dir.join("OptiScaler.dll"),
        kind: FileKind::Binary,
    }];
    let base = std::fs::read_to_string(cached.dir.join("OptiScaler.ini"))
        .context("the release's OptiScaler.ini")?;
    let owned = ini_settings(o);
    let users = carry
        .iter()
        .filter(|(s, k, _)| {
            !owned
                .iter()
                .any(|(os, ok, _)| os.eq_ignore_ascii_case(s) && ok.eq_ignore_ascii_case(k))
        })
        .fold(base, |text, (sec, key, val)| set_ini(&text, sec, key, val));
    let ini = owned.into_iter().fold(users, |text, (sec, key, val)| {
        set_ini(&text, sec, key, &val)
    });
    std::fs::create_dir_all(staging)?;
    let ini_path = staging.join("OptiScaler.ini");
    std::fs::write(&ini_path, ini)?;
    files.push(PlannedFile {
        path: exe_dir_rel.join("OptiScaler.ini"),
        source: ini_path,
        kind: FileKind::Config,
    });
    for name in release_files(o) {
        let source = cached.dir.join(name);
        ensure!(source.is_file(), "the release has no {name}");
        let kind = if Path::new(name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("ini"))
        {
            FileKind::Config
        } else {
            FileKind::Binary
        };
        files.push(PlannedFile {
            path: exe_dir_rel.join(name),
            source,
            kind,
        });
    }
    Ok(files)
}

/// What `OptiScaler`'s log says about one run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogFindings {
    /// `OptiScaler v… loaded`.
    pub version: Option<String>,
    /// The slot it said it loaded as (`dxgi.dll`).
    pub working_as: Option<String>,
    /// `Running on Wine …`.
    pub wine: bool,
    /// Upscaler backends it created (`fsr31`, `xess`, …), in order.
    pub upscalers: Vec<String>,
    /// The FSR 4 line: `RDNA4: true, RDNA3: false, Fsr4Update: true`.
    pub fsr4: Option<String>,
    /// Whether AMD's FSR 4 runtime (`amdxcffx64.dll`) was loaded: `Some(true)`
    /// for `amdxcffx64 loaded from …`, `Some(false)` for `Failed to load
    /// amdxcffx64.dll` — after which `OptiScaler` goes on with FSR 3.1. `None`
    /// when it did not try.
    pub amdxcffx64: Option<bool>,
    /// Lines that say something failed.
    pub errors: Vec<String>,
    /// Whether its frame generation runs, from the latest line that says:
    /// `Some(true)` when a frame generator worked on the game's frames
    /// (`FSRFG_Dx12::…`, `XeFG_Dx12::…`), `Some(false)` when it could not
    /// start one (`Can't init FG Feature`: on the lab laptop the user's ini
    /// asked for FSR-FG with its runtime DLL not in the game folder), `None`
    /// when the log says neither.
    pub frame_generation: Option<bool>,
}

impl LogFindings {
    /// The backend in use now: the last one created.
    #[must_use]
    pub fn current_upscaler(&self) -> Option<&str> {
        self.upscalers.last().map(String::as_str)
    }

    /// `Some(3)` when the log proves the `fsr31` backend runs FSR 3.1;
    /// `None` when it does not settle it. Never 4.
    ///
    /// FSR 4 needs `Fsr4Update: true` *and* AMD's runtime loaded
    /// (`FSR4Upgrade.cpp`): without either, the backend is FSR 3.1 — that much
    /// the log proves. The reverse does not hold: the runtime loaded is not
    /// FSR 4 running (Proton's own `amdxcffx64.dll` has been reported to run
    /// the FSR 3 model on RDNA 4), and `OptiScaler` logs the model it picks only
    /// at debug level. Only its on-screen watermark says, so Big Game Mode
    /// never claims FSR 4 from a log.
    #[must_use]
    pub fn fsr_generation(&self) -> Option<u8> {
        if !self.current_upscaler()?.starts_with("fsr31") {
            return None;
        }
        let fsr4_off = self
            .fsr4
            .as_deref()
            .is_some_and(|l| l.contains("Fsr4Update: false"));
        (fsr4_off || self.amdxcffx64 == Some(false)).then_some(3)
    }
}

/// Read `OptiScaler.log`.
///
/// Lines look like `[HH:MM:SS.ffffff] [I] <function> <message>`. Matching is
/// on the messages `OptiScaler` v0.9.4 writes (`dllmain.cpp`,
/// `NVNGX_DLSS_Dx12.cpp`, `FSR4Upgrade.cpp`), not on the functions.
#[must_use]
pub fn read_log(text: &str) -> LogFindings {
    let mut f = LogFindings::default();
    for line in text.lines() {
        if let Some(rest) = line.split("OptiScaler v").nth(1)
            && line.contains(" loaded")
            && f.version.is_none()
        {
            f.version = rest.split_whitespace().next().map(str::to_owned);
        }
        if line.contains("Running on Wine") {
            f.wine = true;
        }
        if let Some(rest) = line.split("OptiScaler working as ").nth(1) {
            f.working_as = rest
                .split(|c: char| c == ',' || c.is_whitespace())
                .next()
                .map(str::to_owned);
        }
        if let Some(rest) = line.split("Creating new ").nth(1)
            && let Some(name) = rest
                .strip_suffix(" upscaler")
                .or_else(|| rest.split_once(" upscaler").map(|(n, _)| n))
        {
            f.upscalers.push(name.trim().to_owned());
        }
        if line.contains("Fsr4Update:") {
            f.fsr4 = line.find("RDNA4:").map(|i| line[i..].trim().to_owned());
        }
        if line.contains("amdxcffx64 loaded") {
            f.amdxcffx64 = Some(true);
        }
        if line.contains("FSRFG_Dx12::") || line.contains("XeFG_Dx12::") {
            f.frame_generation = Some(true);
        } else if line.contains("Can't init FG Feature") {
            f.frame_generation = Some(false);
        }
        // A warning, not a failure: OptiScaler goes on with FSR 3.1. Under
        // Proton this is the usual case — the DLL comes with AMD's Windows
        // driver.
        let fsr4_runtime_missing = line.contains("Failed to load amdxcffx64");
        if fsr4_runtime_missing {
            f.amdxcffx64 = Some(false);
        }
        // Also not a failure: OptiScaler tried to hand the game's frame
        // generation swapchain to the FSR 4 provider, which lacks that
        // interface (E_NOINTERFACE), and goes on with the one it has.
        // Measured on the reference desktop (Shadow of the Tomb Raider, RX
        // 9060 XT): frames and upscaling unaffected.
        let provider_swap_refused =
            line.contains("UpdateFfxApiProviderEx") && line.contains("0X80004002");
        let failed = !fsr4_runtime_missing
            && !provider_swap_refused
            && (line.contains("can't load")
                || line.contains("Upscaler can't created")
                || line.contains("Failed to load")
                || line.contains("] [E] "));
        if failed {
            let msg = line
                .splitn(3, "] ")
                .nth(2)
                .unwrap_or(line)
                .trim()
                .to_owned();
            if !f.errors.contains(&msg) {
                f.errors.push(msg);
            }
        }
    }
    f
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_listed_size_is_summed_before_extracting() {
        let verbose = "drwxr-xr-x  0 0      0           0 Jul 18 12:00 Licenses/\n\
                       -rw-r--r--  0 0      0     1048576 Jul 18 12:00 OptiScaler.dll\n\
                       -rw-r--r--  0 0      0        2048 Jul 18 12:00 OptiScaler.ini\n";
        assert_eq!(listed_size(verbose), Some(1_050_624));
        // A line that does not read as a size: no total, the result is
        // checked after unpacking instead.
        assert_eq!(listed_size("garbage line\n"), None);
        assert_eq!(
            listed_size(&format!("-r 0 0 0 {} x\n-r 0 0 0 1 y\n", u64::MAX)),
            None
        );
    }

    use super::*;

    fn opts(input: Input, output: Output, api: Api) -> Options {
        Options {
            proxy: "dxgi.dll".into(),
            api,
            input,
            output,
            frame_gen: FrameGen::Off,
            nvidia: false,
            dlss: false,
            watermark: false,
            game_xess: false,
        }
    }

    #[test]
    fn ini_keys_are_set_in_their_section_and_nothing_else_moves() {
        let text = "; header\n[Upscalers]\n; Dx12Upscaler=auto (comment)\nDx12Upscaler=auto\nDx11Upscaler=auto\n\n[Log]\nLogLevel=auto\n";
        let out = set_ini(text, "Upscalers", "Dx12Upscaler", "fsr31");
        assert!(
            out.contains("; Dx12Upscaler=auto (comment)\nDx12Upscaler=fsr31\n"),
            "{out}"
        );
        let out = set_ini(&out, "log", "LogToFile", "true");
        assert!(
            out.contains("[Log]\nLogLevel=auto\nLogToFile=true\n"),
            "{out}"
        );
        let out = set_ini(&out, "Hotfix", "CheckForUpdate", "false");
        assert!(out.ends_with("\n[Hotfix]\nCheckForUpdate=false\n"), "{out}");
        assert!(out.starts_with("; header\n"));
        // The same key in another section is not touched.
        let two = set_ini("[A]\nx=1\n[B]\nx=1\n", "B", "x", "2");
        assert_eq!(two, "[A]\nx=1\n[B]\nx=2\n");
    }

    #[test]
    fn sottr_on_rdna4_gets_fsr_from_its_xess_with_no_spoofing_and_its_own_xess_kept() {
        let o = opts(Input::Xess, Output::Fsr, Api::Dx12);
        let s = ini_settings(&o);
        assert!(s.contains(&("Upscalers", "Dx12Upscaler", "fsr31".into())));
        assert!(s.contains(&("Spoofing", "Dxgi", "false".into())));
        assert!(s.contains(&("Hotfix", "CheckForUpdate", "false".into())));
        assert!(s.contains(&("Log", "LogToFile", "true".into())));
        let files = release_files(&o);
        assert_eq!(
            files,
            [
                "amd_fidelityfx_dx12.dll",
                "amd_fidelityfx_upscaler_dx12.dll"
            ]
        );
        assert!(
            !files.contains(&"libxess.dll"),
            "the game's own XeSS is the input"
        );
    }

    #[test]
    fn dlss_input_on_amd_brings_spoofing_and_fakenvapi_and_never_the_agility_sdk() {
        let o = opts(Input::Dlss, Output::Fsr, Api::Dx12);
        assert!(ini_settings(&o).contains(&("Spoofing", "Dxgi", "true".into())));
        let files = release_files(&o);
        assert!(files.contains(&"fakenvapi.dll") && files.contains(&"fakenvapi.ini"));
        assert!(!files.iter().any(|f| f.contains("D3D12")));
        let mut nv = o;
        nv.nvidia = true;
        assert!(ini_settings(&nv).contains(&("Spoofing", "Dxgi", "false".into())));
        assert!(!release_files(&nv).contains(&"fakenvapi.dll"));
    }

    #[test]
    fn the_ini_backend_matches_the_runtime_placed_for_it() {
        // DX11 reaches FSR through D3D12 interop, with the DX12 runtimes.
        let d = opts(Input::Fsr, Output::Fsr, Api::Dx11);
        assert!(ini_settings(&d).contains(&("Upscalers", "Dx11Upscaler", "fsr31_12".into())));
        assert!(release_files(&d).contains(&"amd_fidelityfx_upscaler_dx12.dll"));
        // Vulkan's own FSR 3.1 backend, with the Vulkan runtime: no backend
        // that needs a runtime that is not there.
        let v = opts(Input::Fsr, Output::Fsr, Api::Vulkan);
        assert!(ini_settings(&v).contains(&("Upscalers", "VulkanUpscaler", "fsr31".into())));
        assert_eq!(release_files(&v), ["amd_fidelityfx_vk.dll"]);
        // OptiFG only in a DX12 game: elsewhere neither switched on nor placed.
        for api in [Api::Dx11, Api::Vulkan] {
            let fg = Options {
                frame_gen: FrameGen::OptiFgFsr,
                ..opts(Input::Fsr, Output::Fsr, api)
            };
            assert!(ini_settings(&fg).contains(&("FrameGen", "Enabled", "false".into())));
            assert!(
                !release_files(&fg)
                    .iter()
                    .any(|f| f.contains("framegeneration"))
            );
        }
        // The game's own libxess.dll is never one of the files placed.
        let x = Options {
            game_xess: true,
            ..opts(Input::Fsr, Output::Xess, Api::Dx12)
        };
        assert!(release_files(&x).is_empty());
    }

    #[test]
    fn the_users_overlay_changes_are_carried_into_a_new_ini_but_not_over_ours() {
        let installed = "[Upscalers]\nDx12Upscaler=fsr31\n[Menu]\nScale=auto\n[Log]\nLogLevel=2\n";
        // As OptiScaler saves it: its own layout, the user's two changes.
        let edited = "[Upscalers]\nDx12Upscaler = xess\n\n[Menu]\nScale = 1.5\n; comment\n[Log]\nLogLevel = 2\n";
        let edits = ini_edits(installed, edited);
        assert_eq!(
            edits,
            [
                ("Upscalers".into(), "Dx12Upscaler".into(), "xess".into()),
                ("Menu".into(), "Scale".into(), "1.5".into()),
            ]
        );
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        std::fs::create_dir(&files).unwrap();
        std::fs::write(files.join("OptiScaler.dll"), b"MZ").unwrap();
        std::fs::write(files.join("OptiScaler.ini"), installed).unwrap();
        for f in [
            "amd_fidelityfx_dx12.dll",
            "amd_fidelityfx_upscaler_dx12.dll",
        ] {
            std::fs::write(files.join(f), b"MZ").unwrap();
        }
        let cached = Cached {
            release: Release::recommended(),
            dir: files,
            url: String::new(),
            downloaded_at: 0,
            license: String::new(),
            files: std::collections::BTreeMap::new(),
        };
        let o = opts(Input::Xess, Output::Fsr, Api::Dx12);
        let staging = dir.path().join("staging");
        let placed = payload(&cached, &o, Path::new(""), &staging, &edits).unwrap();
        assert_eq!(placed.len(), 4);
        let ini = std::fs::read_to_string(staging.join("OptiScaler.ini")).unwrap();
        assert_eq!(
            get_ini(&ini, "Menu", "Scale").as_deref(),
            Some("1.5"),
            "{ini}"
        );
        // The upscaler is Big Game Mode's to set: the choice, not the copy.
        assert_eq!(
            get_ini(&ini, "Upscalers", "Dx12Upscaler").as_deref(),
            Some("fsr31")
        );
    }

    #[test]
    fn a_damaged_cached_release_is_unpacked_again_from_its_kept_archive() {
        if std::process::Command::new("bsdtar")
            .arg("--version")
            .output()
            .is_err()
        {
            return; // bsdtar missing: nothing to test against
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("OptiScaler.dll"), b"MZ optiscaler").unwrap();
        std::fs::write(src.join("OptiScaler.ini"), b"[Log]\n").unwrap();
        let cache = dir.path().join("cache");
        let version_dir = cache.join("9.9.9");
        std::fs::create_dir_all(&version_dir).unwrap();
        let archive = version_dir.join("Optiscaler_9.9.9.7z");
        let st = std::process::Command::new("bsdtar")
            .args(["--format", "zip", "-cf"])
            .arg(&archive)
            .arg("-C")
            .arg(&src)
            .args(["OptiScaler.dll", "OptiScaler.ini"])
            .status()
            .unwrap();
        assert!(st.success());
        let release = Release {
            tag: "v9.9.9".into(),
            version: "9.9.9".into(),
            asset: "Optiscaler_9.9.9.7z".into(),
            sha256: sha256_file(&archive).unwrap(),
            size: std::fs::metadata(&archive).unwrap().len(),
            published: String::new(),
        };
        // The kept archive is unpacked; nothing is downloaded.
        let c = fetch(&cache, &release).unwrap();
        assert_eq!(c.files.len(), 2);
        assert!(cached(&cache, &release).is_some());
        // A file damaged since: the copy is no longer taken, and the next
        // fetch unpacks it again.
        std::fs::write(c.dir.join("OptiScaler.dll"), b"damaged").unwrap();
        assert!(cached(&cache, &release).is_none());
        let c = fetch(&cache, &release).unwrap();
        assert_eq!(
            std::fs::read(c.dir.join("OptiScaler.dll")).unwrap(),
            b"MZ optiscaler"
        );
        // One deleted: the same.
        std::fs::remove_file(c.dir.join("OptiScaler.ini")).unwrap();
        assert!(cached(&cache, &release).is_none());
        assert!(
            fetch(&cache, &release)
                .unwrap()
                .dir
                .join("OptiScaler.ini")
                .is_file()
        );
    }

    /// A release archive in `dir`, and the release that names it.
    fn packed(dir: &Path) -> (PathBuf, Release) {
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("OptiScaler.dll"), b"MZ optiscaler").unwrap();
        let archive = dir.join("packed.zip");
        run(
            "bsdtar",
            &[
                "--format".as_ref(),
                "zip".as_ref(),
                "-cf".as_ref(),
                archive.as_os_str(),
                "-C".as_ref(),
                src.as_os_str(),
                "OptiScaler.dll".as_ref(),
            ],
        )
        .unwrap();
        let release = Release {
            tag: "v9.9.9".into(),
            version: "9.9.9".into(),
            asset: "Optiscaler_9.9.9.7z".into(),
            sha256: sha256_file(&archive).unwrap(),
            size: std::fs::metadata(&archive).unwrap().len(),
            published: String::new(),
        };
        (archive, release)
    }

    #[test]
    fn a_download_that_is_not_the_release_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, release) = packed(dir.path());
        let cache = dir.path().join("cache");
        let kept = cache.join("9.9.9").join(&release.asset);
        let wrong = |part: &Path, _: &str| Ok(std::fs::write(part, b"something else")?);
        assert!(fetch_with(&cache, &release, &wrong).is_err());
        let left: Vec<_> = std::fs::read_dir(cache.join("9.9.9"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, [".lock"], "nothing of it is kept");
        // A kept archive that was changed is not unpacked, but fetched again.
        std::fs::write(&kept, b"changed").unwrap();
        assert!(fetch_with(&cache, &release, &|_, _| bail!("offline")).is_err());
        let right = |part: &Path, url: &str| {
            assert_eq!(url, release.url());
            std::fs::copy(&archive, part)?;
            Ok(())
        };
        fetch_with(&cache, &release, &right).unwrap();
        assert_eq!(sha256_file(&kept).unwrap(), release.sha256);
        // Larger than any release: refused before it is asked for.
        let huge = Release {
            version: "9.9.8".into(),
            size: MAX_ARCHIVE + 1,
            ..release.clone()
        };
        assert!(fetch_with(&cache, &huge, &right).is_err());
    }

    #[test]
    fn two_fetches_at_once_download_once() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, release) = packed(dir.path());
        let cache = dir.path().join("cache");
        let downloads = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..2 {
                s.spawn(|| {
                    fetch_with(&cache, &release, &|part, _| {
                        downloads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        std::fs::copy(&archive, part)?;
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(downloads.into_inner(), 1);
    }

    #[test]
    fn a_cached_copy_of_something_else_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, release) = packed(dir.path());
        let cache = dir.path().join("cache");
        let c = fetch_with(&cache, &release, &|part, _| {
            std::fs::copy(&archive, part)?;
            Ok(())
        })
        .unwrap();
        assert!(cached(&cache, &release).is_some());
        // The same version, published again with other contents.
        let again = Release {
            sha256: "ab".repeat(32),
            ..release.clone()
        };
        assert!(cached(&cache, &again).is_none());
        // A link to the same bytes is not the file that was unpacked.
        let dll = c.dir.join("OptiScaler.dll");
        std::fs::remove_file(&dll).unwrap();
        std::os::unix::fs::symlink(dir.path().join("src/OptiScaler.dll"), &dll).unwrap();
        assert!(cached(&cache, &release).is_none());
        // A version is a name in the cache, never a path out of it.
        let evil = Cached {
            release: Release {
                version: "../evil".into(),
                ..release
            },
            ..c
        };
        std::fs::create_dir(dir.path().join("evil")).unwrap();
        std::fs::write(
            dir.path().join("evil/release.json"),
            serde_json::to_string(&evil).unwrap(),
        )
        .unwrap();
        assert!(cached_version(&cache, "../evil").is_none());
    }

    #[test]
    fn curl_takes_https_alone_and_no_more_than_the_release() {
        let args = download_args(
            "55",
            Path::new("/c/download.part"),
            "https://x.invalid/a.7z",
        );
        assert_eq!(
            args[0], "--disable",
            "only as the first is ~/.curlrc left out"
        );
        for (name, value) in [
            ("--proto", "=https"),
            ("--proto-redir", "=https"),
            ("--max-filesize", "55"),
            ("--output", "/c/download.part"),
        ] {
            assert!(
                args.windows(2).any(|w| w[0] == name && w[1] == value),
                "{name} {value}"
            );
        }
        assert!(args.contains(&"--fail".as_ref()));
        assert_eq!(args.last().unwrap(), &"https://x.invalid/a.7z");
    }

    #[test]
    fn an_archive_larger_than_the_limit_is_not_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let (archive, _) = packed(dir.path());
        let out = dir.path().join("out");
        let gone = || !out.exists() && !out.with_extension("unpacking").exists();
        // By what it lists, and by what it holds when it lists nothing.
        assert!(extract_up_to(&archive, &out, 1 << 20, |_| Some(1 << 21)).is_err());
        assert!(gone());
        assert!(extract_up_to(&archive, &out, 5, |_| None).is_err());
        assert!(gone());
        extract_up_to(&archive, &out, 1 << 20, listed_size).unwrap();
        assert!(out.join("OptiScaler.dll").is_file());
    }

    #[test]
    fn frame_generation_adds_its_runtime_and_ini_keys() {
        let mut o = opts(Input::Xess, Output::Fsr, Api::Dx12);
        o.frame_gen = FrameGen::OptiFgFsr;
        let s = ini_settings(&o);
        assert!(s.contains(&("FrameGen", "FGInput", "upscaler".into())));
        assert!(s.contains(&("FrameGen", "FGOutput", "fsrfg".into())));
        assert!(release_files(&o).contains(&"amd_fidelityfx_framegeneration_dx12.dll"));
    }

    #[test]
    fn listings_with_escapes_links_or_devices_are_refused() {
        let ok_v = "drwxr-xr-x 0 0 0 0 Jul 16 D3D12_Optiscaler/\n-rw-r--r-- 0 0 0 400 Mar 2 !! README !!.txt\n-rw-r--r-- 0 0 0 9 Jul 18 OptiScaler.dll\n";
        let ok_n = "D3D12_Optiscaler/\n!! README !!.txt\nOptiScaler.dll\n";
        assert_eq!(check_listing(ok_v, ok_n).unwrap().len(), 3);
        assert!(check_listing("-rw 1\n", "../../.bashrc\n").is_err());
        assert!(check_listing("-rw 1\n", "/etc/passwd\n").is_err());
        assert!(check_listing("lrwxrwxrwx 1\n", "dxgi.dll\n").is_err());
        assert!(check_listing("hrw 1\n", "dxgi.dll\n").is_err());
        assert!(check_listing("crw 1\n", "null\n").is_err());
        assert!(
            check_listing("-rw 1\n-rw 1\n", "a\n").is_err(),
            "inconsistent listing"
        );
    }

    #[test]
    fn a_real_archive_is_unpacked_only_when_its_listing_is_clean() {
        if std::process::Command::new("bsdtar")
            .arg("--version")
            .output()
            .is_err()
        {
            return; // bsdtar missing: nothing to test against
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("Licenses")).unwrap();
        std::fs::write(src.join("OptiScaler.dll"), b"MZ").unwrap();
        std::fs::write(src.join("Licenses/x.txt"), b"x").unwrap();
        let good = dir.path().join("good.zip");
        let st = std::process::Command::new("bsdtar")
            .args(["--format", "zip", "-cf"])
            .arg(&good)
            .arg("-C")
            .arg(&src)
            .args(["OptiScaler.dll", "Licenses"])
            .status()
            .unwrap();
        assert!(st.success());
        let out = dir.path().join("out");
        extract_safely(&good, &out).unwrap();
        assert!(out.join("Licenses/x.txt").is_file());

        // A symlink in the archive stops the extraction before it starts.
        std::os::unix::fs::symlink("/etc/passwd", src.join("dxgi.dll")).unwrap();
        let bad = dir.path().join("bad.zip");
        let st = std::process::Command::new("bsdtar")
            .args(["--format", "zip", "-cf"])
            .arg(&bad)
            .arg("-C")
            .arg(&src)
            .args(["OptiScaler.dll", "dxgi.dll"])
            .status()
            .unwrap();
        assert!(st.success());
        let out2 = dir.path().join("out2");
        assert!(extract_safely(&bad, &out2).is_err());
        assert!(!out2.exists() && !out2.with_extension("unpacking").exists());
    }

    #[test]
    fn the_log_says_what_loaded_what_runs_and_what_failed() {
        let log = "\
[10:00:00.000001] [W] OptiScaler v0.9.4-final (6ded74b) loaded
[10:00:00.000002] [I] CheckWingMode Running on Wine 10.0!
[10:00:00.000003] [I] CheckWorkingMode OptiScaler working as dxgi.dll, system dll loaded
[10:00:00.000004] [I] FSR4Upgrade RDNA4: true, RDNA3: false, Fsr4Update: true
[10:00:01.000000] [I] NVSDK_NGX_D3D12_CreateFeature Creating new fsr31 upscaler
[10:00:02.000000] [E] FSR31FeatureDx12 can't load amd_fidelityfx_dx12.dll methods!
";
        let f = read_log(log);
        assert_eq!(f.version.as_deref(), Some("0.9.4-final"));
        assert!(f.wine);
        assert_eq!(f.working_as.as_deref(), Some("dxgi.dll"));
        assert_eq!(f.current_upscaler(), Some("fsr31"));
        assert_eq!(
            f.fsr4.as_deref(),
            Some("RDNA4: true, RDNA3: false, Fsr4Update: true")
        );
        assert_eq!(f.errors.len(), 1);
        assert!(f.errors[0].contains("amd_fidelityfx_dx12.dll"));
        assert_eq!(read_log(""), LogFindings::default());
        // The FSR 4 provider refusing the frame-generation swapchain is not
        // a failure; another [E] line is.
        let swap =
            "[09:11:09.465212] [E] UpdateFfxApiProviderEx for: SwapchainDX12, result: 0X80004002\n";
        assert!(read_log(swap).errors.is_empty());
        assert_eq!(read_log("[1] [E] f something broke\n").errors.len(), 1);
    }

    #[test]
    fn the_cache_keeps_the_releases_in_use_and_drops_the_rest() {
        let cache = tempfile::tempdir().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let put = |version: &str, age: u64| {
            let dir = cache.path().join(version);
            std::fs::create_dir_all(dir.join("files")).unwrap();
            std::fs::write(dir.join("files/OptiScaler.dll"), [0u8; 100]).unwrap();
            let release = Release {
                version: version.into(),
                asset: format!("Optiscaler_{version}.7z"),
                ..Release::recommended()
            };
            std::fs::write(dir.join(&release.asset), [0u8; 10]).unwrap();
            let c = Cached {
                release,
                dir: dir.join("files"),
                url: String::new(),
                downloaded_at: now - age,
                license: "GPL-3.0".into(),
                files: std::collections::BTreeMap::new(),
            };
            std::fs::write(dir.join("release.json"), serde_json::to_string(&c).unwrap()).unwrap();
        };
        let day = 86_400;
        // On the lab laptop: 0.9.4 installed, 0.9.3 left from an old test.
        put("0.9.4", 30 * day);
        put("0.9.3", 60 * day);
        // Fetched a minute ago by an Apply that has not recorded it yet.
        put("0.9.5", 60);
        // Unused, but a fetch holds it.
        put("0.9.2", 90 * day);
        let held = lock(&cache.path().join("0.9.2")).unwrap();
        // A download in progress: no release.json yet.
        std::fs::create_dir_all(cache.path().join("0.9.6")).unwrap();
        std::fs::write(cache.path().join("0.9.6/download.part"), b"x").unwrap();
        std::fs::write(cache.path().join("releases.json"), b"[]").unwrap();

        let keep = ["0.9.4".to_owned()];
        let freed = prune_cache(cache.path(), &keep, std::time::Duration::from_secs(day));
        let p = cache.path();
        // Kept whole: Repair unpacks again from the archive.
        assert!(p.join("0.9.4/files/OptiScaler.dll").is_file());
        assert!(p.join("0.9.4/Optiscaler_0.9.4.7z").is_file());
        assert!(p.join("0.9.5/Optiscaler_0.9.5.7z").is_file());
        assert!(!p.join("0.9.3").exists());
        assert!(p.join("0.9.2/files/OptiScaler.dll").is_file());
        assert!(p.join("0.9.6/download.part").is_file());
        assert!(p.join("releases.json").is_file());
        // 0.9.3's dll, archive and record.
        let record = std::fs::metadata(p.join("0.9.4/release.json"))
            .unwrap()
            .len();
        assert!(freed >= 110 && freed <= 110 + record + 64, "{freed}");
        // Still found where installs look for it.
        assert!(cached_version(p, "0.9.4").is_some());
        assert_eq!(
            prune_cache(p, &keep, std::time::Duration::from_secs(day)),
            0
        );
        // Once the fetch lets go, the unused release goes too. A process
        // another test starts at that moment shares the lock's descriptor
        // until it executes (O_CLOEXEC closes it only then), so the lock can
        // outlive drop() for an instant; a later prune takes the release.
        drop(held);
        let mut freed = 0;
        for _ in 0..200 {
            freed = prune_cache(p, &keep, std::time::Duration::from_secs(day));
            if freed > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(freed >= 110, "{freed}");
        assert!(!p.join("0.9.2").exists());
    }

    #[test]
    fn a_release_name_with_a_path_in_it_is_refused() {
        assert!(plain_name("Optiscaler_0.9.4-final.20260718._MM.7z"));
        for bad in ["", "../x.7z", "a/b.7z", ".hidden", "a\\b"] {
            assert!(!plain_name(bad), "{bad}");
        }
        let cache = tempfile::tempdir().unwrap();
        let evil = Release {
            asset: "../../escape.7z".into(),
            ..Release::recommended()
        };
        assert!(fetch(cache.path(), &evil).is_err());
        assert!(!cache.path().join("0.9.4").exists());
    }

    #[test]
    fn the_log_says_whether_frame_generation_runs() {
        assert_eq!(
            read_log("[1] [I] f Creating new fsr31 upscaler\n").frame_generation,
            None
        );
        // The lab laptop: the ini asked for FSR-FG, its DLL was not there.
        let refused = "\
[21:39:21.735502] [I] FfxApiProxy::InitFfxDx12_FG LoadResult: false
[21:39:30.835071] [W] CheckForFGStatus FGOutput is not set to FSR-FG or XeFG
[21:39:30.835124] [W] FGHooks::CreateSwapChainForHwnd Can't init FG Feature or invalid FGOutput setting!
";
        let f = read_log(refused);
        assert_eq!(f.frame_generation, Some(false));
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        // The reference desktop, generating.
        let running = format!(
            "{refused}[16:02:38.230586] [W] FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23976\n"
        );
        assert_eq!(read_log(&running).frame_generation, Some(true));
    }

    #[test]
    fn optiscalers_dlss_path_is_off_on_an_nvidia_card_that_cannot_run_dlss() {
        let dlss_off = |o: &Options| {
            ini_settings(o)
                .iter()
                .any(|(s, k, v)| *s == "DLSS" && *k == "Enabled" && v == "false")
        };
        let base = opts(Input::Xess, Output::Fsr, Api::Dx12);
        // The lab laptop's GTX 1050 Ti: SotTR exited at start without this.
        let gtx = Options {
            nvidia: true,
            dlss: false,
            ..base.clone()
        };
        assert!(dlss_off(&gtx));
        let rtx = Options {
            nvidia: true,
            dlss: true,
            ..base.clone()
        };
        assert!(!dlss_off(&rtx));
        // AMD and Intel: OptiScaler turns it off itself.
        assert!(!dlss_off(&base));
    }

    #[test]
    fn ini_values_are_read_from_their_own_section() {
        let t = "[FrameGen]\n; Enabled=true\nEnabled=true\n[Upscalers]\nEnabled=false\n";
        assert_eq!(get_ini(t, "framegen", "enabled").as_deref(), Some("true"));
        assert_eq!(get_ini(t, "Upscalers", "Enabled").as_deref(), Some("false"));
        assert_eq!(get_ini(t, "Log", "LogToFile"), None);
        assert_eq!(
            get_ini(
                &set_ini(t, "FrameGen", "Enabled", "false"),
                "FrameGen",
                "Enabled"
            )
            .as_deref(),
            Some("false")
        );
    }

    #[test]
    fn the_log_proves_fsr_3_1_but_never_fsr_4() {
        // Messages as FSR4Upgrade.cpp (v0.9.4) writes them.
        let head = "\
[1] [I] FSR4Upgrade RDNA4: true, RDNA3: false, Fsr4Update: true
[2] [I] NVSDK_NGX_D3D12_CreateFeature Creating new fsr31 upscaler
";
        let loaded =
            format!("{head}[3] [I] UpdateFfxApiProvider amdxcffx64 loaded from game folder\n");
        let f = read_log(&loaded);
        // Loaded is not proof: which model runs is logged only at debug level.
        assert_eq!(f.amdxcffx64, Some(true));
        assert_eq!(f.fsr_generation(), None);
        assert!(f.errors.is_empty());

        // The usual case under Proton: no AMD Windows driver, so no
        // amdxcffx64.dll. OptiScaler warns and runs FSR 3.1 — not a failure.
        let missing = format!("{head}[3] [W] UpdateFfxApiProvider Failed to load amdxcffx64.dll\n");
        let f = read_log(&missing);
        assert_eq!(f.fsr_generation(), Some(3));
        assert!(f.errors.is_empty(), "{:?}", f.errors);

        // Not an RDNA 3/4 GPU: FSR 4 is off from the start.
        let off = "[1] [I] FSR4Upgrade RDNA4: false, RDNA3: false, Fsr4Update: false\n[2] [I] f Creating new fsr31 upscaler\n";
        assert_eq!(read_log(off).fsr_generation(), Some(3));

        // FSR 4 on, but nothing said about the runtime yet: not settled.
        assert_eq!(read_log(head).fsr_generation(), None);
        // Not an FSR backend at all.
        assert_eq!(
            read_log("[1] [I] f Creating new xess upscaler\n").fsr_generation(),
            None
        );
    }

    #[test]
    fn only_a_stable_release_with_one_archive_and_a_digest_is_taken_from_the_api() {
        let one = |j: &str| {
            parse_releases(&format!("[{j}]"))
                .unwrap()
                .into_iter()
                .next()
        };
        let json = r#"{"tag_name":"v0.9.5","draft":false,"prerelease":false,"published_at":"2026-10-01T10:00:00Z",
            "assets":[{"name":"Optiscaler_0.9.5-final.7z","size":100,"digest":"sha256:ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789"}]}"#;
        let r = one(json).unwrap();
        assert_eq!(
            (r.tag.as_str(), r.version.as_str(), r.published.as_str()),
            ("v0.9.5", "0.9.5", "2026-10-01")
        );
        assert_eq!(
            r.sha256,
            "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        );
        assert!(one(&json.replace(r#""prerelease":false"#, r#""prerelease":true"#)).is_none());
        assert!(one(&json.replace("sha256:ABCDEF", "md5:ABCDEF")).is_none());
        assert!(one(&json.replace("sha256:ABCDEF", "sha256:ABCDE")).is_none());
        assert!(one(&json.replace("sha256:ABCDEF", "sha256:XBCDEF")).is_none());
        assert!(one(&json.replace("-final.7z", "-$(id).7z")).is_none());
        assert!(one(&json.replace(".7z", ".7z/../../x")).is_none());
        let two = json.replace("}]}", r#"},{"name":"b.7z","size":1,"digest":null}]}"#);
        assert!(one(&two).is_none());
    }

    #[test]
    fn the_recommended_release_is_fetched_from_its_github_release() {
        assert_eq!(
            Release::recommended().url(),
            "https://github.com/optiscaler/OptiScaler/releases/download/v0.9.4/Optiscaler_0.9.4-final.20260718._MM.7z"
        );
    }
}
