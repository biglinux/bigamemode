//! falcond's configuration (`/etc/falcond/config.conf`): reading it, and
//! changing single settings of it through the privileged helper, authorized
//! by Polkit.
//!
//! The file is the administrator's too: a change carries over every line it
//! does not touch, as the file has it at that moment.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};

/// falcond's configuration file.
///
/// This is `config.conf`, **not** `falcond.conf`: falcond never opens the
/// latter, so a setting written there silently does nothing. falcond 2.0.2's
/// binary contains `/etc/falcond/config.conf` and no other configuration path,
/// and a stock `/etc/falcond/` holds exactly that one file.
pub const CONFIG_PATH: &str = "/etc/falcond/config.conf";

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
        [
            (
                "enable_performance_mode",
                self.enable_performance_mode.to_string(),
            ),
            ("scx_sched", self.scx_sched.clone()),
            ("scx_sched_props", self.scx_sched_props.clone()),
            ("vcache_mode", self.vcache_mode.clone()),
            ("profile_mode", self.profile_mode.clone()),
            ("poll_interval_ms", self.poll_interval_ms.to_string()),
        ]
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

/// The `key = value` of a line; `None` for a comment or a blank line.
fn setting(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim()))
}

fn parse(content: &str) -> FalcondConfig {
    let mut cfg = FalcondConfig::default();
    for (key, value) in content.lines().filter_map(setting) {
        let value = value.trim_matches('"');
        match key {
            "enable_performance_mode" => cfg.enable_performance_mode = value == "true",
            "scx_sched" => value.clone_into(&mut cfg.scx_sched),
            "scx_sched_props" => value.clone_into(&mut cfg.scx_sched_props),
            "vcache_mode" => value.clone_into(&mut cfg.vcache_mode),
            "profile_mode" => value.clone_into(&mut cfg.profile_mode),
            "poll_interval_ms" => cfg.poll_interval_ms = value.parse().unwrap_or(9000),
            _ => {}
        }
    }
    cfg
}

/// Change falcond's configuration from `was` to `now`: only the settings
/// that differ are written, over the file as it is at this moment.
///
/// The privileged helper writes it as root and reloads falcond with `SIGHUP`,
/// or restarts it when a setting falcond reads only at start-up changed.
///
/// Blocks, so never on the GTK main loop.
///
/// # Errors
/// Returns an error if the file exists and cannot be read, or the helper
/// refuses the result or cannot be reached.
pub fn change_blocking(was: &FalcondConfig, now: &FalcondConfig) -> Result<()> {
    if was == now {
        return Ok(());
    }
    let content = changed(text_of(Path::new(CONFIG_PATH))?.as_deref(), was, now);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let proxy = crate::dbus_client::daemon_proxy().await?;
            proxy.apply_falcond_config(&content).await?;
            Ok(())
        })
}

/// `content` with the settings that differ between `was` and `now` set to
/// `now`'s, every other line as it is; all of `now` where there is no file.
fn changed(content: Option<&str>, was: &FalcondConfig, now: &FalcondConfig) -> String {
    let mut out = String::new();
    let mut pending: Vec<(&str, String)> = now
        .settings()
        .into_iter()
        .zip(was.settings())
        .filter(|(now, was)| content.is_none() || now != was)
        .map(|(now, _)| now)
        .collect();
    let mut lines = content.unwrap_or_default().lines();
    while let Some(line) = lines.next() {
        let Some((key, value)) = setting(line) else {
            let _ = writeln!(out, "{line}");
            continue;
        };
        if let Some(at) = pending.iter().position(|(k, _)| *k == key) {
            let (key, value) = pending.remove(at);
            let _ = writeln!(out, "{key} = {value}");
        } else if value.starts_with('[') && !value.contains(']') {
            // falcond reads a list spread over lines; the helper takes one
            // on a single line only.
            let mut list = value.to_owned();
            for rest in lines.by_ref().map(str::trim) {
                if rest.starts_with('#') {
                    continue;
                }
                list.push_str(rest);
                if rest.contains(']') {
                    break;
                }
            }
            let _ = writeln!(out, "{key} = {}", list.replace(",]", "]"));
        } else {
            let _ = writeln!(out, "{line}");
        }
    }
    for (key, value) in pending {
        let _ = writeln!(out, "{key} = {value}");
    }
    out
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
    fn a_change_keeps_every_other_line() {
        let file = "# set by the administrator\nenable_performance_mode = true\n\n\
                    system_processes = [\n  \"mylauncher.exe\",\n  # the store\n  \"store.exe\",\n]\n\
                    scx_sched = \"lavd\"\nadmin_note = keep\npoll_interval_ms = 5000\n";
        let shown = FalcondConfig {
            scx_sched: "lavd".into(),
            ..FalcondConfig::default()
        };
        let asked = FalcondConfig {
            enable_performance_mode: false,
            vcache_mode: "cache".into(),
            ..shown.clone()
        };
        // The interval the page still shows as 9000 is not written back.
        assert_eq!(
            changed(Some(file), &shown, &asked),
            "# set by the administrator\nenable_performance_mode = false\n\n\
             system_processes = [\"mylauncher.exe\",\"store.exe\"]\n\
             scx_sched = \"lavd\"\nadmin_note = keep\npoll_interval_ms = 5000\n\
             vcache_mode = cache\n"
        );
    }

    #[test]
    fn a_new_file_holds_every_setting() {
        let asked = FalcondConfig {
            poll_interval_ms: 5000,
            ..FalcondConfig::default()
        };
        let text = changed(None, &FalcondConfig::default(), &asked);
        assert_eq!(text.lines().count(), 6);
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
