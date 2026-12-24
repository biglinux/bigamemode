//! Everything worth reading about a game session, from one place.
//!
//! Most of it is in the journal, and one `journalctl -o json` call reads it
//! all ([`JOURNAL_MATCHES`] lists every source, and why it is there): falcond,
//! the helper, the UI, power profiles, sched-ext, Gamescope, Polkit, crashes,
//! the kernel's DRM and GPU drivers — and Steam's output stream, which is
//! where every Steam game's Proton, Gamescope, `MangoHud`, vkBasalt, lsfg-vk
//! and `OptiScaler` lines land. The journal's kernel records are readable by a
//! normal user where `dmesg` usually is not (`kernel.dmesg_restrict`).
//!
//! Two things are only in files ([`Reader`]): Steam's own record of each
//! game launch and exit (`logs/console_log.txt`), and `OptiScaler.log` in
//! the games AI Graphics installed it in. Each is read from where the last
//! read stopped, never more than [`FILE_TAIL`] at a time.
//!
//! Refreshes are incremental: the last journal entry's cursor is kept, and
//! the next read asks only for what came after it.
//!
//! Severity comes from the journal's own `PRIORITY` first, then from the
//! message for tools that log everything at one level (falcond writes
//! `warning(dbus):` inside info-priority records).
//!
//! Big Game Mode's own output reaches the journal whichever way it was started
//! ([`JournalSink`]): launched from a menu as a systemd scope, from a
//! terminal, or at login, its standard output may go anywhere or nowhere.

use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Seek as _};
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::Serialize;

use crate::graphics::manifest::resolve_inside;
use crate::paths::open_plain;

/// Where an entry came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Source {
    /// Big Game Mode's UI.
    BiGame,
    /// Big Game Mode's privileged helper.
    Helper,
    /// falcond.
    Falcond,
    /// The kernel: DRM and GPU drivers, sched-ext.
    Kernel,
    /// Gamescope.
    Gamescope,
    /// `scx_loader` and the schedulers it runs.
    Scheduler,
    /// power-profiles-daemon, or tuned in its place.
    PowerProfiles,
    /// Polkit, and `pkexec` running the installs Big Game Mode offers.
    Polkit,
    /// The Steam client: game launches and exits.
    Steam,
    /// Proton, Wine and the Steam Linux Runtime around them.
    Wine,
    /// `MangoHud`.
    MangoHud,
    /// vkBasalt.
    VkBasalt,
    /// lsfg-vk (frame generation).
    Lsfg,
    /// `OptiScaler`, as AI Graphics installed it.
    OptiScaler,
    /// Anything else matched.
    Other,
}

impl Source {
    /// A short label for the log view.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::BiGame => "bigame",
            Self::Helper => "helper",
            Self::Falcond => "falcond",
            Self::Kernel => "kernel",
            Self::Gamescope => "gamescope",
            Self::Scheduler => "scx",
            Self::PowerProfiles => "power",
            Self::Polkit => "polkit",
            Self::Steam => "steam",
            Self::Wine => "proton",
            Self::MangoHud => "mangohud",
            Self::VkBasalt => "vkbasalt",
            Self::Lsfg => "lsfg-vk",
            Self::OptiScaler => "optiscaler",
            Self::Other => "system",
        }
    }
}

/// The width of the widest [`Source::label`], for aligned columns.
pub const LABEL_WIDTH: usize = 10;

/// How much an entry matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Level {
    /// Verbose detail.
    Debug,
    /// Ordinary.
    Info,
    /// Something was confirmed: applied, verified, restored.
    Success,
    /// Worth a look.
    Warning,
    /// Something failed.
    Error,
}

impl Level {
    /// The fixed-width label shown before the message.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO ",
            Self::Success => "OK   ",
            Self::Warning => "WARN ",
            Self::Error => "ERROR",
        }
    }
}

/// One log line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// Microseconds since the epoch.
    pub time_us: u64,
    /// Where it came from.
    pub source: Source,
    /// How much it matters.
    pub level: Level,
    /// The message, with ANSI color codes removed.
    pub message: String,
}

// ── The journal ─────────────────────────────────────────────────────────────

/// Kernel lines worth showing: graphics drivers and the scheduler.
///
/// `NVRM` is how the proprietary NVIDIA driver signs its lines, and its GPU
/// errors (`NVRM: Xid (PCI:0000:01:00): 32, pid=…, name=SOTTR.exe`) carry
/// none of the other words.
const KERNEL_KEYWORDS: &[&str] = &[
    "amdgpu",
    "radeon",
    "nvidia",
    "nvrm",
    "nouveau",
    "i915",
    " xe ",
    "drm",
    "gpu",
    "sched_ext",
    "scx",
];

/// Every journal source, OR-ed. `_SYSTEMD_UNIT` is the unit a process runs
/// in; `UNIT` is what systemd itself says about a unit (started, stopped,
/// failed, restarted) — a crash of a dependency is often only there.
///
/// Left out on purpose: `NetworkManager` and systemd-resolved (the DNS is
/// changed only on request, and a change `NetworkManager` refuses is told
/// there, with its reason), screensaver inhibition (falcond
/// does it, and its calls log under falcond's unit), and Heroic or Lutris
/// (Big Game Mode hands them a launch URL; they keep their own logs).
pub const JOURNAL_MATCHES: &[&str] = &[
    // falcond: profiles, Turbo, the scheduler and idle inhibition.
    "_SYSTEMD_UNIT=falcond.service",
    "UNIT=falcond.service",
    // Big Game Mode's privileged helper.
    "_SYSTEMD_UNIT=bigame-daemon.service",
    "UNIT=bigame-daemon.service",
    // Big Game Mode's UI: its own records, GTK's warnings, and the output of
    // games it starts itself.
    "SYSLOG_IDENTIFIER=bigame-ui",
    // sched-ext: scx_loader and the schedulers it runs (scx_lavd, … log
    // under its unit); scx.service is the older, standalone service.
    "_SYSTEMD_UNIT=scx_loader.service",
    "UNIT=scx_loader.service",
    "_SYSTEMD_UNIT=scx.service",
    // Power profiles, under its own unit or a distribution's wrapper (BigLinux
    // runs it as power-profiles-daemon-biglinux-start.service), so also by
    // process name, which journald cuts to 15 characters; tuned in its place.
    "_SYSTEMD_UNIT=power-profiles-daemon.service",
    "_COMM=power-profiles-",
    "_SYSTEMD_UNIT=tuned.service",
    "_SYSTEMD_UNIT=tuned-ppd.service",
    // Gamescope started on its own rather than by Steam.
    "SYSLOG_IDENTIFIER=gamescope",
    "_COMM=gamescope-wl",
    // Steam's output, which its srt-logger writes here: everything its games
    // print. Only the lines of the components above are kept (see
    // `component_of`); the client's own chatter runs to thousands a day.
    "SYSLOG_IDENTIFIER=steam",
    // Polkit deciding on the helper's actions, and pkexec running the
    // package installs Big Game Mode offers.
    "SYSLOG_IDENTIFIER=polkitd",
    "SYSLOG_IDENTIFIER=pkexec",
    // Crashes, recorded by systemd-coredump.
    "COREDUMP_COMM=bigame-ui",
    "COREDUMP_COMM=bigame-daemon",
    "COREDUMP_COMM=falcond",
    "COREDUMP_COMM=gamescope",
    "COREDUMP_COMM=gamescope-wl",
    // The kernel, kept by keyword (KERNEL_KEYWORDS): journald matches fields
    // exactly and cannot select by message without `--grep`, which scans
    // everything.
    "_TRANSPORT=kernel",
];

/// The fields read from each record; the rest of a record (dozens of
/// `_CAP_*`, `_CMDLINE`, …) is not asked for.
const JOURNAL_FIELDS: &str =
    "MESSAGE,PRIORITY,SYSLOG_IDENTIFIER,_SYSTEMD_UNIT,UNIT,_COMM,_TRANSPORT,COREDUMP_COMM";

/// The `journalctl` arguments for the last `lines` records of every source in
/// the last twelve hours, or for the first `lines` after `after_cursor`.
#[must_use]
pub fn journal_args(lines: u32, after_cursor: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--no-pager".into(),
        "--output=json".into(),
        // Without it a field of over 4,096 bytes, such as a crash's stack
        // trace, comes as null.
        "--all".into(),
        format!("--output-fields={JOURNAL_FIELDS}"),
        format!("--lines={lines}"),
        // journalctl refuses the two together.
        after_cursor.map_or_else(
            || "--since=-12h".into(),
            |cursor| format!("--after-cursor={cursor}"),
        ),
    ];
    for (i, m) in JOURNAL_MATCHES.iter().enumerate() {
        if i > 0 {
            args.push("+".into());
        }
        args.push((*m).into());
    }
    args
}

/// Remove ANSI escape sequences (tracing colors its output).
#[must_use]
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// A line written by `tracing` — Big Game Mode's own — carries its level:
/// `  INFO target: message`, after an RFC 3339 timestamp in builds that wrote
/// one. That level is the truth; the wording is not: `INFO turbo: turbo on
/// verified=1 … failed=0` contains "failed" and is not an error.
///
/// Returns the level and the message without the prefix.
#[must_use]
pub fn tracing_level(message: &str) -> Option<(Level, &str)> {
    let mut rest = message.trim_start();
    if let Some((first, after)) = rest.split_once(' ') {
        let timestamp = first.len() >= 20
            && first.as_bytes()[0].is_ascii_digit()
            && first.contains('T')
            && first.ends_with('Z');
        if timestamp {
            rest = after.trim_start();
        }
    }
    let (word, after) = rest.split_once(' ')?;
    let level = match word {
        "TRACE" | "DEBUG" => Level::Debug,
        "INFO" => Level::Info,
        "WARN" => Level::Warning,
        "ERROR" => Level::Error,
        _ => return None,
    };
    Some((level, after.trim_start()))
}

/// Lines that say nothing about Big Game Mode or the game, shown as debug.
///
/// gvfs, inside the UI, reports each volume monitor the system has masked or
/// not installed, every time GIO starts, with "failed" in the wording.
/// Wine's `fixme:` lines are notes to Wine's developers. falcond's `sudo`
/// calls open and close a PAM session each time. The kernel's DRM drivers
/// note at every boot that their planes can show a kernel panic ("Registered
/// 5 planes with drm panic"): a capability, not a panic. lsfg-vk 2's layer
/// is implicit and stands aside in every process without a profile, the UI
/// included; the Vulkan loader reports each time that it skipped it. KDE
/// writes `gtk-application-prefer-dark-theme` into GTK's settings, which
/// libadwaita ignores, and says so at every start.
const NOISE: &[&str] = &[
    "for remote volume monitor with dbus name",
    ":fixme:",
    "pam_unix(",
    "planes with drm panic",
    "failed to find 'vkgetinstanceprocaddr' in layer \"liblsfg-vk-layer.so\"",
    "gtk-application-prefer-dark-theme with libadwaita is unsupported",
];

/// What a sched-ext scheduler prints each time it starts, and what the
/// kernel says about how it was built — shown as debug.
///
/// Each Turbo on starts one, and `scx_lavd` alone prints some 50 lines: its
/// options one per line (`Opts {`, `    verbose: 0,` … `}`), its CPU layout
/// and libbpf's notes on members this kernel lacks; the kernel adds a burst
/// of "Writing directly to p->scx.slice… is deprecated". None is something
/// to act on, and it buried the lines that are: the switch, "starts
/// running", the kernel's "BPF scheduler … enabled/disabled".
fn scheduler_chatter(source: Source, message: &str) -> bool {
    match source {
        Source::Scheduler => {
            let text = message.trim_end();
            text.starts_with(char::is_whitespace)
                || text == "}"
                || [
                    "Opts {",
                    "capacity bound:",
                    "libbpf: struct_ops",
                    "Performance mode is enabled",
                    "Energy model won't be used",
                    "Pinned task slice mode",
                    "BPF stream dump unavailable",
                ]
                .iter()
                .any(|m| text.contains(m))
        }
        Source::Kernel => {
            message.contains("is deprecated, use scx_bpf_")
                || message.contains("bpf_scx_btf_struct_access")
        }
        _ => false,
    }
}

/// Whether `before` ends by counting none of `word`: "no warnings", "0 errors",
/// "3 passed, 0 failed". "GPU 0 failed" names a device.
fn counted_none(before: &str, word: &str, after: &str) -> bool {
    let Some(before) = before.strip_suffix(' ') else {
        return false;
    };
    // A version or a device's name holds a 0 that counts nothing.
    let in_count = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-');
    let clause = before.trim_end_matches(in_count);
    match &before[clause.len()..] {
        "no" => true,
        "0" if word.ends_with('s') || after.starts_with("(s)") => true,
        "0" => !clause.trim_end().ends_with(char::is_alphanumeric) && !after.starts_with(' '),
        _ => false,
    }
}

/// Whether `text` holds one of `words` whole, and not counted as none.
fn says(text: &str, words: &[&str]) -> bool {
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    words.iter().any(|word| {
        text.match_indices(word).any(|(at, _)| {
            let (before, after) = (&text[..at], &text[at + word.len()..]);
            !before.ends_with(in_word)
                && !after.starts_with(in_word)
                && !counted_none(before, word, after)
        })
    })
}

/// The severity of a message, from the journal priority and its wording.
#[must_use]
pub fn classify(priority: Option<u8>, message: &str) -> Level {
    let lower = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if priority.is_none_or(|p| p > 3) && has(NOISE) {
        return Level::Debug;
    }
    // An Xid is the NVIDIA driver reporting a GPU error (a channel fault, a
    // lost context, a hung engine); the kernel logs it at warning priority.
    if lower.contains("nvrm: xid") {
        return Level::Error;
    }
    if priority.is_some_and(|p| p <= 3)
        || has(&[":err:", " err:"])
        || says(
            &lower,
            &[
                "error", "errors", "failed", "failure", "failures", "panic", "panicked",
                "critical", "fatal",
            ],
        )
    {
        return Level::Error;
    }
    if priority == Some(4) || says(&lower, &["warning", "warnings", "warn", "alert", "denied"]) {
        return Level::Warning;
    }
    let denied = says(&lower, &["not", "cannot", "never"]) || lower.contains("n't");
    if !denied
        && says(
            &lower,
            &[
                "verified",
                "restored",
                "succeeded",
                "success",
                "successful",
                "successfully",
                "ok",
                "activating profile",
                "game backend switched",
            ],
        )
    {
        return Level::Success;
    }
    if priority == Some(7) || has(&["debug"]) {
        return Level::Debug;
    }
    Level::Info
}

/// The component a line of a game's output comes from, when it says.
///
/// Games inherit the output of whatever started them — Steam, or
/// Big Game Mode — so Gamescope, the Vulkan layers and Proton all write into
/// that one stream, each with its own prefix (`[gamescope]`, `[MANGOHUD]`,
/// `vkBasalt info:`, `wineserver:`, `pressure-vessel-wrap[…]`).
#[must_use]
pub fn component_of(message: &str) -> Option<Source> {
    let lower = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&["mangohud", "mangoapp"]) {
        Some(Source::MangoHud)
    } else if has(&["vkbasalt"]) {
        Some(Source::VkBasalt)
    } else if has(&["lsfg"]) {
        Some(Source::Lsfg)
    } else if has(&["optiscaler"]) {
        Some(Source::OptiScaler)
    } else if has(&["gamescope"]) {
        Some(Source::Gamescope)
    } else if has(&[
        "wine",
        "proton",
        "pressure-vessel",
        "vkd3d",
        "dxvk",
        "ntsync",
        "fsync",
        "esync",
        ":err:",
        ":warn:",
        ":fixme:",
    ]) {
        Some(Source::Wine)
    } else {
        None
    }
}

fn unit_source(unit: &str) -> Option<Source> {
    Some(match unit {
        "falcond.service" => Source::Falcond,
        "bigame-daemon.service" => Source::Helper,
        "scx_loader.service" | "scx.service" => Source::Scheduler,
        "power-profiles-daemon.service" | "tuned.service" | "tuned-ppd.service" => {
            Source::PowerProfiles
        }
        _ => return None,
    })
}

fn source_of(record: &serde_json::Value) -> Source {
    let field = |k: &str| {
        record
            .get(k)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
    };
    if field("_TRANSPORT") == "kernel" {
        return Source::Kernel;
    }
    match field("COREDUMP_COMM") {
        "" => {}
        "bigame-ui" => return Source::BiGame,
        "bigame-daemon" => return Source::Helper,
        "falcond" => return Source::Falcond,
        c if c.starts_with("gamescope") => return Source::Gamescope,
        _ => return Source::Other,
    }
    if let Some(source) = [field("_SYSTEMD_UNIT"), field("UNIT")]
        .into_iter()
        .find_map(unit_source)
    {
        return source;
    }
    match (field("SYSLOG_IDENTIFIER"), field("_COMM")) {
        ("bigame-ui", _) => Source::BiGame,
        ("gamescope", _) | (_, "gamescope-wl") => Source::Gamescope,
        ("steam", _) => Source::Steam,
        ("polkitd" | "pkexec", _) => Source::Polkit,
        (_, "power-profiles-") => Source::PowerProfiles,
        _ => Source::Other,
    }
}

/// Where a record belongs once its message is known, or `None` to drop it.
///
/// Polkit and pkexec records are kept only when they concern Big Game Mode;
/// kernel records only when they concern graphics or the scheduler; Steam's
/// stream only for the components that write into it. A line in the UI's
/// stream that is not the UI's own (`tracing` wrote it) is attributed the
/// same way, since a game Big Game Mode starts writes there.
fn keep(source: Source, message: &str) -> Option<Source> {
    let lower = message.to_ascii_lowercase();
    match source {
        Source::Kernel => KERNEL_KEYWORDS
            .iter()
            .any(|k| lower.contains(k))
            .then_some(source),
        Source::Polkit => (lower.contains("biglinux")
            || lower.contains("bigame")
            // The install Big Game Mode offers (app.rs), run through pkexec.
            || lower.contains("pacman -s --needed --noconfirm"))
        .then_some(source),
        Source::Steam => component_of(message),
        Source::BiGame if tracing_level(message).is_none() => {
            Some(component_of(message).unwrap_or(source))
        }
        _ => Some(source),
    }
}

/// Parse `journalctl -o json` output, one record per line.
///
/// Returns the entries worth showing (`keep`) and the cursor of the last
/// record read, for the next incremental read.
#[must_use]
pub fn parse_journal(output: &str) -> (Vec<Entry>, Option<String>) {
    let mut entries = Vec::new();
    let mut cursor = None;
    for line in output.lines() {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if let Some(c) = record.get("__CURSOR").and_then(serde_json::Value::as_str) {
            cursor = Some(c.to_owned());
        }
        // MESSAGE is a string, or an array of bytes when it is not UTF-8.
        let message = match record.get("MESSAGE") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(bytes)) => String::from_utf8_lossy(
                &bytes
                    .iter()
                    .filter_map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
                    .collect::<Vec<u8>>(),
            )
            .into_owned(),
            _ => continue,
        };
        let message = strip_ansi(cut(&message));
        let Some(source) = keep(source_of(&record), &message) else {
            continue;
        };
        let priority = record
            .get("PRIORITY")
            .and_then(serde_json::Value::as_str)
            .and_then(|p| p.parse().ok());
        let time_us = record
            .get("__REALTIME_TIMESTAMP")
            .and_then(serde_json::Value::as_str)
            .and_then(|t| t.parse().ok())
            .unwrap_or(0);
        let problem =
            priority.is_some_and(|p| p <= 3) || classify(None, &message) >= Level::Warning;
        let (level, message) = match tracing_level(&message) {
            _ if !problem && scheduler_chatter(source, &message) => (Level::Debug, message),
            // An ordinary line can still report a confirmation.
            Some((Level::Info, text)) => {
                let level = if classify(None, text) == Level::Success {
                    Level::Success
                } else {
                    Level::Info
                };
                (level, text.to_owned())
            }
            Some((level, text)) => (level, text.to_owned()),
            None => (classify(priority, &message), message),
        };
        entries.push(Entry {
            time_us,
            source,
            level,
            message,
        });
    }
    (entries, cursor)
}

/// The entries among the journal's last `lines` records.
///
/// # Errors
/// Returns an error if `journalctl` cannot be run or reports a failure.
pub fn read(lines: u32) -> anyhow::Result<Vec<Entry>> {
    Ok(parse_journal(&journal(lines, None)?).0)
}

/// What the journal has, after `cursor` if given, one record per line.
fn journal(lines: u32, cursor: Option<&str>) -> anyhow::Result<String> {
    journal_output(std::process::Command::new("journalctl").args(journal_args(lines, cursor)))
}

/// What `journalctl` printed, or why it failed.
fn journal_output(journalctl: &mut std::process::Command) -> anyhow::Result<String> {
    let output = journalctl.output().context("run journalctl")?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let reason = String::from_utf8_lossy(&output.stderr);
    match reason.trim() {
        "" => anyhow::bail!("journalctl: {}", output.status),
        reason => anyhow::bail!("journalctl: {reason}"),
    }
}

// ── Log files ───────────────────────────────────────────────────────────────

/// The most read from one file at a time. A first read shows the end of the
/// file; later reads continue from where the last one stopped.
pub const FILE_TAIL: u64 = 64 * 1024;

/// A file not written to in this long is not read: the journal read covers
/// the same twelve hours.
const FILE_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(12 * 3600);

/// How a log file is written.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FileFormat {
    /// Steam's `console_log.txt`: `[YYYY-MM-DD HH:MM:SS] text`, local time.
    SteamConsole,
    /// `OptiScaler.log`: `[HH:MM:SS.ffffff] [W] text`, local time, no date;
    /// for the game named.
    OptiScaler(String),
}

/// A log file to read.
struct LogFile {
    path: PathBuf,
    /// The log it is: the same for the one in a game's folder and the copy AI
    /// Graphics keeps of it.
    id: PathBuf,
    format: FileFormat,
}

/// The log files to read now: Steam's console log in every Steam root, and
/// the `OptiScaler.log` of every game AI Graphics installed `OptiScaler` in —
/// in the game's folder, or the copy AI Graphics kept when it removed it.
fn log_files() -> Vec<LogFile> {
    log_files_in(&crate::paths::home_dir(), &crate::graphics::state_dir())
}

fn log_files_in(home: &Path, state: &Path) -> Vec<LogFile> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for root in [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ] {
        // ~/.steam/steam is normally a link to ~/.local/share/Steam.
        if let Ok(path) = root.join("logs/console_log.txt").canonicalize()
            && seen.insert(path.clone())
        {
            out.push(LogFile {
                id: path.clone(),
                path,
                format: FileFormat::SteamConsole,
            });
        }
    }
    let Ok(dirs) = std::fs::read_dir(state) else {
        return out;
    };
    for dir in dirs.flatten() {
        let key = dir.file_name().to_string_lossy().into_owned();
        let Ok(Some(m)) = crate::graphics::manifest::Manifest::load(state, &key) else {
            continue;
        };
        let title = m.title.clone().or(m.process.clone()).unwrap_or(key.clone());
        for generated in &m.generated {
            let is_log = generated
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("log"));
            if !is_log {
                continue;
            }
            let kept = state.join(&key).join("last-run");
            if let Some(path) = [&m.install_root, &kept]
                .into_iter()
                .filter_map(|root| resolve_inside(root, generated).ok())
                .find(|path| path.is_file())
                && seen.insert(path.clone())
            {
                out.push(LogFile {
                    path,
                    id: state.join(&key).join(generated),
                    format: FileFormat::OptiScaler(title.clone()),
                });
            }
        }
    }
    out
}

/// The most kept of a log's start to know it again: past the time of its
/// first line, to the microsecond in `OptiScaler`'s.
const HEAD: u64 = 64;

/// Where the last read of a log file stopped.
#[derive(Debug, Clone)]
struct Place {
    offset: u64,
    /// The file's first bytes, at most [`HEAD`].
    head: Vec<u8>,
}

/// What is new in `path` since `place`: whole lines only, at most
/// [`FILE_TAIL`] bytes, and the place to continue from.
///
/// A file that is shorter, or that starts otherwise, was written anew or
/// rotated, and is read from its end again, unless nothing was written to it
/// for [`FILE_MAX_AGE`]. A line still being written waits for the next read.
fn read_new(path: &Path, place: Option<&Place>) -> Option<(String, Place)> {
    let mut file = open_plain(path).ok()?;
    let meta = file.metadata().ok()?;
    let len = meta.len();
    let mut head = Vec::new();
    file.by_ref().take(HEAD).read_to_end(&mut head).ok()?;
    let place = place.filter(|p| p.offset <= len && head.starts_with(&p.head));
    let age = meta.modified().ok().and_then(|m| m.elapsed().ok());
    if place.is_none() && age.is_some_and(|age| age >= FILE_MAX_AGE) {
        return None;
    }
    let from = place.map_or(0, |p| p.offset);
    let start = from.max(len.saturating_sub(FILE_TAIL));
    if start >= len {
        return Some((String::new(), Place { offset: len, head }));
    }
    file.seek(std::io::SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(len - start).read_to_end(&mut buf).ok()?;
    // Cut into the middle of a line: that line starts before what was read.
    let skip = if start > from {
        buf.iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |i| i + 1)
    } else {
        0
    };
    let end = buf[skip..]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(skip, |i| skip + i + 1);
    let text = String::from_utf8_lossy(&buf[skip..end]).into_owned();
    let offset = start + end as u64;
    Some((text, Place { offset, head }))
}

/// A calendar date: year, month, day.
type Date = (i32, u32, u32);
/// A time of day: hours, minutes, seconds.
type Clock = (u32, u32, u32);

/// Local calendar time to seconds since the epoch.
fn local_epoch(date: Date, time: Clock) -> Option<i64> {
    // SAFETY: an all-zero `tm` is a valid value; mktime reads and normalizes
    // only the struct it is given.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = date.0.checked_sub(1900)?;
    tm.tm_mon = i32::try_from(date.1).ok()? - 1;
    tm.tm_mday = i32::try_from(date.2).ok()?;
    tm.tm_hour = i32::try_from(time.0).ok()?;
    tm.tm_min = i32::try_from(time.1).ok()?;
    tm.tm_sec = i32::try_from(time.2).ok()?;
    // Let the time zone database decide whether summer time applied.
    tm.tm_isdst = -1;
    // SAFETY: `tm` is a valid, exclusively borrowed struct.
    let t = unsafe { libc::mktime(&raw mut tm) };
    (t != -1).then_some(t)
}

/// The local calendar date and time of day of `epoch`.
fn local_date(epoch: i64) -> Option<(Date, Clock)> {
    // SAFETY: an all-zero `tm` is a valid value for localtime_r to overwrite.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t: libc::time_t = epoch;
    // SAFETY: both pointers are to valid, exclusively borrowed values.
    if unsafe { libc::localtime_r(&raw const t, &raw mut tm) }.is_null() {
        return None;
    }
    Some((
        (
            tm.tm_year.checked_add(1900)?,
            u32::try_from(tm.tm_mon + 1).ok()?,
            u32::try_from(tm.tm_mday).ok()?,
        ),
        (
            u32::try_from(tm.tm_hour).ok()?,
            u32::try_from(tm.tm_min).ok()?,
            u32::try_from(tm.tm_sec).ok()?,
        ),
    ))
}

fn micros(epoch: i64, fraction_us: u64) -> Option<u64> {
    u64::try_from(epoch)
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(fraction_us)
}

/// `HH:MM:SS`, if it is a time of day.
fn clock(text: &str) -> Option<Clock> {
    let mut parts = text.split(':').map(str::parse);
    let time = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    (time.0 < 24 && time.1 < 60 && time.2 <= 60).then_some(time)
}

/// `[YYYY-MM-DD HH:MM:SS] text` → its date, time and text.
fn steam_console_line(line: &str) -> Option<(Date, Clock, &str)> {
    let rest = line.strip_prefix('[')?;
    let (stamp, text) = rest.split_once("] ")?;
    let (date, time) = stamp.split_once(' ')?;
    let mut d = date.split('-');
    let date = (
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
    );
    Some((date, clock(time)?, text))
}

/// The lines of Steam's console log that say what happened to a game: the
/// command it was started with, the launch's progress, and its exit.
fn steam_console_worth_showing(text: &str) -> bool {
    text.starts_with("Game process added")
        || text.starts_with("Game process removed")
        || (text.starts_with("GameAction [")
            && ["changed task to", "failed", "error"]
                .iter()
                .any(|w| text.contains(w)))
}

fn parse_steam_console(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|line| {
            let (date, time, text) = steam_console_line(line)?;
            if !steam_console_worth_showing(text) {
                return None;
            }
            Some(Entry {
                time_us: micros(local_epoch(date, time)?, 0)?,
                source: Source::Steam,
                level: classify(None, text),
                message: text.to_owned(),
            })
        })
        .collect()
}

/// `[HH:MM:SS.ffffff] [W] text` → its time of day, microseconds, level
/// letter and text.
fn optiscaler_line(line: &str) -> Option<(Clock, u64, char, &str)> {
    let rest = line.strip_prefix('[')?;
    let (stamp, rest) = rest.split_once("] [")?;
    let (level, text) = rest.split_once(']')?;
    let level = level.chars().next()?;
    let (hms, fraction) = stamp.split_once('.').unwrap_or((stamp, "0"));
    // Six digits are microseconds; fewer are padded, more cut.
    let micros = format!("{fraction:0<6.6}").parse().ok()?;
    Some((clock(hms)?, micros, level, text.trim()))
}

/// `OptiScaler` prints its banner at warning level; it is not a warning.
fn optiscaler_banner(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.chars().all(|c| c == '-')
        || [
            "optiscaler v",
            "freely downloadable",
            "github :",
            "nexus  :",
            "scammed",
            "multiplayer",
        ]
        .iter()
        .any(|w| lower.contains(w))
}

/// How many lines that differ only in their numbers one read keeps.
const REPEATS: usize = 3;

/// A message with its numbers taken out, to tell repeats apart from news.
fn shape(message: &str) -> String {
    message.chars().filter(|c| !c.is_ascii_digit()).collect()
}

/// `OptiScaler.log` for `title`, written up to `modified` (seconds since the
/// epoch). The log has times but no dates; a line whose time is later than
/// the file's last change was written the day before.
fn parse_optiscaler(text: &str, title: &str, modified: i64) -> Vec<Entry> {
    let Some((date, last)) = local_date(modified) else {
        return Vec::new();
    };
    let seconds = |t: (u32, u32, u32)| t.0 * 3600 + t.1 * 60 + t.2;
    let mut out: Vec<Entry> = Vec::new();
    let mut shapes: HashMap<String, usize> = HashMap::new();
    for line in text.lines() {
        let Some((time, fraction, letter, message)) = optiscaler_line(line) else {
            continue;
        };
        let level = match letter {
            'E' | 'C' => Level::Error,
            'W' if optiscaler_banner(message) => Level::Info,
            'W' => Level::Warning,
            'I' => Level::Info,
            // Debug and trace: at those levels the log runs to megabytes.
            _ => continue,
        };
        if message.is_empty() {
            continue;
        }
        let Some(mut epoch) = local_epoch(date, time) else {
            continue;
        };
        if seconds(time) > seconds(last) + 60 {
            epoch -= 86_400;
        }
        // Per-frame warnings repeat for minutes, differing only in a frame
        // number; a few say it.
        let seen = shapes.entry(shape(message)).or_insert(0);
        *seen += 1;
        if *seen > REPEATS {
            continue;
        }
        let Some(time_us) = micros(epoch, fraction) else {
            continue;
        };
        out.push(Entry {
            time_us,
            source: Source::OptiScaler,
            level,
            message: format!("{title}: {message}"),
        });
    }
    out
}

/// Reads the journal and the log files, each from where it last stopped.
///
/// Kept by the caller between reads; a clone of it can go to a worker thread
/// and come back in its place.
#[derive(Debug, Clone, Default)]
pub struct Reader {
    cursor: Option<String>,
    /// By [`LogFile::id`].
    places: HashMap<PathBuf, Place>,
    behind: bool,
}

impl Reader {
    /// Whether the last read left records in the journal for the next.
    #[must_use]
    pub const fn behind(&self) -> bool {
        self.behind
    }

    /// Everything new since the last read, oldest first, and why the journal
    /// is not in it, if it could not be read.
    ///
    /// Of the journal, the last `lines` records on the first read and the next
    /// `lines` after. A log file that cannot be read is skipped.
    pub fn read(&mut self, lines: u32) -> (Vec<Entry>, anyhow::Result<()>) {
        let journal = journal(lines, self.cursor.as_deref());
        self.take(lines, journal, log_files())
    }

    fn take(
        &mut self,
        lines: u32,
        journal: anyhow::Result<String>,
        files: Vec<LogFile>,
    ) -> (Vec<Entry>, anyhow::Result<()>) {
        let mut entries = Vec::new();
        self.behind = false;
        let read = journal.map(|output| {
            let (parsed, cursor) = parse_journal(&output);
            entries = parsed;
            self.behind = self.cursor.is_some()
                && cursor.is_some()
                && u32::try_from(output.lines().count()).is_ok_and(|n| n >= lines);
            if cursor.is_some() {
                self.cursor = cursor;
            }
        });
        for LogFile { path, id, format } in files {
            let Some((text, next)) = read_new(&path, self.places.get(&id)) else {
                continue;
            };
            self.places.insert(id, next);
            if text.is_empty() {
                continue;
            }
            entries.extend(match &format {
                FileFormat::SteamConsole => parse_steam_console(&text),
                FileFormat::OptiScaler(title) => {
                    let modified = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                        .and_then(|d| i64::try_from(d.as_secs()).ok())
                        .unwrap_or(0);
                    parse_optiscaler(&text, title, modified)
                }
            });
        }
        // The files' lines interleave with the journal's.
        entries.sort_by_key(|e| e.time_us);
        (entries, read)
    }
}

// ── Writing to the journal ──────────────────────────────────────────────────

/// journald's socket for its native protocol.
const JOURNAL_SOCKET: &str = "/run/systemd/journal/socket";

/// The most of one message sent, or shown; journald takes a datagram of a few
/// hundred kilobytes at most, and no log line of ours comes near this.
const MESSAGE_MAX: usize = 48 * 1024;

/// The first [`MESSAGE_MAX`] bytes of `message`.
fn cut(message: &str) -> &str {
    let mut end = message.len().min(MESSAGE_MAX);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    &message[..end]
}

/// One record in journald's native protocol: `KEY=value` per line, or — for a
/// value with a newline in it — `KEY`, a newline, the value's length as a
/// 64-bit little-endian integer, the value, and a newline.
#[must_use]
pub fn native_record(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in fields {
        out.extend_from_slice(key.as_bytes());
        if value.contains('\n') {
            out.push(b'\n');
            out.extend_from_slice(&(value.len() as u64).to_le_bytes());
        } else {
            out.push(b'=');
        }
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

/// Writes records straight to the journal, as `SYSLOG_IDENTIFIER` given.
///
/// Why not standard output: started from a menu entry the desktop launches
/// as a systemd service, it reaches the journal; launched as a scope (the
/// way most desktops start applications), from a file manager or at login
/// on a desktop without systemd integration, it goes to whatever started it
/// — often nowhere at all. Sent here, the Logs page and a support report see
/// it however Big Game Mode was started.
#[derive(Debug)]
pub struct JournalSink {
    socket: std::os::unix::net::UnixDatagram,
}

impl JournalSink {
    /// A sink, if this system has a journal to send to.
    #[must_use]
    pub fn open() -> Option<Self> {
        if !Path::new(JOURNAL_SOCKET).exists() {
            return None;
        }
        let socket = std::os::unix::net::UnixDatagram::unbound().ok()?;
        Some(Self { socket })
    }

    /// Send one message at syslog `priority` (3 error … 7 debug).
    ///
    /// # Errors
    /// Returns an error if journald does not take the datagram.
    pub fn send(&self, identifier: &str, priority: u8, message: &str) -> std::io::Result<()> {
        self.send_with(identifier, priority, message, &[])
    }

    /// [`Self::send`] with fields of its own beside the message, such as
    /// `BIGAME_GAME`, so `journalctl BIGAME_GAME=…` finds every record about a
    /// game. Names must be journal field names (`[A-Z0-9_]`, not starting
    /// with `_`); others are dropped rather than sent malformed.
    ///
    /// # Errors
    /// Returns an error if journald does not take the datagram.
    pub fn send_with(
        &self,
        identifier: &str,
        priority: u8,
        message: &str,
        fields: &[(String, String)],
    ) -> std::io::Result<()> {
        let priority = priority.to_string();
        let mut all: Vec<(&str, &str)> = vec![
            ("MESSAGE", cut(message)),
            ("PRIORITY", &priority),
            ("SYSLOG_IDENTIFIER", identifier),
        ];
        all.extend(
            fields
                .iter()
                .filter(|(k, _)| journal_field_name(k))
                .map(|(k, v)| (k.as_str(), v.as_str())),
        );
        let record = native_record(&all);
        self.socket.send_to(&record, JOURNAL_SOCKET).map(|_| ())
    }
}

/// A name journald accepts for a field of the caller's: upper-case letters,
/// digits and `_`, not starting with `_` (those are journald's own) or a
/// digit, at most 64 bytes.
#[must_use]
pub fn journal_field_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with(|c: char| c == '_' || c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// The fields of a tracing event worth a journal field of their own, and
/// the journal name each gets: who and what a record is about, so the
/// records of one game, process or launcher can be selected.
pub const STRUCTURED_FIELDS: &[(&str, &str)] = &[
    ("game", "BIGAME_GAME"),
    ("pid", "BIGAME_PID"),
    ("process", "BIGAME_PROCESS"),
    ("profile", "BIGAME_PROFILE"),
    ("launcher", "BIGAME_LAUNCHER"),
    ("app", "BIGAME_APP"),
    ("preset", "BIGAME_PRESET"),
    ("op", "BIGAME_OPERATION"),
];

/// Whether standard output already goes to the journal.
///
/// systemd sets `JOURNAL_STREAM` to the device and inode of the stream it
/// connected, and the variable is inherited, so the descriptor is compared,
/// not just the variable read. The variable can also be wrong: KDE Plasma
/// starts an application as `app-…@….service` with the launcher's own
/// environment in `Environment=`, which overrides the one systemd sets, so
/// the application gets Plasma's `JOURNAL_STREAM` while its standard output
/// is a stream of its own, and every record was written twice. A descriptor
/// connected to journald's stdout socket is therefore the journal whatever the
/// variable says.
#[must_use]
pub fn stdout_is_journal() -> bool {
    connected_to_journal(libc::STDOUT_FILENO) || matches_journal_stream(libc::STDOUT_FILENO)
}

fn matches_journal_stream(fd: libc::c_int) -> bool {
    let Ok(stream) = std::env::var("JOURNAL_STREAM") else {
        return false;
    };
    let Some((dev, ino)) = stream.split_once(':') else {
        return false;
    };
    let (Ok(dev), Ok(ino)) = (dev.parse::<u64>(), ino.parse::<u64>()) else {
        return false;
    };
    // SAFETY: an all-zero `stat` is a valid value for fstat to overwrite.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat on a descriptor number writes only into `st`.
    if unsafe { libc::fstat(fd, &raw mut st) } != 0 {
        return false;
    }
    st.st_dev == dev && st.st_ino == ino
}

/// Whether `fd` is a Unix stream connected to journald's stdout socket.
fn connected_to_journal(fd: libc::c_int) -> bool {
    const STDOUT_SOCKET: &[u8] = b"/run/systemd/journal/stdout";
    // SAFETY: an all-zero `sockaddr_un` is a valid value for getpeername to
    // overwrite.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let Ok(mut len) = libc::socklen_t::try_from(std::mem::size_of::<libc::sockaddr_un>()) else {
        return false;
    };
    // SAFETY: getpeername writes at most `len` bytes into `addr` and stores
    // the length it wrote in `len`; a descriptor that is not a connected
    // socket makes it fail without writing.
    if unsafe { libc::getpeername(fd, (&raw mut addr).cast(), &raw mut len) } != 0 {
        return false;
    }
    if libc::c_int::from(addr.sun_family) != libc::AF_UNIX {
        return false;
    }
    let path: Vec<u8> = addr
        .sun_path
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| c.to_ne_bytes()[0])
        .collect();
    path == STDOUT_SOCKET
}

/// Mask personal data in text meant to leave the machine.
///
/// The home directory becomes `~`, the user name `<user>`, and the host name
/// `<host>`. The home folder's own name counts as the user's. A name of one or
/// two letters, which ordinary words hold, is masked only where it is a whole
/// folder of a path. Applied to exports, not to what is shown on screen.
#[must_use]
pub fn redact(text: &str, home: &str, user: &str, host: &str) -> String {
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    // The root folder, a service's home, is in every path.
    let home = home.trim_end_matches('/');
    let folder = home.rsplit('/').next().unwrap_or_default();
    let mut masks = [
        (home, "~"),
        (user, "<user>"),
        (folder, "<user>"),
        (host, "<host>"),
    ];
    // One name can hold another.
    masks.sort_by_key(|(value, _)| std::cmp::Reverse(value.len()));
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let found = masks.iter().find(|(value, _)| {
            let Some(after) = text[at..].strip_prefix(value) else {
                return false;
            };
            match value.len() {
                0 => false,
                // A copy beside it (`/home/ana-old`) starts with its name.
                _ if *value == home => !after.starts_with(char::is_alphanumeric),
                1 | 2 => !after.starts_with(in_name) && text[..at].ends_with(['/', '\\']),
                _ => true,
            }
        });
        if let Some((value, mask)) = found {
            out.push_str(mask);
            at += value.len();
        } else {
            out.push(c);
            at += c.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_connected_to_journald_is_the_journal_whatever_the_variable() {
        use std::os::fd::AsRawFd as _;
        // A descriptor that is not connected to journald is not.
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(!connected_to_journal(a.as_raw_fd()));
        // One that is, is: what an application started by KDE Plasma has on
        // standard output while its JOURNAL_STREAM names Plasma's stream.
        // Only where journald runs (not in a build chroot).
        if let Ok(stream) = std::os::unix::net::UnixStream::connect("/run/systemd/journal/stdout") {
            assert!(connected_to_journal(stream.as_raw_fd()));
        }
    }

    #[test]
    fn a_tracing_line_keeps_its_own_level() {
        let (level, text) =
            tracing_level(" INFO turbo: turbo on verified=1 per_game=1 skipped=0 failed=0")
                .unwrap();
        assert_eq!(level, Level::Info);
        assert_eq!(
            text,
            "turbo: turbo on verified=1 per_game=1 skipped=0 failed=0"
        );
        let (level, text) = tracing_level(
            "2026-09-24T15:03:02.350657Z  WARN bigame_daemon::polkit: denied by policy",
        )
        .unwrap();
        assert_eq!(level, Level::Warning);
        assert_eq!(text, "bigame_daemon::polkit: denied by policy");
        assert_eq!(tracing_level("ERROR x: y").unwrap().0, Level::Error);
        assert!(tracing_level("info(daemon): activating profile 'supertuxkart'").is_none());
        assert!(tracing_level("Failed to set text from markup").is_none());
        // Not a timestamp, so not the level after it.
        assert!(tracing_level("2026-09-24 WARN x").is_none());
    }

    #[test]
    fn falcond_warnings_inside_info_records_are_warnings() {
        // A real falcond line, logged at priority 6.
        assert_eq!(
            classify(
                Some(6),
                "warning(daemon): failed to switch scx scheduler: error.MethodCallFailed"
            ),
            Level::Error,
            "a failure is an error whatever priority it was logged at"
        );
        assert_eq!(
            classify(
                Some(6),
                "warning(dbus): D-Bus error: org.freedesktop.DBus.Error.ServiceUnknown"
            ),
            Level::Error
        );
        assert_eq!(
            classify(Some(6), "warning(config): no system.conf"),
            Level::Warning
        );
        assert_eq!(
            classify(
                Some(6),
                "info(daemon): activating profile 'Proton' (scx=lavd)"
            ),
            Level::Success
        );
        assert_eq!(
            classify(Some(6), "info(daemon): reloaded 11 profiles"),
            Level::Info
        );
        assert_eq!(classify(Some(3), "anything"), Level::Error);
        assert_eq!(classify(Some(4), "anything"), Level::Warning);
    }

    #[test]
    fn a_masked_gvfs_monitor_is_not_an_error() {
        // A real line, printed by GVfs inside bigame-ui at priority 6.
        let gvfs = "invoking IsSupported() failed for remote volume monitor with dbus name \
                    org.gtk.vfs.GPhoto2VolumeMonitor:: GDBus.Error:org.freedesktop.DBus.Error.\
                    NameHasNoOwner: Could not activate remote peer \
                    'org.gtk.vfs.GPhoto2VolumeMonitor': activation request failed: unit is \
                    masked (g-dbus-error-quark, 3)";
        assert_eq!(classify(Some(6), gvfs), Level::Debug);
        assert_eq!(
            classify(Some(3), gvfs),
            Level::Error,
            "the priority still wins"
        );
        assert_eq!(
            classify(Some(6), "thread 'main' panicked at src/x.rs:1:1"),
            Level::Error
        );
    }

    #[test]
    fn a_driver_that_can_show_a_panic_is_not_a_panic() {
        // Real lines, printed by the kernel at every boot at priority 6.
        for line in [
            "amdgpu 0000:01:00.0: [drm] Registered 5 planes with drm panic",
            "simple-framebuffer simple-framebuffer.0: [drm] Registered 1 planes with drm panic",
        ] {
            assert_eq!(classify(Some(6), line), Level::Debug, "{line}");
        }
        assert_eq!(
            classify(Some(0), "Kernel panic - not syncing: Fatal exception"),
            Level::Error
        );
    }

    #[test]
    fn what_other_components_say_at_every_start_is_not_a_problem() {
        // Real lines, from bigame-ui's own output, at the priority the
        // journal gave them.
        assert_eq!(
            classify(
                Some(4),
                "Vulkan: Loader Message: loader_create_device_chain: Failed to find \
                 'vkGetInstanceProcAddr' in layer \"liblsfg-vk-layer.so\".  Skipping layer."
            ),
            Level::Debug
        );
        assert_eq!(
            classify(
                Some(4),
                "Using GtkSettings:gtk-application-prefer-dark-theme with libadwaita is \
                 unsupported. Please use AdwStyleManager:color-scheme instead."
            ),
            Level::Debug
        );
        // Another layer the loader cannot load is still an error.
        assert_eq!(
            classify(
                Some(4),
                "Vulkan: Loader Message: loader_create_device_chain: Failed to find \
                 'vkGetInstanceProcAddr' in layer \"libVkLayer_other.so\".  Skipping layer."
            ),
            Level::Error
        );
    }

    #[test]
    fn the_levels_of_game_components_are_read_from_their_own_prefixes() {
        // Real lines from Steam's stream.
        assert_eq!(
            classify(
                Some(6),
                "[gamescope] [Error] xdg_backend: Compositor released us but we were not acquired. Oh no."
            ),
            Level::Error
        );
        assert_eq!(
            classify(
                Some(6),
                "[2026-09-27 17:28:31.181] [MANGOHUD] [warning] [vulkan.cpp:1] Present mode is not supported"
            ),
            Level::Warning
        );
        assert_eq!(
            classify(
                Some(6),
                "0180:err:module:import_dll Library Qt5Pdf.dll not found"
            ),
            Level::Error
        );
        assert_eq!(
            classify(
                Some(6),
                "00d4:fixme:wineusb:add_usb_device Interface 1 has 2 alternate settings"
            ),
            Level::Debug
        );
        assert_eq!(
            classify(Some(6), "vkBasalt info: effects = cas"),
            Level::Info
        );
        assert_eq!(
            classify(
                Some(6),
                "pam_unix(sudo:session): session opened for user ruscher(uid=1000) by (uid=0)"
            ),
            Level::Debug
        );
    }

    #[test]
    fn a_games_output_is_attributed_to_the_component_that_wrote_it() {
        for (line, source) in [
            (
                "[gamescope] [Info]  wlserver: Running compositor on wayland display 'gamescope-0'",
                Source::Gamescope,
            ),
            (
                "[Gamescope WSI] Forcing on VK_EXT_swapchain_maintenance1.",
                Source::Gamescope,
            ),
            (
                "[2026-09-27 17:25:33.479] [MANGOHUD] [info] [gpu.cpp:90] Set renderD128 as active GPU",
                Source::MangoHud,
            ),
            (
                "vkBasalt info: config file: /home/u/.config/vkBasalt/vkBasalt.conf",
                Source::VkBasalt,
            ),
            ("lsfg-vk: frame generation enabled", Source::Lsfg),
            ("wineserver: NTSync up and running!", Source::Wine),
            (
                "pressure-vessel-wrap[1234]: W: Extra environment variable WAYLAND_DISPLAY set",
                Source::Wine,
            ),
        ] {
            assert_eq!(component_of(line), Some(source), "{line}");
        }
        // The client's own chatter belongs to none of them.
        assert_eq!(component_of("Manifest download: send request"), None);
    }

    #[test]
    fn an_nvidia_xid_is_shown_as_an_error() {
        // As the lab laptop's kernel logged them, both at warning priority.
        let journal = r#"{"__CURSOR":"s=1","__REALTIME_TIMESTAMP":"1790200000000000","_TRANSPORT":"kernel","PRIORITY":"4","MESSAGE":"NVRM: GPU at PCI:0000:01:00: GPU-dbe116b8-a325-0daf-c382-c87c94a4bf0b"}
{"__CURSOR":"s=2","__REALTIME_TIMESTAMP":"1790200000000001","_TRANSPORT":"kernel","PRIORITY":"4","MESSAGE":"NVRM: Xid (PCI:0000:01:00): 32, pid=177594, name=SOTTR.exe, channel 0x00000023 intr 00040000"}
"#;
        let (entries, _) = parse_journal(journal);
        assert_eq!(entries.len(), 2, "{entries:#?}");
        assert!(entries.iter().all(|e| e.source == Source::Kernel));
        assert_eq!(entries[0].level, Level::Warning);
        assert_eq!(entries[1].level, Level::Error);
    }

    #[test]
    fn records_are_attributed_and_filtered() {
        let journal = r#"{"__CURSOR":"s=1","__REALTIME_TIMESTAMP":"1790200000000000","_SYSTEMD_UNIT":"falcond.service","PRIORITY":"6","MESSAGE":"info(daemon): activating profile 'Proton'"}
{"__CURSOR":"s=2","__REALTIME_TIMESTAMP":"1790200000000001","_TRANSPORT":"kernel","PRIORITY":"4","MESSAGE":"amdgpu 0000:03:00.0: ring gfx timeout"}
{"__CURSOR":"s=3","__REALTIME_TIMESTAMP":"1790200000000002","_TRANSPORT":"kernel","PRIORITY":"6","MESSAGE":"usb 1-2: new device"}
{"__CURSOR":"s=4","__REALTIME_TIMESTAMP":"1790200000000003","SYSLOG_IDENTIFIER":"bigame-ui","PRIORITY":"6","MESSAGE":"\u001b[32m INFO\u001b[0m turbo on verified=1"}
{"__CURSOR":"s=5","__REALTIME_TIMESTAMP":"1790200000000004","SYSLOG_IDENTIFIER":"polkitd","PRIORITY":"5","MESSAGE":"Registered Authentication Agent for unix-session:2"}
"#;
        let (entries, cursor) = parse_journal(journal);
        assert_eq!(
            cursor.as_deref(),
            Some("s=5"),
            "the last record's cursor, even if filtered"
        );
        assert_eq!(entries.len(), 3, "{entries:#?}");
        assert_eq!(entries[0].source, Source::Falcond);
        assert_eq!(entries[1].source, Source::Kernel);
        assert_eq!(entries[1].level, Level::Warning);
        assert_eq!(entries[2].source, Source::BiGame);
        assert!(
            !entries[2].message.contains('\u{1b}'),
            "ANSI colors are stripped"
        );
    }

    #[test]
    fn steam_power_profiles_crashes_and_units_are_attributed() {
        let journal = r#"{"__CURSOR":"s=1","__REALTIME_TIMESTAMP":"1","SYSLOG_IDENTIFIER":"steam","_COMM":"srt-logger","PRIORITY":"6","MESSAGE":"[2026-09-27 18:29:57] Manifest download: send request"}
{"__CURSOR":"s=2","__REALTIME_TIMESTAMP":"2","SYSLOG_IDENTIFIER":"steam","_COMM":"srt-logger","PRIORITY":"6","MESSAGE":"vkBasalt info: effects = cas"}
{"__CURSOR":"s=3","__REALTIME_TIMESTAMP":"3","SYSLOG_IDENTIFIER":"power-profiles-daemon","_COMM":"power-profiles-","_SYSTEMD_UNIT":"power-profiles-daemon-biglinux-start.service","PRIORITY":"6","MESSAGE":"Switching to profile performance"}
{"__CURSOR":"s=4","__REALTIME_TIMESTAMP":"4","SYSLOG_IDENTIFIER":"systemd","_SYSTEMD_UNIT":"init.scope","UNIT":"falcond.service","PRIORITY":"3","MESSAGE":"falcond.service: Main process exited, code=dumped, status=11/SEGV"}
{"__CURSOR":"s=5","__REALTIME_TIMESTAMP":"5","SYSLOG_IDENTIFIER":"systemd-coredump","COREDUMP_COMM":"bigame-ui","PRIORITY":"2","MESSAGE":"Process 1234 (bigame-ui) of user 1000 dumped core."}
{"__CURSOR":"s=5b","__REALTIME_TIMESTAMP":"5","SYSLOG_IDENTIFIER":"systemd-coredump","COREDUMP_COMM":"firefox","UNIT":"falcond.service","PRIORITY":"2","MESSAGE":"Process 1235 (firefox) of user 1000 dumped core."}
{"__CURSOR":"s=6","__REALTIME_TIMESTAMP":"6","SYSLOG_IDENTIFIER":"pkexec","PRIORITY":"5","MESSAGE":"ruscher: Executing command [USER=root] [COMMAND=/usr/bin/pacman -S --needed --noconfirm vkbasalt]"}
{"__CURSOR":"s=7","__REALTIME_TIMESTAMP":"7","SYSLOG_IDENTIFIER":"pkexec","PRIORITY":"5","MESSAGE":"ruscher: Executing command [USER=root] [COMMAND=/usr/bin/something-else]"}
{"__CURSOR":"s=8","__REALTIME_TIMESTAMP":"8","SYSLOG_IDENTIFIER":"bigame-ui","PRIORITY":"6","MESSAGE":"[gamescope] [Info]  vblank: Using timerfd."}
"#;
        let (entries, _) = parse_journal(journal);
        let got: Vec<(Source, Level)> = entries.iter().map(|e| (e.source, e.level)).collect();
        assert_eq!(
            got,
            [
                (Source::VkBasalt, Level::Info),
                (Source::PowerProfiles, Level::Info),
                (Source::Falcond, Level::Error),
                (Source::BiGame, Level::Error),
                (Source::Other, Level::Error),
                (Source::Polkit, Level::Info),
                (Source::Gamescope, Level::Info),
            ],
            "{entries:#?}"
        );
    }

    #[test]
    fn the_query_ors_every_source_and_reads_incrementally() {
        let args = journal_args(200, Some("s=abc"));
        assert!(args.contains(&"--after-cursor=s=abc".to_owned()));
        assert!(args.contains(&"_TRANSPORT=kernel".to_owned()));
        assert!(args.contains(&"SYSLOG_IDENTIFIER=steam".to_owned()));
        assert!(
            args.iter()
                .any(|a| a.starts_with("--output-fields=MESSAGE,"))
        );
        let pluses = args.iter().filter(|a| *a == "+").count();
        let matches = args
            .iter()
            .filter(|a| a.contains('=') && !a.starts_with("--"))
            .count();
        assert_eq!(pluses, matches - 1);
        assert_eq!(matches, JOURNAL_MATCHES.len());
    }

    #[test]
    fn a_read_is_bounded_by_the_cursor_or_by_the_hours_never_by_both() {
        // journalctl refuses --since beside --after-cursor.
        let of = |cursor| {
            let args = journal_args(200, cursor);
            let has = |option: &str| args.iter().any(|a| a.starts_with(option));
            (has("--since="), has("--after-cursor="))
        };
        assert_eq!(of(None), (true, false));
        assert_eq!(of(Some("s=abc")), (false, true));
    }

    #[test]
    fn a_failed_journalctl_is_an_error_with_its_reason() {
        let run = |script: &str| {
            journal_output(std::process::Command::new("sh").args(["-c", script]))
                .map_err(|e| format!("{e:#}"))
        };
        assert_eq!(run("echo '{}'; echo hint >&2"), Ok("{}\n".to_owned()));
        assert_eq!(
            run("echo '{}'; echo 'No journal files were opened' >&2; exit 1"),
            Err("journalctl: No journal files were opened".to_owned())
        );
        assert_eq!(
            run("exit 1"),
            Err("journalctl: exit status: 1".to_owned()),
            "one that gives no reason"
        );
    }

    #[test]
    fn every_label_fits_the_column() {
        for source in [
            Source::BiGame,
            Source::Helper,
            Source::Falcond,
            Source::Kernel,
            Source::Gamescope,
            Source::Scheduler,
            Source::PowerProfiles,
            Source::Polkit,
            Source::Steam,
            Source::Wine,
            Source::MangoHud,
            Source::VkBasalt,
            Source::Lsfg,
            Source::OptiScaler,
            Source::Other,
        ] {
            assert!(source.label().len() <= LABEL_WIDTH, "{source:?}");
        }
    }

    #[test]
    fn steams_console_log_gives_launches_and_exits() {
        let text = "[2026-09-27 17:25:30] Game process added : AppID 750920 \"MANGOHUD=1 gamescope -W 3440 -- %command%\", ProcID 1499703, IP 0.0.0.0:0\n\
                    [2026-09-27 17:25:30] GameAction [AppID 750920, ActionID 2] : LaunchApp changed task to WaitingGameWindow with \"\"\n\
                    [2026-09-27 17:25:31] Loaded Config for Local Override Path for App ID 413080, Controller 0\n\
                    [2026-09-27 17:34:24] Game process removed: AppID 750920 \"MANGOHUD=1 gamescope\", ProcID 1499703\n\
                    not a line of Steam's\n";
        let entries = parse_steam_console(text);
        assert_eq!(entries.len(), 3, "{entries:#?}");
        assert!(entries.iter().all(|e| e.source == Source::Steam));
        assert!(entries[0].message.starts_with("Game process added"));
        assert!(entries[2].time_us > entries[0].time_us);
        assert_eq!(
            steam_console_line("[2026-09-27 17:25:30] x"),
            Some(((2026, 9, 27), (17, 25, 30), "x"))
        );
    }

    #[test]
    fn local_times_round_trip() {
        let epoch = local_epoch((2026, 9, 27), (17, 25, 30)).unwrap();
        assert_eq!(local_date(epoch), Some(((2026, 9, 27), (17, 25, 30))));
    }

    #[test]
    fn optiscaler_logs_keep_their_levels_and_drop_debug_and_floods() {
        let modified = local_epoch((2026, 9, 27), (16, 6, 5)).unwrap();
        let text = "[15:59:15.281895] [W] OptiScaler v0.9.4-final (7534ad0) loaded\n\
                    [15:59:15.281938] [W] ---------------------------------\n\
                    [15:59:15.281969] [W] DO NOT USE IN MULTIPLAYER GAMES\n\
                    [15:59:15.281974] [I] \n\
                    [15:59:15.281980] [D] Some debug detail\n\
                    [16:02:38.230586] [W] FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23976\n\
                    [16:02:38.230588] [W] FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23978\n\
                    [16:02:38.230589] [W] FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23980\n\
                    [16:02:38.230590] [W] FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23982\n\
                    [16:03:00.5] [E] Hooking failed\n\
                    [16:06:05.734852] [I] Unloading OptiScaler\n";
        let entries = parse_optiscaler(text, "SOTTR", modified);
        let got: Vec<(Level, &str)> = entries
            .iter()
            .map(|e| (e.level, e.message.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    Level::Info,
                    "SOTTR: OptiScaler v0.9.4-final (7534ad0) loaded"
                ),
                (Level::Info, "SOTTR: ---------------------------------"),
                (Level::Info, "SOTTR: DO NOT USE IN MULTIPLAYER GAMES"),
                (
                    Level::Warning,
                    "SOTTR: FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23976"
                ),
                (
                    Level::Warning,
                    "SOTTR: FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23978"
                ),
                (
                    Level::Warning,
                    "SOTTR: FSRFG_Dx12::DispatchCallback Dispatched with the same frame id! frameID: 23980"
                ),
                (Level::Error, "SOTTR: Hooking failed"),
                (Level::Info, "SOTTR: Unloading OptiScaler"),
            ]
        );
        let first = local_epoch((2026, 9, 27), (15, 59, 15)).unwrap();
        assert_eq!(
            entries[0].time_us,
            u64::try_from(first).unwrap() * 1_000_000 + 281_895
        );
        assert_eq!(entries[6].time_us % 1_000_000, 500_000);
        // Nanoseconds are cut to microseconds.
        let (_, micros, ..) = optiscaler_line("[15:59:15.281895999] [W] x").unwrap();
        assert_eq!(micros, 281_895);
        // Written before midnight, last changed after it.
        let after_midnight = local_epoch((2026, 9, 28), (0, 10, 0)).unwrap();
        let late = parse_optiscaler("[23:50:00.000000] [E] x\n", "g", after_midnight);
        assert_eq!(
            late[0].time_us,
            u64::try_from(local_epoch((2026, 9, 27), (23, 50, 0)).unwrap()).unwrap() * 1_000_000
        );
    }

    #[test]
    fn files_are_read_in_whole_lines_from_where_the_last_read_stopped() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.txt");
        std::fs::write(&path, "one\ntwo\nthr").unwrap();
        let (text, place) = read_new(&path, None).unwrap();
        assert_eq!(text, "one\ntwo\n", "a line still being written waits");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(b"ee\nfour\n").unwrap();
        let (text, place) = read_new(&path, Some(&place)).unwrap();
        assert_eq!(text, "three\nfour\n");
        assert_eq!(read_new(&path, Some(&place)).unwrap().0, "");
        // Rewritten shorter: read again from the start.
        std::fs::write(&path, "new\n").unwrap();
        assert_eq!(read_new(&path, Some(&place)).unwrap().0, "new\n");
    }

    #[test]
    fn a_log_written_anew_past_the_kept_offset_is_read_from_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("OptiScaler.log");
        std::fs::write(&path, "[10:00:00.000001] [I] first run\n").unwrap();
        let (_, place) = read_new(&path, None).unwrap();
        let second = "[11:00:00.000001] [I] second run\n[11:00:01.000001] [E] it failed\n";
        std::fs::write(&path, second).unwrap();
        assert_eq!(read_new(&path, Some(&place)).unwrap().0, second);
    }

    #[test]
    fn only_a_games_own_logs_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (state, game) = (dir.path().join("state"), dir.path().join("game"));
        std::fs::create_dir_all(state.join("steam-1")).unwrap();
        std::fs::create_dir(&game).unwrap();
        for file in ["private.log", "game/OptiScaler.log", "game/save.dat"] {
            std::fs::write(dir.path().join(file), "x\n").unwrap();
        }
        std::os::unix::fs::symlink(dir.path(), game.join("out")).unwrap();
        std::os::unix::fs::symlink("../private.log", game.join("link.log")).unwrap();
        let private = dir.path().join("private.log");
        let listed = |generated: &Path| {
            let manifest = serde_json::json!({
                "schema": 1, "game_key": "steam-1", "install_root": game,
                "source": {"component": "optiscaler", "version": "1", "url": null, "archive_sha256": null},
                "started_at": 0, "state": "installed", "entries": [], "generated": [generated],
            });
            let file = state.join("steam-1/manifest.json");
            std::fs::write(file, manifest.to_string()).unwrap();
            let files = log_files_in(dir.path(), &state).into_iter();
            files.map(|f| f.path).collect::<Vec<_>>()
        };
        let own = game.join("OptiScaler.log");
        assert_eq!(listed(Path::new("OptiScaler.log")), [own]);
        for refused in ["../private.log", "out/private.log", "link.log", "save.dat"] {
            assert!(listed(Path::new(refused)).is_empty(), "{refused}");
        }
        assert!(listed(&private).is_empty(), "an absolute path");
    }

    #[test]
    fn a_log_swapped_for_a_link_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let (other, log) = (dir.path().join("other"), dir.path().join("a.log"));
        std::fs::write(&other, "private\n").unwrap();
        std::os::unix::fs::symlink(&other, &log).unwrap();
        assert!(read_new(&log, None).is_none());
    }

    fn steam_log(path: &Path, id: &str) -> LogFile {
        LogFile {
            path: path.to_owned(),
            id: id.into(),
            format: FileFormat::SteamConsole,
        }
    }

    #[test]
    fn log_files_are_read_without_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("console_log.txt");
        std::fs::write(&path, "[2026-09-27 10:00:00] Game process added : 1\n").unwrap();
        let failed = Err(anyhow::anyhow!("no journal"));
        let (entries, read) = Reader::default().take(9, failed, vec![steam_log(&path, "steam")]);
        assert_eq!(entries.len(), 1);
        assert_eq!(read.unwrap_err().to_string(), "no journal");
    }

    #[test]
    fn a_kept_copy_continues_the_log_it_copies() {
        let dir = tempfile::tempdir().unwrap();
        let (first, copy) = (dir.path().join("a.log"), dir.path().join("kept.log"));
        std::fs::write(&first, "[2026-09-27 10:00:00] Game process added : 1\n").unwrap();
        std::fs::copy(&first, &copy).unwrap();
        let mut reader = Reader::default();
        let mut read = |path| {
            reader
                .take(9, Ok(String::new()), vec![steam_log(path, "a")])
                .0
        };
        assert_eq!(read(&first).len(), 1);
        assert_eq!(read(&copy).len(), 0);
    }

    #[test]
    fn an_old_kept_copy_is_not_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let (live, copy) = (dir.path().join("a.log"), dir.path().join("kept.log"));
        std::fs::write(&live, "[2026-09-27 10:00:00] Game process added : 1\n").unwrap();
        std::fs::write(&copy, "[2026-09-23 10:00:00] Game process added : 1\n").unwrap();
        let long_ago = std::time::SystemTime::now() - 2 * FILE_MAX_AGE;
        let kept = std::fs::File::options().write(true).open(&copy).unwrap();
        kept.set_modified(long_ago).unwrap();
        let mut reader = Reader::default();
        let mut read = |path| {
            reader
                .take(9, Ok(String::new()), vec![steam_log(path, "a")])
                .0
        };
        assert_eq!(read(&live).len(), 1);
        assert_eq!(read(&copy).len(), 0);
        assert_eq!(read(&live).len(), 0);
    }

    #[test]
    fn a_later_read_that_comes_full_leaves_more_to_read() {
        let record = |n: u32| {
            format!(r#"{{"__CURSOR":"{n}","MESSAGE":"x","_SYSTEMD_UNIT":"falcond.service"}}"#)
        };
        let mut reader = Reader::default();
        // The first read takes the end of the journal, not its beginning.
        for (records, behind) in [(2, false), (2, true), (1, false), (0, false)] {
            let output: String = (0..records).map(|n| record(n) + "\n").collect();
            let _ = reader.take(2, Ok(output), Vec::new());
            assert_eq!(reader.behind(), behind, "{records}");
        }
        // Nothing in it says where the next one starts.
        let _ = reader.take(2, Ok("?\n?\n".into()), Vec::new());
        assert!(!reader.behind());
    }

    #[test]
    fn a_long_message_is_cut_between_letters() {
        let message = "é".repeat(MESSAGE_MAX);
        assert_eq!(cut(&message).len(), MESSAGE_MAX);
        assert_eq!(cut(&message[..2]), "é");
        assert_eq!(cut(&format!("a{message}")).len(), MESSAGE_MAX - 1);
    }

    #[test]
    fn a_line_whose_time_is_no_time_is_dropped() {
        for line in [
            "[10:00:00.\u{e9}\u{e9}\u{e9}\u{e9}] [I] x",
            "[4000000000:00:00.0] [I] x",
            "[10:4000000000:00.0] [I] x",
            "[24:00:00.0] [I] x",
        ] {
            assert_eq!(optiscaler_line(line), None, "{line}");
            assert!(parse_optiscaler(line, "g", 1_790_000_000).is_empty());
        }
        for stamp in ["-2147483648-01-01 00:00:00", "2147483647-01-01 00:00:00"] {
            let line = format!("[{stamp}] Game process added : AppID 1");
            assert!(parse_steam_console(&line).is_empty(), "{line}");
        }
    }

    #[test]
    fn a_large_file_is_read_from_its_end_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        let line = "x".repeat(99) + "\n";
        let lines = usize::try_from(FILE_TAIL).unwrap() / line.len() * 3;
        std::fs::write(&path, line.repeat(lines)).unwrap();
        let (text, place) = read_new(&path, None).unwrap();
        assert!(text.len() as u64 <= FILE_TAIL);
        assert!(text.lines().all(|l| l.len() == 99), "whole lines only");
        assert_eq!(place.offset, std::fs::metadata(&path).unwrap().len());
    }

    #[test]
    fn native_records_frame_multi_line_values() {
        assert_eq!(
            native_record(&[("MESSAGE", "hi"), ("PRIORITY", "6")]),
            b"MESSAGE=hi\nPRIORITY=6\n"
        );
        let mut want = b"MESSAGE\n".to_vec();
        want.extend_from_slice(&3u64.to_le_bytes());
        want.extend_from_slice(b"a\nb\n");
        assert_eq!(native_record(&[("MESSAGE", "a\nb")]), want);
    }

    #[test]
    fn a_schedulers_start_up_dump_is_debug_and_its_events_are_not() {
        for chatter in [
            "Opts {",
            "    verbose: 0,",
            "}",
            "  primary CPUs:  [0]",
            "2026-10-06T12:26:21Z  INFO ThreadId(01) scx_lavd: main.rs:618: capacity bound:  1024 (6.7%)",
            "libbpf: struct_ops lavd_ops: member init_cids not found in kernel, skipping it as it's set to zero",
        ] {
            assert!(scheduler_chatter(Source::Scheduler, chatter), "{chatter}");
        }
        assert!(scheduler_chatter(
            Source::Kernel,
            "sched_ext: Writing directly to p->scx.slice/dsq_vtime is deprecated, use scx_bpf_task_set_slice/dsq_vtime()"
        ));
        for event in [
            "[INFO]: switching Lavd with mode Gaming..",
            "scx_lavd scheduler starts running.",
            "EXIT: unregistered from user space",
        ] {
            assert!(!scheduler_chatter(Source::Scheduler, event), "{event}");
        }
        assert!(!scheduler_chatter(
            Source::Kernel,
            "sched_ext: BPF scheduler \"lavd_1.1.3\" enabled"
        ));
        // Another source's indented line is not a scheduler's.
        assert!(!scheduler_chatter(Source::Falcond, "    verbose: 0,"));
    }

    #[test]
    fn a_problem_a_scheduler_reports_is_never_start_up_chatter() {
        let level = |priority: u8, message: &str| {
            let record = serde_json::json!({
                "_SYSTEMD_UNIT": "scx_loader.service",
                "PRIORITY": priority.to_string(),
                "MESSAGE": message,
            });
            parse_journal(&record.to_string()).0[0].level
        };
        assert_eq!(level(3, "  cannot attach"), Level::Error);
        assert_eq!(level(6, "  ERROR scx_lavd: cannot attach"), Level::Error);
        assert_eq!(level(6, "  WARN scx_lavd: slow"), Level::Warning);
        assert_eq!(
            level(6, "libbpf: struct_ops lavd_ops: failed to load"),
            Level::Error
        );
        assert_eq!(level(6, "    verbose: 0,"), Level::Debug);
    }

    #[test]
    fn a_word_inside_another_or_denied_is_not_that_word() {
        for (message, level) in [
            ("scheduler verified", Level::Success),
            ("scheduler not verified", Level::Info),
            ("the change could not be verified", Level::Info),
            ("loaded unverified profile", Level::Info),
            ("unsuccessful login", Level::Info),
            ("0 errors, 0 failed", Level::Info),
            ("10 errors, 0 failed", Level::Error),
            ("no warnings", Level::Info),
            ("done (0 errors, 0 warnings)", Level::Info),
            ("5 passed; 0 failed; 1 ignored", Level::Info),
            ("no error was found", Level::Info),
            ("[0 errors]", Level::Info),
            ("status: \"no error\"", Level::Info),
            ("result:0 errors\n0 warnings", Level::Info),
            ("found 0 error(s)", Level::Info),
            ("found 2 error(s)", Level::Error),
            // A device and a version, not a count.
            ("GPU 0 error: hang", Level::Error),
            ("GPU 0 failed", Level::Error),
            ("vkBasalt 0.3.2.0 failed", Level::Error),
            ("layer 1.1.0 failed to attach", Level::Error),
            ("0 failed to attach", Level::Error),
            ("2 warnings", Level::Warning),
        ] {
            assert_eq!(classify(Some(6), message), level, "{message}");
        }
    }

    #[test]
    fn only_valid_journal_field_names_are_sent() {
        for ok in ["BIGAME_GAME", "BIGAME_PID", "X1"] {
            assert!(journal_field_name(ok), "{ok}");
        }
        for bad in [
            "",
            "_PID",
            "1X",
            "bigame_game",
            "BIGAME-GAME",
            &"A".repeat(65),
        ] {
            assert!(!journal_field_name(bad), "{bad}");
        }
        assert!(STRUCTURED_FIELDS.iter().all(|(_, j)| journal_field_name(j)));
    }

    #[test]
    fn exports_mask_personal_data() {
        let text = "saved /home/ruscher/.local/state/x by ruscher on ruscher-big";
        let out = redact(text, "/home/ruscher", "ruscher", "ruscher-big");
        assert_eq!(out, "saved ~/.local/state/x by <user> on <host>");
        // A two-letter user name would mask every word containing it.
        assert_eq!(redact("go to bo", "", "bo", ""), "go to bo");
        // It is specific as a folder of its own.
        assert_eq!(
            redact("/var/home/jo/x, /home/john", "/home/jo", "jo", ""),
            "/var~/x, /home/john"
        );
        assert_eq!(
            redact("/mnt/jo/x /jo", "/home/jo", "jo", ""),
            "/mnt/<user>/x /<user>"
        );
        // A copy of the home folder beside it.
        assert_eq!(
            redact("/home/jo-old /home/jo_bak/x", "/home/jo", "", ""),
            "~-old ~_bak/x"
        );
        // The folder's name is the person's when USER is unset or another.
        assert_eq!(
            redact("/srv/maria.souza2/x", "/home/maria.souza", "maria", ""),
            "/srv/<user>2/x"
        );
        // As Wine writes it.
        assert_eq!(
            redact(r"Z:\\home\\jo\\x Z:\home\jo\x", "/home/jo", "jo", ""),
            r"Z:\\home\\<user>\\x Z:\home\<user>\x"
        );
        // A home that is the root folder is in every path.
        assert_eq!(redact("/usr/bin", "/", "", ""), "/usr/bin");
        // The host's name inside the user's.
        assert_eq!(
            redact("stefan on stef", "", "stefan", "stef"),
            "<user> on <host>"
        );
    }
}
