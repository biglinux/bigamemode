//! Scheduler arms. falcond owns the scheduler and sets it per game, so a
//! switch rewrites the game's falcond profile and asks falcond to reload.
//!
//! `scx_loader` authorizes switches per calling process, and would prompt at
//! every run. [`Switcher`] starts [`serve`] once as root, under one Polkit
//! approval, and sends it one request per line.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use bigame_core::bus::SYSTEM;
use bigame_core::systemd::ManagerProxyBlocking;
use bigame_core::turbo::BACKEND_UNIT;

use super::{interrupt, log, machine, seconds, signal, variable};

const SCHEDULER_LINE: &str = "scx_sched = ";
const MODE_LINE: &str = "scx_sched_props = ";
const MODES: [&str; 5] = ["default", "gaming", "power", "latency", "server"];

/// The session's end of the root process.
pub struct Switcher {
    process: Child,
    requests: Option<ChildStdin>,
    replies: BufReader<ChildStdout>,
    ready: bool,
}

impl Switcher {
    /// Asks for the approval and waits for the root side to be ready.
    pub fn start() -> Result<Self> {
        let profile = variable("SCX_PROFILE")
            .context("set SCX_PROFILE to the falcond profile name of the game")?;
        log("starting the scheduler switcher: approve the Polkit prompt");
        let mut process = Command::new("pkexec")
            .arg(std::env::current_exe()?)
            .args(["bench", "scx-switch", &profile])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("start pkexec")?;
        let requests = process.stdin.take();
        let replies = process.stdout.take().context("the switcher's output")?;
        let mut switcher = Self {
            process,
            requests,
            replies: BufReader::new(replies),
            ready: false,
        };
        let reply = switcher.reply(seconds("SCX_AUTH_TIMEOUT_S", 300)?)?;
        ensure!(
            reply == "ready",
            "the scheduler switcher did not start (Polkit refused, timed out, or bad profile)"
        );
        switcher.ready = true;
        Ok(switcher)
    }

    /// Switches, and logs what the kernel reports afterwards.
    pub fn switch(&mut self, scheduler: &str, mode: &str) -> Result<()> {
        let requests = self.requests.as_mut().context("the switcher ended")?;
        writeln!(requests, "{scheduler} {mode}")?;
        let reply = self.reply(Duration::from_secs(60))?;
        let Some(kernel) = reply.strip_prefix("ok ") else {
            bail!("scheduler switch refused: {reply:?}");
        };
        log(format_args!(
            "scheduler: asked {scheduler}/{mode}, kernel reports: {kernel}"
        ));
        Ok(())
    }

    /// The next line, empty when none came in time.
    fn reply(&mut self, timeout: Duration) -> Result<String> {
        let mut line = String::new();
        if interrupt::wait(Some(self.replies.get_ref().as_fd()), Some(timeout))? {
            self.replies.read_line(&mut line)?;
        }
        Ok(line.trim_end().to_owned())
    }
}

impl Drop for Switcher {
    /// The end of its input ends the root side, which puts the profile back.
    fn drop(&mut self) {
        self.requests = None;
        // pkexec still waiting for its approval reads no input. It has changed
        // nothing yet and still runs as this user.
        if !self.ready
            && let Ok(pid) = self.process.id().try_into()
        {
            signal(pid, libc::SIGTERM);
        }
        let _ = self.process.wait();
    }
}

/// The game's falcond profile, put back as it was when dropped.
struct Profile {
    path: PathBuf,
    original: String,
}

impl Profile {
    /// Opens the user profile `name` of the installed falcond: the only path
    /// this program writes, so nothing else may reach it through the name.
    fn open(name: &str) -> Result<Self> {
        ensure!(is_profile_name(name), "bad profile name");
        let path = bigame_core::profiles::user_dir().join(format!("{name}.conf"));
        ensure!(
            path.symlink_metadata().is_ok_and(|m| m.is_file()),
            "no such profile: {}",
            path.display()
        );
        let original = std::fs::read_to_string(&path)?;
        for line in [SCHEDULER_LINE, MODE_LINE] {
            ensure!(
                original.lines().any(|l| l.starts_with(line)),
                "{} has no `{line}` line to rewrite",
                path.display()
            );
        }
        Ok(Self { path, original })
    }

    fn write(&self, content: &str) -> Result<()> {
        std::fs::write(&self.path, content)
            .with_context(|| format!("write {}", self.path.display()))?;
        SYSTEM
            .with(|bus| {
                ManagerProxyBlocking::new(bus)?.kill_unit(BACKEND_UNIT, "main", libc::SIGHUP)
            })
            .context("ask falcond to reload")
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        if let Err(error) = self.write(&self.original) {
            log(format_args!("restoring the profile: {error:#}"));
        }
    }
}

/// `bench scx-switch PROFILE`, as root.
///
/// Each line of input is `SCHEDULER MODE` (`lavd gaming`, `none default`) and
/// is answered with `ok KERNEL-NAME` or `error WHY`; `ready` comes once,
/// before the first request. The end of the input, which includes the session
/// dying, ends it.
pub fn serve(profile: &str) -> Result<()> {
    let profile = Profile::open(profile)?;
    let installed = bigame_core::sched::detect_installed();
    let mut requests = BufReader::new(File::from(std::io::stdin().as_fd().try_clone_to_owned()?));
    let mut replies = std::io::stdout();
    writeln!(replies, "ready")?;
    loop {
        // Waiting on the descriptor would miss lines already read into the
        // buffer.
        if requests.buffer().is_empty() {
            interrupt::wait(Some(requests.get_ref().as_fd()), None)?;
        }
        let mut line = String::new();
        if requests.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let line = line.trim_end();
        let Some((scheduler, mode)) = accepted(line, &installed) else {
            writeln!(replies, "error rejected: {line}")?;
            continue;
        };
        profile.write(&with_scheduler(&profile.original, scheduler, mode))?;
        // What the kernel says, not what was asked.
        interrupt::until(Duration::from_secs(10), Duration::from_millis(200), || {
            machine::scheduler().starts_with(scheduler)
        })?;
        writeln!(replies, "ok {}", machine::scheduler())?;
    }
}

fn is_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+ -".contains(&b))
}

/// The scheduler and mode of a request, if both are known ones.
fn accepted<'a>(request: &'a str, installed: &[String]) -> Option<(&'a str, &'a str)> {
    let (scheduler, mode) = request.split_once(' ')?;
    (installed.iter().any(|name| name == scheduler) && MODES.contains(&mode))
        .then_some((scheduler, mode))
}

/// `profile` with its scheduler and mode lines replaced.
fn with_scheduler(profile: &str, scheduler: &str, mode: &str) -> String {
    profile
        .split_inclusive('\n')
        .map(|line| {
            if line.starts_with(SCHEDULER_LINE) {
                format!("{SCHEDULER_LINE}{scheduler}\n")
            } else if line.starts_with(MODE_LINE) {
                format!("{MODE_LINE}{mode}\n")
            } else {
                line.to_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_installed_schedulers_and_known_modes_are_accepted() {
        let installed = ["none", "lavd"].map(str::to_owned);
        assert_eq!(
            accepted("lavd gaming", &installed),
            Some(("lavd", "gaming"))
        );
        assert_eq!(
            accepted("none default", &installed),
            Some(("none", "default"))
        );
        for request in [
            "",
            "lavd",
            "lavd ",
            "rusty gaming",
            "../lavd gaming",
            "lavd turbo",
            "lavd gaming extra",
            "lavd\tgaming",
        ] {
            assert_eq!(accepted(request, &installed), None, "{request:?}");
        }
    }

    #[test]
    fn a_profile_name_stays_in_its_directory() {
        assert!(is_profile_name("Game 2.0+DLC_x-y"));
        for name in ["", "../falcond", "a/b", "/etc/passwd", "a\nb", "é"] {
            assert!(!is_profile_name(name), "{name:?}");
        }
    }

    #[test]
    fn only_the_scheduler_lines_of_a_profile_change() {
        let profile =
            "name = SOTTR.exe\nscx_sched = none\nscx_sched_props = default\nnote = scx_sched = x\n";
        assert_eq!(
            with_scheduler(profile, "lavd", "gaming"),
            "name = SOTTR.exe\nscx_sched = lavd\nscx_sched_props = gaming\nnote = scx_sched = x\n"
        );
    }
}
