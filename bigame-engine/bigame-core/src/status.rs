//! Parse falcond's status file.
//!
//! The file uses a simple `KEY: VALUE` / `  KEY: VALUE` format with section
//! headers like `FEATURES:`, `CONFIG:`, `CURRENT_STATUS:`.
//!
//! # Where it lives, and why that matters
//!
//! falcond writes `/var/lib/falcond/status`, in a directory only root can
//! write, and mirrors it to `/tmp/falcond_status` for other programs. `/tmp`
//! is world-writable: before falcond starts, any local user can create the
//! mirror first, or plant a symlink. Nothing here writes the file, so there is
//! no privilege escalation, but a spoofed status would make the UI report a
//! scheduler, a V-Cache mode and an active profile that are not real. A file
//! is therefore read only when it is a regular file owned by root.
//!
//! # Whose it is, and how old
//!
//! Either file can be left from an earlier falcond: one that was killed, or
//! another version that wrote only the other path. The newer of the two is
//! read, and [`current`] believes it only when the falcond running now wrote
//! it. falcond writes it at start-up, whenever a profile changes, at every
//! full scan (`poll_interval_ms`, 9 s by default) and as it stops.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::systemd::UnitState;

/// Where falcond publishes, in a directory only root can write.
pub const STATE_STATUS_PATH: &str = "/var/lib/falcond/status";

/// The mirror falcond keeps for other programs.
pub const STATUS_PATH: &str = "/tmp/falcond_status";

/// Every place a status can be.
pub const STATUS_PATHS: [&str; 2] = [STATE_STATUS_PATH, STATUS_PATH];

/// How much older than falcond's start a file it wrote can look: file times
/// come from a clock that advances once per kernel tick, 10 ms at 100 Hz.
const TIMESTAMP_SLACK: Duration = Duration::from_millis(10);

/// The most of a status file that is read. A status is a few hundred bytes;
/// a file another user made huge must not be read to exhaustion.
const MAX_STATUS_BYTES: u64 = 64 * 1024;

/// A status file as found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// Which of [`STATUS_PATHS`] it was read from.
    pub path: &'static str,
    /// Its text.
    pub text: String,
    /// When it was written.
    pub written_at: SystemTime,
}

impl Published {
    /// The newest status falcond left, whoever wrote it and however old.
    #[must_use]
    pub fn newest() -> Option<Self> {
        STATUS_PATHS
            .into_iter()
            .filter_map(|path| {
                let (text, written_at) = read_owned_by(Path::new(path), 0)?;
                Some(Self {
                    path,
                    text,
                    written_at,
                })
            })
            // `max_by_key` keeps the last of two equals; the mirror is
            // written after the original and says the same.
            .max_by_key(|p| p.written_at)
    }

    /// Whether the falcond running as `unit` wrote it.
    #[must_use]
    pub fn is_from(&self, unit: &UnitState) -> bool {
        unit.is_active()
            && unit
                .service
                .as_ref()
                .and_then(|s| s.started_at)
                .is_some_and(|started| self.written_at + TIMESTAMP_SLACK >= started)
    }
}

/// Parsed falcond daemon status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FalcondStatus {
    /// Whether performance mode switching is available.
    pub performance_available: bool,
    /// Profile mode (none / handheld / htpc).
    pub profile_mode: String,
    /// Global `VCache` mode from config.
    pub config_vcache: String,
    /// Global SCX scheduler from config.
    pub config_scx: String,
    /// Number of loaded profiles.
    pub loaded_profiles: u32,
    /// Currently active profile name (if any).
    pub active_profile: Option<String>,
    /// Live: performance mode active/inactive.
    pub perf_mode_active: bool,
    /// Live: current `VCache` mode.
    pub current_vcache: String,
    /// Live: current SCX scheduler.
    pub current_scx: String,
    /// Live: screensaver inhibit active.
    pub screensaver_inhibited: bool,
    /// Whether falcond can protect a game's VRAM through the DMEM cgroup.
    /// `None` when this falcond does not report it — releases before DMEM
    /// support — which is different from "reported unavailable".
    pub dmem_cgroup: Option<bool>,
    /// The cgroup falcond protects the VRAM of now (`DMEM` → `Active
    /// Protection`), `None` when it protects none or does not say.
    pub dmem_active_protection: Option<String>,
    /// falcond's last DMEM error (`DMEM` → `Last Error`), `None` when it
    /// reports none or does not say.
    pub dmem_last_error: Option<String>,
    /// The sched-ext schedulers falcond can switch to (`scx_lavd`, …), as it
    /// lists them itself.
    pub available_scx: Vec<String>,
}

/// The last status falcond wrote, however old: what this falcond can do and
/// was configured with. For what is in force now, ask [`current`].
#[must_use]
pub fn last_written() -> Option<FalcondStatus> {
    Published::newest().map(|p| parse(&p.text))
}

/// The status of the falcond running as `unit`.
///
/// `None` when it is not running, and while it has written none yet: the file
/// of a falcond that was killed still names the profile it had active.
/// "No status" therefore never means "no game".
#[must_use]
pub fn current(unit: &UnitState) -> Option<FalcondStatus> {
    Published::newest()
        .filter(|p| p.is_from(unit))
        .map(|p| parse(&p.text))
}

/// The text of the status file at `path` and when it was written, if it is a
/// whole status in a regular file of `owner`.
///
/// The checks are made on the descriptor that is then read (`fstat`), so the
/// file cannot be swapped between check and read. The open neither follows a
/// symlink nor blocks: in `/tmp`, before falcond has created it, the name can
/// be anyone's, including a FIFO that would hang a blocking open for ever.
fn read_owned_by(path: &Path, owner: u32) -> Option<(String, SystemTime)> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != owner {
        tracing::warn!(
            target: "security",
            path = %path.display(),
            "ignoring falcond status: not a regular file of its owner"
        );
        return None;
    }
    let mut text = String::new();
    file.take(MAX_STATUS_BYTES).read_to_string(&mut text).ok()?;
    // Every falcond writes this line, near the end: a text without it is not
    // a status, or not yet all of one.
    text.lines()
        .any(|line| line.starts_with("ACTIVE_PROFILE:"))
        .then_some((text, meta.modified().ok()?))
}

/// Follow falcond's status: the receiver holds the newest text, and is
/// notified when it changes. falcond rewriting the same text is no change.
///
/// One thread watches for the whole process, blocked in the kernel until a
/// status file is touched, and it needs neither falcond nor its directory to
/// exist yet.
#[must_use]
pub fn follow() -> tokio::sync::watch::Receiver<String> {
    use std::sync::OnceLock;
    static NEWEST: OnceLock<tokio::sync::watch::Sender<String>> = OnceLock::new();
    NEWEST
        .get_or_init(|| {
            let (tx, _) = tokio::sync::watch::channel(String::new());
            let sender = tx.clone();
            // In `/tmp` every program's files wake the thread, so the mirror
            // is watched only where falcond has never written the original.
            let [state, mirror] = STATUS_PATHS.map(Path::new);
            let paths = if state.exists() {
                vec![state]
            } else {
                vec![state, mirror]
            };
            let watching = std::thread::Builder::new()
                .name("bigame-status".into())
                .spawn(move || {
                    publish_changes(&paths, &sender, || Published::newest().map(|p| p.text));
                });
            if let Err(e) = watching {
                tracing::warn!(error = %e, "falcond's status will not be followed");
            }
            tx
        })
        .subscribe()
}

/// Send what `read` returns, now and each time one of `paths` changes, when
/// it differs from what was last sent. Returns only if watching fails.
fn publish_changes(
    paths: &[&Path],
    newest: &tokio::sync::watch::Sender<String>,
    read: impl Fn() -> Option<String>,
) {
    let Some(mut watch) = crate::watch::FileWatch::new(paths) else {
        tracing::warn!("inotify is unavailable; falcond's status will not be followed");
        return;
    };
    loop {
        if let Some(text) = read() {
            newest.send_if_modified(|last| {
                let changed = *last != text;
                if changed {
                    *last = text;
                }
                changed
            });
        }
        if !watch.wait() {
            tracing::warn!("watching falcond's status failed; it is no longer followed");
            return;
        }
    }
}

/// Parse status file content into structured data.
#[must_use]
pub fn parse(content: &str) -> FalcondStatus {
    let mut status = FalcondStatus::default();
    let mut section = "";

    // Pre-parse key-value pairs per section
    let mut kv: HashMap<(&str, &str), &str> = HashMap::new();

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Section header: "SECTION_NAME:", at the start of the line. An
        // indented "Regions:" is a list inside the section (falcond 2.0.14's
        // DMEM block), and the keys after its items still belong to it.
        if trimmed.ends_with(':') && !trimmed.contains(": ") {
            if !line.starts_with(' ') {
                section = trimmed.trim_end_matches(':');
            }
            continue;
        }

        // Top-level key: "KEY: VALUE"
        if !line.starts_with(' ') {
            if let Some((key, val)) = trimmed.split_once(": ") {
                kv.insert(("", key), val);
            }
            continue;
        }

        // Indented list item: "  - scx_lavd"
        if let Some(item) = trimmed.strip_prefix("- ") {
            if section == "AVAILABLE_SCX_SCHEDULERS" {
                status.available_scx.push(item.trim().to_owned());
            }
            continue;
        }

        // Indented key-value: "  Key: Value"
        if let Some((key, val)) = trimmed.split_once(": ") {
            kv.insert((section, key), val);
        }
    }

    // Map parsed values to struct fields
    if let Some(&v) = kv.get(&("FEATURES", "Performance Mode")) {
        status.performance_available = v == "Available";
    }
    if let Some(&v) = kv.get(&("FEATURES", "DMEM Cgroup")) {
        status.dmem_cgroup = Some(v == "Available");
    }
    let reported = |v: &str| (v != "None").then(|| v.to_owned());
    status.dmem_active_protection = kv
        .get(&("DMEM", "Active Protection"))
        .and_then(|v| reported(v));
    status.dmem_last_error = kv.get(&("DMEM", "Last Error")).and_then(|v| reported(v));
    if let Some(&v) = kv.get(&("CONFIG", "Profile Mode")) {
        v.clone_into(&mut status.profile_mode);
    }
    if let Some(&v) = kv.get(&("CONFIG", "Global VCache Mode")) {
        v.clone_into(&mut status.config_vcache);
    }
    if let Some(&v) = kv.get(&("CONFIG", "Global SCX Scheduler")) {
        v.clone_into(&mut status.config_scx);
    }
    if let Some(&v) = kv.get(&("", "LOADED_PROFILES")) {
        status.loaded_profiles = v.parse().unwrap_or(0);
    }
    if let Some(&v) = kv.get(&("", "ACTIVE_PROFILE")) {
        status.active_profile = if v == "None" {
            None
        } else {
            Some(v.to_owned())
        };
    }
    if let Some(&v) = kv.get(&("CURRENT_STATUS", "Performance Mode")) {
        status.perf_mode_active = v == "Active";
    }
    if let Some(&v) = kv.get(&("CURRENT_STATUS", "VCache Mode")) {
        v.clone_into(&mut status.current_vcache);
    }
    if let Some(&v) = kv.get(&("CURRENT_STATUS", "SCX Scheduler")) {
        v.clone_into(&mut status.current_scx);
    }
    if let Some(&v) = kv.get(&("CURRENT_STATUS", "Screensaver Inhibit")) {
        status.screensaver_inhibited = v == "Active";
    }

    status
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(active: &str, started_at: Option<SystemTime>) -> UnitState {
        UnitState {
            unit_file_state: "enabled".into(),
            active_state: active.into(),
            sub_state: String::new(),
            invocation: "a1".into(),
            service: Some(crate::systemd::ServiceRun {
                result: "success".into(),
                main_code: 0,
                main_status: 0,
                restarts: 0,
                main_pid: 1,
                started_at,
            }),
        }
    }

    #[test]
    fn only_the_running_falcond_is_believed() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let written = |written_at| Published {
            path: STATUS_PATHS[0],
            text: "ACTIVE_PROFILE: Cyberpunk2077.exe\n".into(),
            written_at,
        };
        let second = Duration::from_secs(1);
        let running = unit("active", Some(start));
        assert!(written(start + second).is_from(&running));
        assert!(written(start - Duration::from_millis(4)).is_from(&running));
        // Left by one that was killed, its game's profile and all.
        assert!(!written(start - second).is_from(&running));
        for stopped in ["inactive", "failed", "activating", "deactivating"] {
            let unit = unit(stopped, Some(start));
            assert!(!written(start + second).is_from(&unit), "{stopped}");
        }
        // systemd did not say when it started.
        assert!(!written(start + second).is_from(&unit("active", None)));
    }

    #[test]
    fn a_file_anyone_could_plant_is_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let me = std::fs::metadata(dir.path()).unwrap().uid();
        let whole = "FEATURES:\n\nACTIVE_PROFILE: None\n";
        let file = dir.path().join("status");
        std::fs::write(&file, whole).unwrap();
        assert_eq!(read_owned_by(&file, me).unwrap().0, whole);
        assert_eq!(read_owned_by(&file, me + 1), None, "another user's");

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(read_owned_by(&link, me), None, "a symlink");

        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: mkfifo only creates the node named by a valid C string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
        assert_eq!(read_owned_by(&fifo, me), None, "a FIFO");

        let part = dir.path().join("part");
        std::fs::write(&part, "FEATURES:\n  Performance Mode: Available\n").unwrap();
        assert_eq!(read_owned_by(&part, me), None, "half a status");
        let huge = format!("{}ACTIVE_PROFILE: None\n", "x\n".repeat(64 * 1024));
        std::fs::write(&part, huge).unwrap();
        assert_eq!(read_owned_by(&part, me), None, "past the size cap");
        assert_eq!(read_owned_by(&dir.path().join("none"), me), None);
    }

    #[tokio::test]
    async fn a_status_is_passed_on_only_when_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        // falcond has never run here: not even its directory exists.
        let state = dir.path().join("falcond");
        let file = state.join("status");
        let (tx, mut rx) = tokio::sync::watch::channel(String::new());
        let watched = file.clone();
        std::thread::spawn(move || {
            publish_changes(&[&watched], &tx, || {
                std::fs::read_to_string(&watched)
                    .ok()
                    .filter(|t| !t.is_empty())
            });
        });
        std::thread::sleep(Duration::from_millis(50));
        std::fs::create_dir(&state).unwrap();
        let limit = Duration::from_secs(5);
        for text in ["first", "second"] {
            std::fs::write(&file, text).unwrap();
            tokio::time::timeout(limit, rx.wait_for(|t| t == text))
                .await
                .expect(text)
                .unwrap();
        }
        rx.mark_unchanged();
        std::fs::write(&file, "second").unwrap();
        let quiet = tokio::time::timeout(Duration::from_millis(400), rx.changed()).await;
        assert!(quiet.is_err(), "the same text is no change");
    }

    #[test]
    fn the_dmem_block_of_falcond_2_0_14_is_read_and_does_not_hide_later_keys() {
        // This machine's status, falcond 2.0.14.
        let text = "FEATURES:\n  Performance Mode: Available\n  DMEM Cgroup: Available\n\nDMEM:\n  Regions:\n    drm/0000:03:00.0/vram 17095983104\n    drm/0000:0a:00.0/vram 536870912\n  Active Protection: None\n  Protected Cgroups:\n    (None)\n  Holding Cgroups:\n    (None)\n  Last Error: None\n\nCONFIG:\n  Profile Mode: none\n  Global VCache Mode: none\n  Global SCX Scheduler: lavd\n\nLOADED_PROFILES: 10\n\nACTIVE_PROFILE: None\n";
        let s = parse(text);
        assert_eq!(s.dmem_cgroup, Some(true));
        assert_eq!(s.dmem_active_protection, None);
        assert_eq!(s.dmem_last_error, None);
        assert_eq!(s.config_scx, "lavd");
        assert_eq!(s.loaded_profiles, 10);
        let failing = text
            .replace("Active Protection: None", "Active Protection: /user.slice/app-steam.scope")
            .replace(
                "Last Error: None",
                "Last Error: dmem exists, but the source cgroup hierarchy does not expose dmem to the game scope",
            );
        let s = parse(&failing);
        assert_eq!(
            s.dmem_active_protection.as_deref(),
            Some("/user.slice/app-steam.scope")
        );
        assert!(s.dmem_last_error.unwrap().contains("does not expose dmem"));
    }

    #[test]
    fn dmem_support_is_read_from_a_newer_falcond_and_unknown_from_an_older_one() {
        // falcond 2.0.14's documented status output.
        let newer = "FEATURES:\n  Performance Mode: Available\n  DMEM Cgroup: Available\n\nCONFIG:\n  Profile Mode: none\n";
        assert_eq!(parse(newer).dmem_cgroup, Some(true));
        // falcond 2.0.2 has no such line.
        let older =
            "FEATURES:\n  Performance Mode: Available\n\nCONFIG:\n  Profile Mode: handheld\n";
        assert_eq!(parse(older).dmem_cgroup, None);
    }

    #[test]
    fn parse_full_status() {
        let input = "\
FEATURES:
  Performance Mode: Available

CONFIG:
  Profile Mode: none
  Global VCache Mode: cache
  Global SCX Scheduler: bpfland

AVAILABLE_SCX_SCHEDULERS:
  - scx_bpfland
  - scx_lavd

LOADED_PROFILES: 5

ACTIVE_PROFILE: Cyberpunk2077.exe

QUEUED_PROFILES:
  (None)

RESTORE_STATE:
  SCX Scheduler: none (Mode: default)
  Power Profile: balanced

CURRENT_STATUS:
  Performance Mode: Active
  VCache Mode: cache
  SCX Scheduler: bpfland
  Screensaver Inhibit: Active
";
        let s = parse(input);
        assert!(s.performance_available);
        assert_eq!(s.profile_mode, "none");
        assert_eq!(s.config_vcache, "cache");
        assert_eq!(s.config_scx, "bpfland");
        assert_eq!(s.loaded_profiles, 5);
        assert_eq!(s.active_profile.as_deref(), Some("Cyberpunk2077.exe"));
        assert_eq!(s.available_scx, ["scx_bpfland", "scx_lavd"]);
        assert!(s.perf_mode_active);
        assert_eq!(s.current_vcache, "cache");
        assert_eq!(s.current_scx, "bpfland");
        assert!(s.screensaver_inhibited);
    }

    #[test]
    fn parse_inactive_status() {
        let input = "\
FEATURES:
  Performance Mode: Unavailable

CONFIG:
  Profile Mode: handheld
  Global VCache Mode: none
  Global SCX Scheduler: none

LOADED_PROFILES: 0

ACTIVE_PROFILE: None
";
        let s = parse(input);
        assert!(!s.performance_available);
        assert_eq!(s.profile_mode, "handheld");
        assert_eq!(s.active_profile, None);
        assert_eq!(s.loaded_profiles, 0);
        assert!(!s.perf_mode_active);
    }
}
