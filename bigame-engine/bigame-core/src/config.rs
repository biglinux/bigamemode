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

use crate::error::UserError;
use crate::text::{N_, Text};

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

/// One of [`KEYS`] in the file, with its value.
struct Setting<'a> {
    key: &'static str,
    /// The value, without quotes falcond stops at; `None` when nothing falcond
    /// can take is written.
    value: Option<&'a str>,
    /// Whether falcond takes the value as written.
    is_sound: bool,
    /// Where the value is, with what else was written for it.
    span: Range<usize>,
}

/// What falcond finds in a file, read by its rules: words, blanks, line breaks
/// and comments go anywhere between a key, its `=` and its value; a key it does
/// not know takes the rest of the line its value starts on; anything else
/// stops it.
struct Scan<'a> {
    settings: Vec<Setting<'a>>,
    /// Where falcond stops at something that is none of [`KEYS`]'s values.
    stops_at: Option<usize>,
    /// The file ends inside a value, so a setting written after it is lost.
    is_open: bool,
}

fn scan(text: &str) -> Scan<'_> {
    let mut found = Scan {
        settings: Vec::new(),
        stops_at: None,
        is_open: false,
    };
    let mut reader = Reader { text, at: 0 };
    loop {
        reader.skip_gaps();
        let start = reader.at;
        let Some(first) = reader.rest().chars().next() else {
            return found;
        };
        let key = reader.word();
        if key.is_empty() {
            reader.at += first.len_utf8();
            found.stops_at.get_or_insert(start);
            continue;
        }
        let after_key = reader.at;
        reader.skip_gaps();
        if !reader.rest().starts_with('=') {
            reader.at = after_key;
            found.stops_at.get_or_insert(start);
            continue;
        }
        reader.at += 1;
        if let Some(key) = KEYS.into_iter().find(|known| *known == key) {
            found.settings.push(reader.setting(key));
            continue;
        }
        reader.skip_gaps();
        found.is_open = reader.rest().is_empty();
        if key == "system_processes" {
            let list = reader.at;
            if !reader.skip_names() {
                found.stops_at.get_or_insert(start);
                reader.at = list + line_length(&text[list..]);
            }
        } else {
            reader.at += line_length(reader.rest());
        }
    }
}

#[derive(Clone, Copy)]
struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    /// Skip blanks, line breaks and comments.
    fn skip_gaps(&mut self) {
        loop {
            let rest = self.rest();
            self.at += rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
            if !self.rest().starts_with('#') {
                return;
            }
            self.at += line_length(self.rest());
        }
    }

    fn word(&mut self) -> &'a str {
        let word = &self.rest()[..word_length(self.rest())];
        self.at += word.len();
        word
    }

    /// Whether a `=` comes next: the word just read is a key.
    fn is_after_key(mut self) -> bool {
        self.skip_gaps();
        self.rest().starts_with('=')
    }

    /// The value of `key`, whose `=` was just read.
    fn setting(&mut self, key: &'static str) -> Setting<'a> {
        let after_equals = self.at;
        self.skip_gaps();
        let start = self.at;
        let rest = self.rest();
        let line = line_length(rest);
        let is_quoted = rest.starts_with('"');
        let written = if is_quoted {
            let inner = &rest[1..line];
            let inner = &inner[..inner.find('"').unwrap_or(inner.len())];
            self.at += (inner.len() + 2).min(line);
            inner.trim_end()
        } else if key == "poll_interval_ms" {
            let digits = rest.find(|c: char| !c.is_ascii_digit());
            self.at += digits.unwrap_or(rest.len());
            &rest[..digits.unwrap_or(rest.len())]
        } else {
            self.word()
        };
        // The word there is the next setting's key: this one has no value.
        let has_none = rest.is_empty() || !is_quoted && !written.is_empty() && self.is_after_key();
        if has_none {
            self.at = after_equals;
            return Setting {
                key,
                value: None,
                is_sound: false,
                span: after_equals..after_equals,
            };
        }
        let after_value = self.at;
        self.skip_leftover();
        let is_whole = self.at == after_value;
        let value = Some(written)
            .filter(|value| falcond_reads(key, value))
            // Half a number is another number.
            .filter(|_| is_whole || key != "poll_interval_ms");
        Setting {
            key,
            value,
            is_sound: value.is_some() && is_whole && !is_quoted,
            span: start..self.at,
        }
    }

    /// Skip what is left on the line up to a comment or the next setting.
    fn skip_leftover(&mut self) {
        let mut ahead = *self;
        loop {
            let rest = ahead.rest();
            ahead.at += rest.len() - rest.trim_start_matches([' ', '\t', '\r']).len();
            let Some(first) = ahead.rest().chars().next() else {
                return;
            };
            if matches!(first, '#' | '\n') {
                return;
            }
            if ahead.word().is_empty() {
                ahead.at += first.len_utf8();
            } else if ahead.is_after_key() {
                return;
            }
            self.at = ahead.at;
        }
    }

    /// The value of a profile's `key`, whose `=` was just read, as written.
    fn profile_value(&mut self, key: &str) -> &'a str {
        use crate::migration::{FALCOND_FIELDS, SCRIPT_FIELDS};
        let after_equals = self.at;
        self.skip_gaps();
        let start = self.at;
        if !self.word().is_empty() && self.is_after_key() {
            self.at = after_equals;
            return "";
        }
        self.at = start;
        let is_falconds = FALCOND_FIELDS.contains(&key) || SCRIPT_FIELDS.contains(&key);
        if self.rest().starts_with('"') && !self.skip_string() {
            self.at += line_length(self.rest());
        } else if is_falconds {
            self.word();
            self.skip_leftover();
        } else {
            // falcond skips the whole line of a key it does not know.
            self.at += line_length(without_comment(self.rest()));
        }
        self.text[start..self.at].trim_end()
    }

    /// Skip one setting of a profile; `false` when falcond stops at it.
    fn skip_profile_setting(&mut self, schedulers: &[String]) -> bool {
        use crate::optimization::{SCHEDULER_MODES, VCACHE_MODES, find};
        let key = self.word();
        self.skip_gaps();
        if key.is_empty() || !self.rest().starts_with('=') {
            return false;
        }
        self.at += 1;
        self.skip_gaps();
        match key {
            "name" | "start_script" | "stop_script" => self.skip_string(),
            "performance_mode" | "idle_inhibit" | "dmem_protect" | "disable_split_lock" => {
                matches!(self.word(), "true" | "false")
            }
            "scx_sched" => {
                let name = self.word();
                name == "none" || schedulers.iter().any(|known| known == name)
            }
            "scx_sched_props" => find(SCHEDULER_MODES, self.word()).is_some(),
            "vcache_mode" => find(VCACHE_MODES, self.word()).is_some(),
            _ => {
                self.at += line_length(self.rest());
                true
            }
        }
    }

    /// Skip a quoted text, over line breaks and escaped quotes too; `false`
    /// when it is not one.
    fn skip_string(&mut self) -> bool {
        let Some(inner) = self.rest().strip_prefix('"') else {
            return false;
        };
        let mut is_escaped = false;
        let end = inner.find(|c| {
            let ends = c == '"' && !is_escaped;
            is_escaped = c == '\\' && !is_escaped;
            ends
        });
        self.at += end.map_or(0, |end| end + 2);
        end.is_some()
    }

    /// Skip a list of quoted names; `false` when it is not one.
    fn skip_names(&mut self) -> bool {
        if !self.rest().starts_with('[') {
            return false;
        }
        self.at += 1;
        loop {
            self.skip_gaps();
            if let Some(name) = self.rest().strip_prefix('"') {
                let Some(end) = name.find('"') else {
                    return false;
                };
                self.at += end + 2;
                self.skip_gaps();
                if self.rest().starts_with(',') {
                    self.at += 1;
                    continue;
                }
            }
            let is_closed = self.rest().starts_with(']');
            self.at += usize::from(is_closed);
            return is_closed;
        }
    }
}

/// The first line of `text`, up to its comment.
fn without_comment(text: &str) -> &str {
    let mut is_quoted = false;
    let end = text.find(|c| {
        is_quoted ^= c == '"';
        c == '\n' || c == '#' && !is_quoted
    });
    &text[..end.unwrap_or(text.len())]
}

fn line_length(text: &str) -> usize {
    text.find('\n').unwrap_or(text.len())
}

fn word_length(text: &str) -> usize {
    text.find(|c: char| !is_word(c)).unwrap_or(text.len())
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// Whether falcond takes `value` for `key`. A name Big Game Mode does not know
/// may be a newer falcond's.
fn falcond_reads(key: &str, value: &str) -> bool {
    match key {
        "enable_performance_mode" => matches!(value, "true" | "false"),
        "poll_interval_ms" => {
            value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u32>().is_ok()
        }
        _ => !value.is_empty() && value.chars().all(is_word),
    }
}

/// The configuration `content` gives. A value falcond stops at counts without
/// its quotes, or as falcond's default.
#[must_use]
pub fn parse(content: &str) -> FalcondConfig {
    let defaults = FalcondConfig::default();
    let mut cfg = defaults.clone();
    for Setting { key, value, .. } in scan(content).settings {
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

/// Why falcond does not start with its file as it is, when a line of it is
/// one no setting of Big Game Mode's puts right.
#[must_use]
pub fn cannot_start() -> Option<Text> {
    let content = text_of(Path::new(CONFIG_PATH)).ok()??;
    let (number, line) = unreadable_line(&content)?;
    Some(Text::with(
        N_(
            "falcond cannot read line %s of %s, “%s”, and does not start until it is corrected or deleted as administrator",
        ),
        [
            number.to_string(),
            CONFIG_PATH.to_owned(),
            line.escape_debug().to_string(),
        ],
    ))
}

/// The number and text of the line falcond stops at and [`rewritten`] does not
/// put right: something that is neither a comment nor a setting, or a list of
/// `system_processes` it cannot read.
fn unreadable_line(content: &str) -> Option<(usize, &str)> {
    Some(line_at(content, scan(content).stops_at?))
}

/// The number and text of the line of `content` that `at` is in.
fn line_at(content: &str, at: usize) -> (usize, &str) {
    let (before, from) = content.split_at(at);
    let line = before.rfind('\n').map_or(0, |end| end + 1);
    let end = before.len() + line_length(from);
    (before.matches('\n').count() + 1, content[line..end].trim())
}

/// The settings of the profile `content`, each its key and its value as
/// written, found where falcond finds them: another may follow on the same
/// line, and a value may be on the next. A key given twice comes twice:
/// falcond uses the last. What falcond would stop at is passed over, and a
/// key with no value has an empty one.
pub(crate) fn profile_settings(content: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut reader = Reader {
        text: content,
        at: 0,
    };
    std::iter::from_fn(move || {
        loop {
            reader.skip_gaps();
            let first = reader.rest().chars().next()?;
            let key = reader.word();
            if key.is_empty() {
                reader.at += first.len_utf8();
                continue;
            }
            if reader.is_after_key() {
                reader.skip_gaps();
                reader.at += 1;
                return Some((key, reader.profile_value(key)));
            }
        }
    })
}

/// The number and text of the line falcond stops at in `profile`, the text of
/// a user's profile, where it takes `schedulers`.
pub(crate) fn unreadable_profile_line<'a>(
    profile: &'a str,
    schedulers: &[String],
) -> Option<(usize, &'a str)> {
    let mut reader = Reader {
        text: profile,
        at: 0,
    };
    loop {
        reader.skip_gaps();
        let start = reader.at;
        if reader.rest().is_empty() {
            return None;
        }
        if !reader.skip_profile_setting(schedulers) {
            return Some(line_at(profile, start));
        }
    }
}

/// `content` with each setting of `asked` set and every value of [`KEYS`]
/// that stops falcond written as [`parse`] reads it. A key given twice is set
/// both times: falcond uses the last, and stops at either. Everything else
/// stays as written.
#[must_use]
pub fn rewritten(content: &str, asked: &[(&str, &str)]) -> String {
    let found = scan(content);
    let defaults = FalcondConfig::default().settings();
    let mut out = String::with_capacity(content.len());
    let mut copied = 0;
    for item in &found.settings {
        let value = asked
            .iter()
            .find(|(key, _)| *key == item.key)
            .map(|(_, value)| *value)
            .or(item.value)
            .or_else(|| {
                let default = defaults.iter().find(|(key, _)| *key == item.key);
                default.map(|(_, value)| value.as_str())
            });
        if item.is_sound && value == item.value {
            continue;
        }
        out.push_str(&content[copied..item.span.start]);
        if item.span.is_empty() {
            out.push(' ');
        }
        out.push_str(value.unwrap_or_default());
        copied = item.span.end;
        if content[copied..].starts_with(is_word) {
            out.push(' ');
        }
    }
    out.push_str(&content[copied..]);
    let mut added = String::new();
    for (key, value) in asked {
        if !found.settings.iter().any(|item| item.key == *key) {
            let _ = writeln!(added, "{key} = {value}");
        }
    }
    if found.is_open {
        return added + &out;
    }
    if !added.is_empty() && !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out + &added
}

/// Change falcond's configuration from `was` to `now`: only the settings
/// that differ are set, in the file as it is at this moment; all of them
/// where there is no file.
///
/// The privileged helper writes it as root and reloads falcond with `SIGHUP`,
/// or restarts it when a setting falcond reads only at start-up changed.
///
/// `Ok(Some(_))`: written, but falcond does not run with it, and why.
///
/// Blocks, so never on the GTK main loop.
///
/// # Errors
/// Returns an error if the file exists and cannot be read, or the helper
/// refuses a value or cannot be reached.
pub fn change_blocking(was: &FalcondConfig, now: &FalcondConfig) -> Result<Option<anyhow::Error>> {
    if was == now {
        return Ok(None);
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
/// `Ok(Some(_))` as in [`change_blocking`].
///
/// Blocks, so never on the GTK main loop.
///
/// # Errors
/// As [`change_blocking`], and what `before` returns.
pub fn restore_blocking(before: impl FnOnce() -> Result<()>) -> Result<Option<anyhow::Error>> {
    let Some(content) = text_of(Path::new(CONFIG_PATH))? else {
        return Ok(None);
    };
    let defaults = FalcondConfig::default().settings();
    if with_settings(&content, &defaults) == content {
        return Ok(cannot_start().map(|why| UserError::from(why).into()));
    }
    before()?;
    send(&defaults)
}

fn with_settings(content: &str, settings: &[(&str, String)]) -> String {
    let settings: Vec<_> = settings.iter().map(|(k, v)| (*k, v.as_str())).collect();
    rewritten(content, &settings)
}

/// Have the helper set `settings`, and see whether falcond, when it was
/// running, still is: the helper has restarted it where they need that.
fn send(settings: &[(&str, String)]) -> Result<Option<anyhow::Error>> {
    let is_running = || crate::turbo::read_backend().map(|unit| (unit.is_active(), unit.failure()));
    let ran = is_running().is_some_and(|(active, _)| active);
    write(settings)?;
    if let Some(why) = cannot_start() {
        return Ok(Some(UserError::from(why).into()));
    }
    let Some((false, failure)) = is_running().filter(|_| ran) else {
        return Ok(None);
    };
    let stopped = UserError::plain(N_("falcond stopped, and Turbo with it"));
    Ok(Some(match failure {
        Some(failure) => {
            let why =
                crate::turbo::explain_backend_failure(&failure, &crate::isa::CpuIsa::detect());
            stopped.caused_by(UserError::from(why.summary)).into()
        }
        None => stopped.into(),
    }))
}

fn write(settings: &[(&str, String)]) -> Result<()> {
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
    fn a_profiles_settings_are_found_where_falcond_finds_them() {
        for (text, settings) in [
            (
                "# name = \"no\"\nname = \"C# Game\" # note\nperformance_mode = true # on\n\nword\n",
                &[("name", "\"C# Game\""), ("performance_mode", "true")][..],
            ),
            (
                "name = \"a\" scx_sched = lavd idle_inhibit = true\nvcache_mode =\n  # x\n  freq\n",
                &[
                    ("name", "\"a\""),
                    ("scx_sched", "lavd"),
                    ("idle_inhibit", "true"),
                    ("vcache_mode", "freq"),
                ],
            ),
            (
                "scx_sched =\nscx_sched_props = gaming\r\nfg_hdr = a b = c # d\n",
                &[
                    ("scx_sched", ""),
                    ("scx_sched_props", "gaming"),
                    ("fg_hdr", "a b = c"),
                ],
            ),
            (
                "scx_sched = la.vd vcache_mode = none\nstart_script = \"/x \\\" y\"\nname = \"open\n",
                &[
                    ("scx_sched", "la.vd"),
                    ("vcache_mode", "none"),
                    ("start_script", "\"/x \\\" y\""),
                    ("name", "\"open"),
                ],
            ),
        ] {
            assert_eq!(
                profile_settings(text).collect::<Vec<_>>(),
                settings,
                "{text}"
            );
        }
    }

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
            ("scx_sched", "none"),
            ("vcache_mode", "cache"),
        ];
        assert_eq!(
            rewritten(file, &asked),
            file.replace("mode = true", "mode = false")
                .replace("lavd", "none")
                + "\nvcache_mode = cache\n"
        );
        assert_eq!(rewritten(file, &[]), file);
    }

    /// What falcond 2.0.14 wrote in its status for each file.
    #[test]
    fn a_file_is_read_as_falcond_reads_it() {
        for (file, vcache) in [
            ("vcache_mode =\nfreq\n", "freq"),
            ("vcache_mode # c\n= # c\n\nfreq#c\n", "freq"),
            ("vcache_mode = freq\r\nprofile_mode = none\r\n", "freq"),
            ("vcache_mode = freq vcache_mode = cache\n", "cache"),
            ("poll_interval_ms = 5000 vcache_mode = freq\n", "freq"),
            // A key falcond does not know takes the line its value is on.
            ("vcache_mode = freq\na-b = was vcache_mode = none\n", "freq"),
            ("vcache_mode = freq\nadmin =\nvcache_mode = cache\n", "freq"),
            (
                "system_processes =\n[\"a\n\", #]\n] vcache_mode = freq\n",
                "freq",
            ),
            ("Vcache_mode = freq\n", "none"),
        ] {
            assert_eq!(parse(file).vcache_mode, vcache, "{file}");
            assert_eq!(rewritten(file, &[]), file);
            assert_eq!(unreadable_line(file), None, "{file}");
            let changed = rewritten(file, &[("vcache_mode", "cache")]);
            assert_eq!(parse(&changed).vcache_mode, "cache", "{changed}");
        }
        assert_eq!(
            rewritten("admin =\n", &[("vcache_mode", "cache")]),
            "vcache_mode = cache\nadmin =\n"
        );
    }

    /// falcond 2.0.14 stops at each of these files, and runs with the second.
    #[test]
    fn what_falcond_stops_at_is_put_right() {
        for (written, right) in [
            ("scx_sched = \"lavd\"\n", "scx_sched = lavd\n"),
            ("vcache_mode = \"freq\" # x\n", "vcache_mode = freq # x\n"),
            ("vcache_mode = freq x, y\n", "vcache_mode = freq\n"),
            (
                "enable_performance_mode = \"false\"",
                "enable_performance_mode = false",
            ),
            (
                "enable_performance_mode = yes\n",
                "enable_performance_mode = true\n",
            ),
            ("poll_interval_ms = fast\n", "poll_interval_ms = 9000\n"),
            ("poll_interval_ms = 5 000\n", "poll_interval_ms = 9000\n"),
            ("poll_interval_ms = 500.5\n", "poll_interval_ms = 9000\n"),
            (
                "profile_mode =\nadmin = 1\n",
                "profile_mode = none\nadmin = 1\n",
            ),
            (
                "vcache_mode=profile_mode=htpc",
                "vcache_mode= none profile_mode=htpc",
            ),
            (
                "scx_sched = \"lavd\nadmin = 1\n",
                "scx_sched = lavd\nadmin = 1\n",
            ),
            (
                "scx_sched = \"lavd\"\nscx_sched = rusty\n",
                "scx_sched = lavd\nscx_sched = rusty\n",
            ),
        ] {
            assert_eq!(rewritten(written, &[]), right, "{written}");
            assert_eq!(parse(written), parse(right), "{written}");
            assert_eq!(rewritten(right, &[]), right);
        }
    }

    /// falcond 2.0.14 stops at each of these files, and still does once its
    /// settings are put right.
    #[test]
    fn a_line_no_repair_covers_is_named() {
        for (file, number, line) in [
            ("vcache_mode = \"freq\"\nhello\n", 2, "hello"),
            (
                "\u{feff}vcache_mode = freq\n",
                1,
                "\u{feff}vcache_mode = freq",
            ),
            ("# c\n\n[games] # c\n", 3, "[games] # c"),
            ("admin vcache_mode = freq\n", 1, "admin vcache_mode = freq"),
            (
                "system_processes = [a, b]\n",
                1,
                "system_processes = [a, b]",
            ),
            (
                "system_processes = [\"a\" \"b\"]",
                1,
                "system_processes = [\"a\" \"b\"]",
            ),
        ] {
            assert_eq!(unreadable_line(file), Some((number, line)));
            let defaults = FalcondConfig::default().settings();
            assert!(unreadable_line(&with_settings(file, &defaults)).is_some());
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

    #[test]
    fn a_profiles_line_falcond_stops_at_is_found() {
        // Each tried with falcond 2.0.14, which loads no user profile when it
        // stops at one.
        let schedulers = ["lavd".to_owned()];
        let stops = |line: &str| {
            let text = format!("name = \"g\"\n{line}\n");
            unreadable_profile_line(&text, &schedulers).map(|(number, _)| number)
        };
        for line in [
            "performance_mode =\ntrue",
            "scx_sched = lavd",
            "stop_script = \"\"",
            "start_script = \"a\\\"b\"",
            "start_script = \"a#b\"",
            "vcache_mode = cache performance_mode = true",
            "foo = [bar",
            "foo = 'a' b",
            "fg_dll_path = \"x",
            "x-y = 1 # c",
        ] {
            assert_eq!(stops(line), None, "{line}");
        }
        for line in [
            "performance_mode = \"true\"",
            "performance_mode true",
            "idle_inhibit = True",
            "dmem_protect = 1",
            "scx_sched = \"lavd\"",
            "scx_sched = nosuch",
            "scx_sched_props = turbo",
            "vcache_mode = zzz",
            "vcache_mode =",
            "vcache_mode = cache xx",
            "start_script = /opt/x",
            "start_script = \"/opt/x",
            "foo",
            "[gamescope]\nenabled = true",
        ] {
            assert_eq!(stops(line), Some(2), "{line}");
        }
        assert_eq!(
            unreadable_profile_line("name = \"g\" xx\n", &[]),
            Some((1, "name = \"g\" xx"))
        );
    }
}
