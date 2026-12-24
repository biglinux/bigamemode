//! falcond's configuration (`/etc/falcond/config.conf`): reading it, and
//! changing single settings of it through the privileged helper, authorized
//! by Polkit.
//!
//! The file is the administrator's too. The helper is sent only the settings
//! to change and sets them in the file as it is at that moment
//! ([`rewritten`]), so everything else in it stays.

use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result};

/// falcond's configuration file.
///
/// This is `config.conf`, **not** `falcond.conf`: falcond never opens the
/// latter, so a setting written there silently does nothing. falcond 2.0.2's
/// binary contains `/etc/falcond/config.conf` and no other configuration path,
/// and a stock `/etc/falcond/` holds exactly that one file.
pub const CONFIG_PATH: &str = "/etc/falcond/config.conf";

/// The keys of the settings Big Game Mode shows and changes, one for each
/// field of [`FalcondConfig`].
pub const KEYS: [&str; 6] = [
    "enable_performance_mode",
    "scx_sched",
    "scx_sched_props",
    "vcache_mode",
    "profile_mode",
    "poll_interval_ms",
];

/// The settings of falcond's configuration that Big Game Mode shows and
/// changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FalcondConfig {
    /// Enable performance mode switching for matched games.
    pub enable_performance_mode: bool,
    /// Global sched-ext scheduler (none, bpfland, lavd, rusty, flash).
    pub scx_sched: String,
    /// Scheduler mode (default, gaming, power, latency, server).
    pub scx_sched_props: String,
    /// `VCache` mode (none, cache, freq).
    pub vcache_mode: String,
    /// Profile mode (none, handheld, htpc).
    pub profile_mode: String,
    /// /proc scan interval in milliseconds.
    pub poll_interval_ms: u32,
}

impl Default for FalcondConfig {
    fn default() -> Self {
        Self {
            enable_performance_mode: true,
            scx_sched: "none".into(),
            scx_sched_props: "default".into(),
            vcache_mode: "none".into(),
            profile_mode: "none".into(),
            poll_interval_ms: 9000,
        }
    }
}

impl FalcondConfig {
    /// Every setting, by its key in the file, written as falcond reads it.
    fn settings(&self) -> [(&'static str, String); 6] {
        let values = [
            self.enable_performance_mode.to_string(),
            self.scx_sched.clone(),
            self.scx_sched_props.clone(),
            self.vcache_mode.clone(),
            self.profile_mode.clone(),
            self.poll_interval_ms.to_string(),
        ];
        let mut values = values.into_iter();
        KEYS.map(|key| (key, values.next().unwrap_or_default()))
    }
}

/// Read falcond config from disk.
///
/// # Errors
/// Returns an error if the file cannot be read, a missing one included.
pub fn read() -> Result<FalcondConfig> {
    read_from(Path::new(CONFIG_PATH))
}

/// [`read`], with falcond's own defaults for a file that does not exist.
///
/// # Errors
/// Returns an error if the file exists and cannot be read.
pub fn read_or_defaults() -> Result<FalcondConfig> {
    Ok(text_of(Path::new(CONFIG_PATH))?
        .as_deref()
        .map_or_else(FalcondConfig::default, parse))
}

/// Read falcond config from a specific path. A setting the file does not
/// give has falcond's default.
///
/// # Errors
/// Returns an error if the file cannot be read.
pub fn read_from(path: &Path) -> Result<FalcondConfig> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("read falcond config: {}", path.display()))?;
    Ok(parse(&content))
}

/// The file's text; `None` when there is no file.
fn text_of(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read falcond config: {}", path.display())),
    }
}

/// One `key = value` of the file: its value as written, and where it is.
struct Assignment<'a> {
    key: &'a str,
    value: &'a str,
    span: Range<usize>,
}

/// Every assignment of `text`, in order. falcond needs no line break between
/// two, and reads a list spread over lines.
fn assignments(text: &str) -> Vec<Assignment<'_>> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        if first == '#' {
            rest = &rest[line_length(rest)..];
            continue;
        }
        let key = &rest[..word_length(rest)];
        if key.is_empty() {
            rest = &rest[first.len_utf8()..];
            continue;
        }
        let start = text.len() - rest.len();
        rest = &rest[key.len()..];
        let Some(value) = rest.trim_start_matches(BLANK).strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start_matches(BLANK);
        let (value, after) = value.split_at(value_length(value));
        rest = after;
        found.push(Assignment {
            key,
            value,
            span: start..text.len() - rest.len(),
        });
    }
    found
}

const BLANK: [char; 2] = [' ', '\t'];

fn line_length(text: &str) -> usize {
    text.find('\n').unwrap_or(text.len())
}

fn word_length(text: &str) -> usize {
    text.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(text.len())
}

/// How much of `text` is the value it starts with: a quoted string, a list, or
/// a bare word. One that is not closed ends with its line.
fn value_length(text: &str) -> usize {
    let line = line_length(text);
    if let Some(inner) = text[..line].strip_prefix('"') {
        return inner.find('"').map_or(line, |end| end + 2);
    }
    if !text.starts_with('[') {
        return text
            .find(|c: char| c.is_whitespace() || c == '#')
            .unwrap_or(text.len());
    }
    let mut at = 1;
    while let Some(next) = text[at..].chars().next() {
        at += match next {
            ']' => return at + 1,
            '#' => line_length(&text[at..]),
            '"' => value_length(&text[at..]),
            other => other.len_utf8(),
        };
    }
    line
}

/// Whether falcond takes `value`, as written, for `key`. It stops at a quoted
/// name or number. A name Big Game Mode does not know may be a newer
/// falcond's.
fn falcond_reads(key: &str, value: &str) -> bool {
    match key {
        "enable_performance_mode" => matches!(value, "true" | "false"),
        "poll_interval_ms" => {
            value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u32>().is_ok()
        }
        _ => !value.is_empty() && word_length(value) == value.len(),
    }
}

/// The configuration `content` gives. A value falcond stops at counts without
/// its quotes, or as falcond's default.
#[must_use]
pub fn parse(content: &str) -> FalcondConfig {
    let defaults = FalcondConfig::default();
    let mut cfg = defaults.clone();
    for Assignment { key, value, .. } in assignments(content) {
        let value = Some(value.trim_matches('"')).filter(|value| falcond_reads(key, value));
        let name = |default: &str| value.unwrap_or(default).to_owned();
        match key {
            "enable_performance_mode" => {
                cfg.enable_performance_mode =
                    value.map_or(defaults.enable_performance_mode, |value| value == "true");
            }
            "scx_sched" => cfg.scx_sched = name(&defaults.scx_sched),
            "scx_sched_props" => cfg.scx_sched_props = name(&defaults.scx_sched_props),
            "vcache_mode" => cfg.vcache_mode = name(&defaults.vcache_mode),
            "profile_mode" => cfg.profile_mode = name(&defaults.profile_mode),
            "poll_interval_ms" => {
                cfg.poll_interval_ms = value
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(defaults.poll_interval_ms);
            }
            _ => {}
        }
    }
    cfg
}

/// `content` with each setting of `asked` set, and what falcond would stop at
/// or ignore in the other [`KEYS`] put right: a value it cannot read is
/// written as [`parse`] reads it, and of a key given twice the last stays,
/// which is the one falcond uses. Everything else stays as written.
#[must_use]
pub fn rewritten(content: &str, asked: &[(&str, &str)]) -> String {
    let found = assignments(content);
    let read = parse(content).settings();
    let mut out = String::with_capacity(content.len());
    let mut copied = 0;
    for (i, item) in found.iter().enumerate() {
        let Some((key, was)) = read.iter().find(|(key, _)| *key == item.key) else {
            continue;
        };
        // What follows the value on its line and is neither a comment nor
        // another setting belongs to a value written wrong.
        let next = found.get(i + 1).map_or(content.len(), |n| n.span.start);
        let tail = &content[item.span.end..next];
        let tail = &tail[..tail.find(['#', '\n']).unwrap_or(tail.len())];
        let is_last = !found[i + 1..].iter().any(|later| later.key == *key);
        let wanted = asked
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| *value);
        if is_last {
            if wanted.is_none_or(|value| value == item.value)
                && falcond_reads(key, item.value)
                && tail.trim().is_empty()
            {
                continue;
            }
            out.push_str(&content[copied..item.span.start]);
            let _ = write!(out, "{key} = {}", wanted.unwrap_or(was));
            copied = item.span.end + tail.trim_end().len();
            continue;
        }
        out.push_str(&content[copied..item.span.start]);
        copied = item.span.end + tail.len();
        let line = out.rfind('\n').map_or(0, |end| end + 1);
        if out[line..].trim().is_empty() && content[copied..].starts_with('\n') {
            out.truncate(line);
            copied += 1;
        }
    }
    out.push_str(&content[copied..]);
    for (key, value) in asked {
        if !found.iter().any(|item| item.key == *key) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            let _ = writeln!(out, "{key} = {value}");
        }
    }
    out
}

/// Change falcond's configuration from `was` to `now`: only the settings
/// that differ are set, in the file as it is at this moment; all of them
/// where there is no file.
///
/// The privileged helper writes it as root and reloads falcond with `SIGHUP`,
/// or restarts it when a setting falcond reads only at start-up changed.
///
/// Blocks, so never on the GTK main loop.
///
/// # Errors
/// Returns an error if the file exists and cannot be read, or the helper
/// refuses a value or cannot be reached.
pub fn change_blocking(was: &FalcondConfig, now: &FalcondConfig) -> Result<()> {
    if was == now {
        return Ok(());
    }
    let is_new = text_of(Path::new(CONFIG_PATH))?.is_none();
    let asked: Vec<(&str, String)> = now
        .settings()
        .into_iter()
        .zip(was.settings())
        .filter(|(now, was)| is_new || now != was)
        .map(|(now, _)| now)
        .collect();
    send(&asked)
}

/// Set every setting to falcond's default, whatever the file gives for it.
/// `before` runs first when that changes the file; its failure stops it.
///
/// Blocks, so never on the GTK main loop.
///
/// # Errors
/// As [`change_blocking`], and what `before` returns.
pub fn restore_blocking(before: impl FnOnce() -> Result<()>) -> Result<()> {
    let Some(content) = text_of(Path::new(CONFIG_PATH))? else {
        return Ok(());
    };
    let defaults = FalcondConfig::default().settings();
    if with_settings(&content, &defaults) == content {
        return Ok(());
    }
    before()?;
    send(&defaults)
}

fn with_settings(content: &str, settings: &[(&str, String)]) -> String {
    let settings: Vec<_> = settings.iter().map(|(k, v)| (*k, v.as_str())).collect();
    rewritten(content, &settings)
}

/// Have the helper set `settings`.
fn send(settings: &[(&str, String)]) -> Result<()> {
    let payload = with_settings("", settings);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let proxy = crate::dbus_client::daemon_proxy().await?;
            proxy.apply_falcond_config(&payload).await?;
            Ok(())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_a_setting_has_its_default() {
        assert_eq!(parse(""), FalcondConfig::default());
        // Reads as TOML too, which has no value for the names it lacks.
        let numbers = parse("poll_interval_ms = 3000\nenable_performance_mode = false\n");
        assert_eq!(numbers.scx_sched, "none");
        assert_eq!(numbers.vcache_mode, "none");
        assert_eq!(numbers.profile_mode, "none");
        assert_eq!(numbers.poll_interval_ms, 3000);
        assert!(!numbers.enable_performance_mode);
    }

    #[test]
    fn quoted_and_bare_values_read_alike() {
        let quoted = "scx_sched = \"lavd\"\nscx_sched_props = \"latency\"\nvcache_mode = \"freq\"\nprofile_mode = \"htpc\"\n";
        let read = parse(quoted);
        assert_eq!(read, parse(&quoted.replace('"', "")));
        assert_eq!(
            (read.scx_sched.as_str(), read.profile_mode.as_str()),
            ("lavd", "htpc")
        );
    }

    #[test]
    fn a_change_keeps_everything_else() {
        let file = "# set by the administrator\nenable_performance_mode = true # on\n\n\
                    system_processes = [\n  \"a]launcher.exe\",\n  # the store ]\n  \"store.exe\" , ] # mine\n\
                    scx_sched = lavd\nadmin_note = keep scx_sched_props=gaming\npoll_interval_ms = 5000";
        let asked = [
            ("enable_performance_mode", "false"),
            ("scx_sched_props", "latency"),
            ("vcache_mode", "cache"),
        ];
        assert_eq!(
            rewritten(file, &asked),
            file.replace("mode = true", "mode = false")
                .replace("scx_sched_props=gaming", "scx_sched_props = latency")
                + "\nvcache_mode = cache\n"
        );
        assert_eq!(rewritten(file, &[]), file);
    }

    /// falcond 2.0.14 stops at each of these files but the last two, whose
    /// second value it takes.
    #[test]
    fn what_falcond_stops_at_is_put_right() {
        for (written, right) in [
            ("scx_sched = \"lavd\"\n", "scx_sched = lavd\n"),
            ("vcache_mode = \"freq\" # x\n", "vcache_mode = freq # x\n"),
            (
                "enable_performance_mode = \"false\"",
                "enable_performance_mode = false",
            ),
            (
                "enable_performance_mode = yes\n",
                "enable_performance_mode = true\n",
            ),
            ("poll_interval_ms = fast\n", "poll_interval_ms = 9000\n"),
            ("poll_interval_ms = 5 000\n", "poll_interval_ms = 5\n"),
            (
                "profile_mode =\nadmin = 1\n",
                "profile_mode = none\nadmin = 1\n",
            ),
            (
                "scx_sched = \"lavd\nadmin = 1\n",
                "scx_sched = lavd\nadmin = 1\n",
            ),
            (
                "scx_sched = lavd\nscx_sched = rusty\n",
                "scx_sched = rusty\n",
            ),
            (
                "admin = 1 scx_sched = lavd\nscx_sched = rusty\n",
                "admin = 1 \nscx_sched = rusty\n",
            ),
        ] {
            assert_eq!(rewritten(written, &[]), right, "{written}");
            assert_eq!(parse(written), parse(right), "{written}");
        }
    }

    #[test]
    fn defaults_replace_every_known_value() {
        let defaults = FalcondConfig::default();
        let broken =
            "scx_sched = \"none\"\nadmin = [\"x\"]\nprofile_mode = tv\npoll_interval_ms = fast\n";
        let text = with_settings(broken, &defaults.settings());
        assert!(text.starts_with(
            "scx_sched = none\nadmin = [\"x\"]\nprofile_mode = none\npoll_interval_ms = 9000\n"
        ));
        assert_eq!(parse(&text), defaults);
        assert_eq!(with_settings(&text, &defaults.settings()), text);
    }

    #[test]
    fn a_new_file_holds_every_setting() {
        let asked = FalcondConfig {
            poll_interval_ms: 5000,
            ..FalcondConfig::default()
        };
        let text = with_settings("", &asked.settings());
        assert_eq!(text.lines().count(), KEYS.len());
        assert_eq!(parse(&text), asked);
    }

    #[test]
    fn an_unreadable_file_is_not_a_missing_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.conf");
        assert!(text_of(&path).unwrap().is_none());
        std::fs::write(&path, b"scx_sched = \xff\n").unwrap();
        assert!(text_of(&path).is_err());
    }
}
