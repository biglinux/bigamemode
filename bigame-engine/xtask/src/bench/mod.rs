//! Benchmark sessions: drives games through A/B runs and records the machine.
//!
//! A session captures the machine's state before it changes anything and puts
//! it back when it ends, including on SIGINT, SIGTERM and SIGHUP.

mod game;
mod interrupt;
mod key;
mod lab;
mod machine;
mod relaunch;
mod scheduler;
mod sottr_arms;
mod telemetry;
mod windows;

use std::fmt::Display;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result, bail};

const USAGE: &str = "\
usage: cargo xtask bench TOOL

  game [ARM…]                  A/B session in a running game's own benchmark
  lab [ARM…]                   A/B session with SuperTuxKart
  relaunch ARM…                one game launch per run, for arms that need it closed
  gpu-telemetry CARD OUT.csv   sample GPU and CPU until interrupted
  press-key KEY [SECONDS]      hold one key on a virtual keyboard
  scx-switch PROFILE           root side of a scheduler session, started by `game`

Every session reads RUNS, LABEL, OUT_ROOT, CARD and INTERVAL.
game: GAME, SETTLE_S, TIMEOUT_S, SCX_PROFILE, SCX_AUTH_TIMEOUT_S, FG_PROCESS,
      TURBO_BIN, MANGOHUD_CSV_DIR, MANGOHUD_LOG_DELAY_S
lab: STK_ROOT        relaunch: MENU_WAIT_S and those of game";

/// Runs `cargo xtask bench TOOL ARGUMENTS`.
///
/// # Errors
/// What the tool reports.
pub fn run(arguments: &[String]) -> Result<ExitCode> {
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    if let ["press-key", key, hold @ ..] = words.as_slice()
        && hold.len() < 2
    {
        let hold = hold.first().map_or(Ok(0.25), |s| s.parse())?;
        key::press(key, Duration::try_from_secs_f64(hold)?)?;
        return Ok(ExitCode::SUCCESS);
    }

    interrupt::catch_signals()?;
    let outcome = match words.as_slice() {
        ["game", arms @ ..] => game::run(arms),
        ["lab", arms @ ..] => lab::run(arms),
        ["relaunch", arms @ ..] => relaunch::run(arms),
        ["gpu-telemetry", card, out] => telemetry::record(card, Path::new(out)),
        ["scx-switch", profile] => scheduler::serve(profile),
        _ => {
            eprintln!("{USAGE}");
            return Ok(ExitCode::from(2));
        }
    };
    if interrupt::pending() {
        return Ok(ExitCode::from(130));
    }
    outcome.map(|()| ExitCode::SUCCESS)
}

/// One line of the session's log. A terminal that is gone must not stop the
/// machine from being put back, so a failed write is ignored.
fn log(message: impl Display) {
    let now = local_time();
    let _ = writeln!(
        std::io::stderr(),
        "{:02}:{:02}:{:02}  {message}",
        now.tm_hour,
        now.tm_min,
        now.tm_sec
    );
}

fn local_time() -> libc::tm {
    // SAFETY: an all-zero `tm` is valid, `time` accepts a null pointer, and
    // `localtime_r` writes only into the `tm` it is given.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let now = libc::time(std::ptr::null_mut());
        libc::localtime_r(&raw const now, &raw mut tm);
        tm
    }
}

/// An environment variable, unset when empty.
fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn setting<T: FromStr>(name: &str, default: T) -> Result<T> {
    let Some(value) = variable(name) else {
        return Ok(default);
    };
    match value.parse() {
        Ok(parsed) => Ok(parsed),
        Err(_) => bail!("{name}={value} is not a valid value"),
    }
}

fn seconds(name: &str, default: u64) -> Result<Duration> {
    setting(name, default).map(Duration::from_secs)
}

/// Creates `$OUT_ROOT/DATE-WORKLOAD[-$LABEL]`, the date first because the
/// reports read it from there.
fn session_directory(workload: &str) -> Result<PathBuf> {
    let now = local_time();
    let label = variable("LABEL").map_or_else(String::new, |l| format!("-{l}"));
    let out =
        Path::new(&variable("OUT_ROOT").unwrap_or_else(|| "benchmarks".into())).join(format!(
            "{:04}-{:02}-{:02}-{workload}{label}",
            now.tm_year + 1900,
            now.tm_mon + 1,
            now.tm_mday
        ));
    std::fs::create_dir_all(&out).with_context(|| format!("create {}", out.display()))?;
    Ok(out)
}

fn run_directory(session: &Path, arm: &str, round: usize) -> PathBuf {
    session.join(arm).join(format!("run-{round:02}"))
}

/// The arms in the order of `round` (from 1): A B C, B C A, C A B. No arm is
/// always first, when the card is coolest, or last, when it is warmest.
fn rotated<T>(arms: &[T], round: usize) -> impl Iterator<Item = &T> {
    arms.iter().cycle().skip(round - 1).take(arms.len())
}

/// A program built from bigame-core's examples in the release profile.
fn example(name: &str) -> Result<PathBuf> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../target/release/examples")
        .join(name);
    if !path.is_file() {
        bail!("build it first: cargo build --release -p bigame-core --example {name}");
    }
    Ok(path)
}

/// The processes whose kernel name is `name`.
fn processes(name: &str) -> Vec<libc::pid_t> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let comm = std::fs::read_to_string(entry.path().join("comm")).ok()?;
            (comm.trim_end() == name).then_some(pid)
        })
        .collect()
}

fn signal(pid: libc::pid_t, signal: libc::c_int) {
    // SAFETY: kill takes two integers. A process already gone yields ESRCH,
    // which is what the caller wanted.
    unsafe { libc::kill(pid, signal) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arms_rotate_one_place_per_round() {
        let order = |round| {
            rotated(&["a", "b", "c"], round)
                .copied()
                .collect::<String>()
        };
        assert_eq!(
            [order(1), order(2), order(3), order(4)],
            ["abc", "bca", "cab", "abc"]
        );
    }
}
