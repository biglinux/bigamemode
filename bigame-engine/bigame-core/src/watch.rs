//! Filesystem change notification.
//!
//! falcond does not own a D-Bus name to subscribe to, so its status file is the
//! only channel, and it is watched, never polled: an application whose purpose
//! is to stay out of a game's way must not wake up on a timer. `inotify` blocks
//! until the kernel has something to say, which costs nothing while nothing is
//! happening.
//!
//! The watch is on the **parent directory**, not the file. falcond rewrites its
//! status by creating a new file and renaming it into place, which replaces the
//! inode: a watch on the old inode would go deaf after the first update. A
//! directory that does not exist yet is waited for in its own parent, so the
//! watch also works before falcond has ever run.

use std::ffi::CString;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Events worth waking up for.
///
/// `CLOSE_WRITE` covers an in-place rewrite, `MOVED_TO` a rename into place,
/// `CREATE` the file first appearing, and `DELETE` it going away with falcond.
/// `MASK_ADD` keeps the events another file in the same directory asked for.
const EVENTS: u32 = libc::IN_CLOSE_WRITE
    | libc::IN_MOVED_TO
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_ONLYDIR
    | libc::IN_MASK_ADD;

/// A file to watch, and the inotify watches that speak for it.
struct Target {
    dir: PathBuf,
    name: Vec<u8>,
    /// The watch on `dir`, while it exists.
    file_wd: Option<i32>,
    /// The watch on `dir`'s parent, while `dir` does not exist.
    dir_wd: Option<i32>,
}

/// Reports when one of some named files changes.
pub struct FileWatch {
    inotify: std::fs::File,
    targets: Vec<Target>,
}

impl FileWatch {
    /// Watch `files`, whether or not they exist yet.
    ///
    /// Returns `None` when none of them can be watched: inotify is
    /// unavailable, or neither a file's directory nor that one's parent
    /// exists.
    #[must_use]
    pub fn new(files: &[&Path]) -> Option<Self> {
        // SAFETY: inotify_init1 takes only flags and returns a file descriptor
        // or -1. IN_CLOEXEC keeps the descriptor out of any child process.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fd` was just returned by inotify_init1 and nothing else
        // owns it.
        let inotify = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let targets = files
            .iter()
            .filter_map(|file| {
                Some(Target {
                    dir: file.parent()?.to_owned(),
                    name: file.file_name()?.as_bytes().to_vec(),
                    file_wd: None,
                    dir_wd: None,
                })
            })
            .collect();
        let mut watch = Self { inotify, targets };
        for target in &mut watch.targets {
            target.arm(&watch.inotify);
        }
        watch.is_armed().then_some(watch)
    }

    fn is_armed(&self) -> bool {
        self.targets
            .iter()
            .any(|t| t.file_wd.or(t.dir_wd).is_some())
    }

    /// Block until one of the files may have changed.
    ///
    /// Returns `false` when the descriptor fails or nothing is left to watch,
    /// which tells the caller to stop watching rather than spin or hang.
    ///
    /// Events on the directories' other files are passed over: in `/tmp`,
    /// every program's temporary file would otherwise wake the caller for a
    /// read of an unchanged status.
    #[must_use]
    pub fn wait(&mut self) -> bool {
        // Large enough for many queued records; a short read is fine.
        let mut buf = [0u8; 4096];
        while self.is_armed() {
            match self.inotify.read(&mut buf) {
                Ok(n) if n > 0 => {
                    if self.concerned_by(&buf[..n]) {
                        return true;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(_) | Err(_) => return false,
            }
        }
        false
    }

    /// Whether the inotify records in `events` concern a watched file, or may:
    /// a queue overflow lost events. Watches move with the directories they
    /// say were created or removed.
    fn concerned_by(&mut self, events: &[u8]) -> bool {
        let mut concerned = false;
        for event in records(events) {
            if event.mask & libc::IN_Q_OVERFLOW != 0 {
                concerned = true;
                continue;
            }
            for target in &mut self.targets {
                if target.file_wd == Some(event.watch) {
                    if event.mask & libc::IN_IGNORED != 0 {
                        // The kernel removed the watch with the directory.
                        target.file_wd = None;
                        target.arm(&self.inotify);
                        concerned = true;
                    } else if event.name == target.name {
                        concerned = true;
                    }
                } else if target.dir_wd == Some(event.watch) {
                    let is_gone = event.mask & libc::IN_IGNORED != 0;
                    if is_gone {
                        target.dir_wd = None;
                    }
                    if is_gone || target.dir.file_name().map(OsStrExt::as_bytes) == Some(event.name)
                    {
                        target.arm(&self.inotify);
                        // The file may have been written before the watch began.
                        concerned = true;
                    }
                }
            }
        }
        concerned
    }
}

impl Target {
    /// Watch the file's directory, or, while that does not exist, its parent.
    fn arm(&mut self, inotify: &std::fs::File) {
        self.file_wd = add_watch(inotify, &self.dir);
        if self.file_wd.is_some() {
            return;
        }
        self.dir_wd = self.dir.parent().and_then(|p| add_watch(inotify, p));
        // Created between the two calls above, it would announce itself to
        // nobody.
        self.file_wd = add_watch(inotify, &self.dir);
    }
}

fn add_watch(inotify: &std::fs::File, dir: &Path) -> Option<i32> {
    let dir = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `inotify` is a live inotify descriptor and `dir` is a
    // NUL-terminated path that outlives the call.
    let wd = unsafe { libc::inotify_add_watch(inotify.as_raw_fd(), dir.as_ptr(), EVENTS) };
    (wd >= 0).then_some(wd)
}

/// One `struct inotify_event`.
struct Event<'a> {
    watch: i32,
    mask: u32,
    name: &'a [u8],
}

/// The records in what a read of an inotify descriptor returned.
fn records(mut rest: &[u8]) -> impl Iterator<Item = Event<'_>> {
    // struct inotify_event: wd (i32), mask, cookie, len (u32), then `len`
    // bytes of NUL-padded name. The kernel never returns part of one.
    std::iter::from_fn(move || {
        let (watch, tail) = rest.split_first_chunk::<4>()?;
        let (mask, tail) = tail.split_first_chunk::<4>()?;
        let (_cookie, tail) = tail.split_first_chunk::<4>()?;
        let (len, tail) = tail.split_first_chunk::<4>()?;
        let (name, tail) = tail.split_at_checked(u32::from_ne_bytes(*len).try_into().ok()?)?;
        rest = tail;
        Some(Event {
            watch: i32::from_ne_bytes(*watch),
            mask: u32::from_ne_bytes(*mask),
            name: name.split(|b| *b == 0).next().unwrap_or_default(),
        })
    })
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "moves what the tests move")]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    /// Each `wait` that returned, as it returns.
    fn wakes(files: &[&Path]) -> mpsc::Receiver<bool> {
        let mut watch = FileWatch::new(files).expect("watch should start");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || while tx.send(watch.wait()).is_ok() {});
        rx
    }

    fn woken(rx: &mpsc::Receiver<bool>) -> bool {
        let woken = rx.recv_timeout(Duration::from_secs(5)) == Ok(true);
        // One change can wake more than once (CREATE, then CLOSE_WRITE).
        while rx.recv_timeout(Duration::from_millis(100)).is_ok() {}
        woken
    }

    #[test]
    fn nothing_to_watch_fails_cleanly() {
        assert!(FileWatch::new(&[Path::new("/definitely/not/here/file")]).is_none());
    }

    #[test]
    fn only_the_watched_file_wakes_the_watch() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("status");
        let rx = wakes(&[&file]);
        // Another program's files in the same directory.
        std::fs::write(dir.path().join("status.other"), "x").unwrap();
        std::fs::write(dir.path().join("sta"), "x").unwrap();
        std::fs::remove_file(dir.path().join("sta")).unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());

        std::fs::write(&file, "created").unwrap();
        assert!(woken(&rx), "created");
        // How falcond updates it, and why the watch is not on the inode.
        let tmp = dir.path().join("status.tmp");
        std::fs::write(&tmp, "replaced").unwrap();
        std::fs::rename(&tmp, &file).unwrap();
        assert!(woken(&rx), "renamed into place");
        std::fs::remove_file(&file).unwrap();
        assert!(woken(&rx), "removed");
    }

    #[test]
    fn a_watch_with_nothing_left_ends() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join("lib");
        std::fs::create_dir(&parent).unwrap();
        let mut watch = FileWatch::new(&[&parent.join("falcond/status")]).unwrap();
        std::fs::remove_dir(&parent).unwrap();
        assert!(watch.wait(), "the folder went");
        assert!(!watch.wait());
    }

    #[test]
    fn a_directory_that_comes_and_goes_is_followed() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("falcond");
        let file = state.join("status");
        let mirror = root.path().join("mirror");
        let rx = wakes(&[&file, &mirror]);

        std::fs::write(&mirror, "x").unwrap();
        assert!(woken(&rx), "the other file");
        for round in 0..3 {
            std::fs::create_dir(&state).unwrap();
            std::fs::write(&file, "x").unwrap();
            assert!(woken(&rx), "round {round}: written in a new directory");
            std::fs::write(&file, "y").unwrap();
            assert!(woken(&rx), "round {round}: rewritten");
            std::fs::remove_dir_all(&state).unwrap();
            assert!(woken(&rx), "round {round}: removed with its directory");
        }
    }
}
