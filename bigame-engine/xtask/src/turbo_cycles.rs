//! Turbo on, a game, Turbo off, again and again with the real falcond, some
//! rounds with a failure in the middle. Every round has to leave the machine
//! as the first one found it.
//!
//! It stops services and changes the power profile, so it runs only as root
//! in a virtual machine, with the package, falcond, power-profiles-daemon and
//! `scx_loader` installed.

use crate::report::Report;
use anyhow::{Context, bail, ensure};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::time::{Duration, Instant};
use zbus::blocking::Connection;

const HELPER: &str = "bigame-daemon.service";
const FALCOND: &str = "falcond.service";
const CONFIG: &str = "/etc/falcond/config.conf";
const RECORDS: &str = "/var/lib/bigame-mode";
const SCHEDULER: &str = "/sys/kernel/sched_ext/root/ops";
/// The game's program and profile.
const GAME: &str = "bigame-cycles";
const SETTLE_LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug)]
enum Fault {
    None,
    GameBeforeTurbo,
    FalcondKilledInGame,
    TurboOffInGame,
    TwoWindowsToggling,
    SettingsSavedInGame,
    FalcondStoppedOutside,
    SchedulerByHand,
    SettingsSavedAfterCrash,
    HelperKilledTurningOn,
    HelperKilledTurningOff,
}

const FAULTS: [Fault; 11] = [
    Fault::None,
    Fault::GameBeforeTurbo,
    Fault::FalcondKilledInGame,
    Fault::TurboOffInGame,
    Fault::TwoWindowsToggling,
    Fault::SettingsSavedInGame,
    Fault::FalcondStoppedOutside,
    Fault::SchedulerByHand,
    Fault::SettingsSavedAfterCrash,
    Fault::HelperKilledTurningOn,
    Fault::HelperKilledTurningOff,
];
/// The first of [`FAULTS`], which leave the helper running.
const FAULTS_OUTSIDE_THE_HELPER: usize = 9;
/// The mode of the scheduler started by hand: not the one falcond asks for.
const MODE_BY_HAND: u32 = 1;

/// What Turbo may change and has to put back.
#[derive(Debug, PartialEq)]
struct Machine {
    falcond: String,
    scheduler: String,
    power_profile: String,
    settings: String,
    records: Vec<String>,
}

/// What the helper uses.
struct Usage {
    process: u32,
    descriptors: usize,
    threads: usize,
    resident_kib: u64,
}

#[derive(Default)]
struct Times {
    on: Vec<Duration>,
    recognized: Vec<Duration>,
    off: Vec<Duration>,
}

struct Session {
    bus: Connection,
    game: PathBuf,
    times: Times,
}

/// The game: runs until it is ended.
pub fn play() -> ExitCode {
    std::thread::sleep(Duration::from_secs(600));
    ExitCode::SUCCESS
}

pub fn run(cycles: u32) -> anyhow::Result<ExitCode> {
    ensure!(
        Command::new("systemd-detect-virt")
            .args(["--vm", "--quiet"])
            .status()?
            .success(),
        "this changes the whole machine: run it in a virtual machine"
    );
    let directory = tempfile::tempdir_in("/usr/local")?;
    let game = directory.path().join(GAME);
    std::fs::copy(std::env::current_exe()?, &game)?;
    let mut session = Session {
        bus: Connection::system()?,
        game,
        times: Times::default(),
    };
    let profile = format!(
        "name = \"{GAME}\"\nperformance_mode = true\nscx_sched = none\n\
         scx_sched_props = default\nvcache_mode = none\nidle_inhibit = false\n"
    );
    session.call("SaveProfile", &(GAME, profile))?;
    let result = session.cycles(cycles);
    session.call("SetGameBackend", &false)?;
    session.call("DeleteProfile", &GAME)?;
    result
}

impl Session {
    fn cycles(&mut self, cycles: u32) -> anyhow::Result<ExitCode> {
        // The first round writes the records that stay.
        self.round(Fault::None, 0)?;
        self.times = Times::default();
        let found = self.machine()?;
        println!("{found:#?}");

        let mut report = Report::default();
        let mut usage = Vec::new();
        for cycle in 1..=cycles {
            // The second half stays with one helper, which shows what it keeps.
            let faults = if cycle <= cycles / 2 {
                &FAULTS[..]
            } else {
                &FAULTS[..FAULTS_OUTSIDE_THE_HELPER]
            };
            let fault = faults[cycle as usize % faults.len()];
            let started = Instant::now();
            let outcome = self.round(fault, cycle).and_then(|()| {
                let left = self.machine()?;
                ensure!(left == found, "left {left:#?}");
                Ok(())
            });
            let problem = outcome.err().map(|e| format!("{e:#}"));
            report.check(
                problem.is_none(),
                format_args!("{cycle:>4} {fault:?} ({:.1?})", started.elapsed()),
                format_args!("{cycle:>4} {fault:?}: {problem:?}"),
            );
            if problem.is_some() {
                self.recover();
            }
            usage.extend(helper_usage());
        }

        self.times.print();
        let last_process = usage.last().map(|u: &Usage| u.process);
        let steady: Vec<&Usage> = usage
            .iter()
            .filter(|u| Some(u.process) == last_process)
            .skip(FAULTS_OUTSIDE_THE_HELPER)
            .collect();
        if let (Some(first), Some(last)) = (steady.first(), steady.last()) {
            let change = format!(
                "one helper over {} rounds: {} to {} descriptors, {} to {} threads",
                steady.len(),
                first.descriptors,
                last.descriptors,
                first.threads,
                last.threads
            );
            // One more of each can be a call still being answered.
            let kept = last.descriptors > first.descriptors + 1 || last.threads > first.threads + 1;
            report.check(!kept, &change, &change);
        }
        if let (Some(least), Some(most)) = (
            usage.iter().map(|u| u.resident_kib).min(),
            usage.iter().map(|u| u.resident_kib).max(),
        ) {
            println!("Helper memory: {least} to {most} KiB resident");
        }
        Ok(report.finish("The machine was put back after every round"))
    }

    fn round(&mut self, fault: Fault, cycle: u32) -> anyhow::Result<()> {
        // Spread over the moments of a switch, which takes 0.3 to 0.4 s.
        let moment = Duration::from_millis(u64::from(cycle) * 37 % 450);
        let mut early_game = match fault {
            Fault::GameBeforeTurbo => Some(self.start_game()?),
            Fault::HelperKilledTurningOn => {
                self.kill_helper_while_turning(true, moment)?;
                None
            }
            Fault::TwoWindowsToggling => {
                toggle_from_two_windows();
                None
            }
            Fault::FalcondStoppedOutside => {
                self.call("SetGameBackend", &true)?;
                systemctl(&["stop", FALCOND])?;
                None
            }
            Fault::SchedulerByHand => {
                self.start_scheduler("bpfland", MODE_BY_HAND)?;
                self.set_setting("scx_sched", "lavd")?;
                None
            }
            _ => None,
        };

        let started = Instant::now();
        self.call("SetGameBackend", &true)?;
        self.times.on.push(started.elapsed());
        ensure!(unit(FALCOND, "ActiveState")? == "active", "falcond is off");

        let mut game = match early_game.take() {
            Some(game) => game,
            None => self.start_game()?,
        };
        let started = Instant::now();
        self.settle("the game is not recognized", |s| {
            Ok(active_profile() == GAME && s.power_profile()? == "performance")
        })?;
        self.times.recognized.push(started.elapsed());

        match fault {
            Fault::FalcondKilledInGame | Fault::SettingsSavedAfterCrash => {
                let killed = unit(FALCOND, "InvocationID")?;
                systemctl(&["kill", "--signal=KILL", FALCOND])?;
                self.settle("falcond did not come back to the game", |_| {
                    Ok(unit(FALCOND, "InvocationID")? != killed && active_profile() == GAME)
                })?;
            }
            Fault::SettingsSavedInGame => self.save_settings_in_game()?,
            Fault::TurboOffInGame => {
                self.turn_off()?;
                ensure!(self.power_profile()? == "balanced", "the game kept Turbo");
            }
            _ => {}
        }
        game.0.kill()?;
        game.0.wait()?;
        if !matches!(fault, Fault::TurboOffInGame) {
            self.settle("the game's profile stayed", |_| {
                Ok(active_profile() == "None")
            })?;
        }
        if matches!(fault, Fault::SettingsSavedAfterCrash) {
            // Restarted for them, falcond is no longer one that crashed.
            let props = self.set_setting("scx_sched_props", "gaming")?;
            self.set_setting("scx_sched_props", &props)?;
        }
        if matches!(fault, Fault::HelperKilledTurningOff) {
            self.kill_helper_while_turning(false, moment)?;
        }
        self.turn_off()?;
        if matches!(fault, Fault::SchedulerByHand) {
            self.set_setting("scx_sched", "none")?;
            ensure!(
                loaded_scheduler().starts_with("bpfland") && self.scheduler_mode()? == MODE_BY_HAND,
                "the scheduler started by hand did not come back as it was"
            );
            systemctl(&["restart", "scx_loader.service"])?;
            self.settle("the scheduler started by hand stays", |_| {
                Ok(loaded_scheduler().is_empty())
            })?;
        }
        Ok(())
    }

    /// Save a setting falcond reads only as it starts, and wait for the
    /// falcond that runs, if one does, to be restarted for it. Returns the
    /// value it had.
    fn set_setting(&self, key: &str, value: &str) -> anyhow::Result<String> {
        let settings = std::fs::read_to_string(CONFIG)?;
        let line = settings
            .lines()
            .find(|line| line.split('=').next().is_some_and(|k| k.trim() == key))
            .with_context(|| format!("{CONFIG} has no {key}"))?;
        let before = line.split_once('=').map_or("", |(_, v)| v.trim());
        let running = unit(FALCOND, "InvocationID")?;
        let is_running = unit(FALCOND, "ActiveState")? == "active";
        self.call(
            "ApplyFalcondConfig",
            &settings.replace(line, &format!("{key} = {value}")),
        )?;
        if is_running {
            self.settle("falcond was not restarted for its settings", |_| {
                Ok(unit(FALCOND, "InvocationID")? != running)
            })?;
        }
        Ok(before.to_owned())
    }

    fn scheduler_mode(&self) -> anyhow::Result<u32> {
        let reply = self.bus.call_method(
            Some("org.scx.Loader"),
            "/org/scx/Loader",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.scx.Loader", "SchedulerMode"),
        )?;
        let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
        Ok(u32::try_from(value)?)
    }

    fn start_scheduler(&self, name: &str, mode: u32) -> anyhow::Result<()> {
        self.bus.call_method(
            Some("org.scx.Loader"),
            "/org/scx/Loader",
            Some("org.scx.Loader"),
            "StartScheduler",
            &(format!("scx_{name}"), mode),
        )?;
        self.settle("the scheduler was not loaded", |_| {
            Ok(loaded_scheduler().starts_with(name))
        })
    }

    /// The settings read at falcond's start wait for the game to end.
    fn save_settings_in_game(&self) -> anyhow::Result<()> {
        let settings = std::fs::read_to_string(CONFIG).unwrap_or_default();
        let running = unit(FALCOND, "InvocationID")?;
        self.call("ApplyFalcondConfig", &format!("{settings}\n"))?;
        let changed = if settings.contains("poll_interval_ms = 9000") {
            settings.replace("poll_interval_ms = 9000", "poll_interval_ms = 8000")
        } else {
            settings.clone() + "poll_interval_ms = 8000\n"
        };
        self.call("ApplyFalcondConfig", &changed)?;
        std::thread::sleep(Duration::from_secs(1));
        ensure!(
            unit(FALCOND, "InvocationID")? == running,
            "falcond was restarted under the game"
        );
        self.call("ApplyFalcondConfig", &settings)?;
        Ok(())
    }

    fn turn_off(&mut self) -> anyhow::Result<()> {
        let started = Instant::now();
        self.call("SetGameBackend", &false)?;
        self.times.off.push(started.elapsed());
        Ok(())
    }

    fn start_game(&self) -> anyhow::Result<Game> {
        Ok(Game(
            Command::new(&self.game)
                .args(["turbo-cycles", "game"])
                .spawn()?,
        ))
    }

    fn kill_helper_while_turning(&self, on: bool, moment: Duration) -> anyhow::Result<()> {
        std::thread::scope(|scope| {
            // Its answer, or that it was killed, is not what is tested.
            scope.spawn(|| self.call("SetGameBackend", &on));
            std::thread::sleep(moment);
            let killed = unit(HELPER, "MainPID")?;
            systemctl(&["kill", "--signal=KILL", HELPER])?;
            // Until it is gone, the bus still gives it the next call.
            self.settle("the helper did not end", |_| {
                Ok(unit(HELPER, "MainPID")? != killed)
            })
        })
    }

    /// Off, whatever a failed round left.
    fn recover(&self) {
        std::thread::sleep(Duration::from_secs(2));
        if let Err(error) = self.call("SetGameBackend", &false) {
            println!("        Turbo stays on: {error:#}");
        }
    }

    fn settle(
        &self,
        otherwise: &str,
        reached: impl Fn(&Self) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        let deadline = Instant::now() + SETTLE_LIMIT;
        while !reached(self)? {
            ensure!(
                Instant::now() < deadline,
                "{otherwise}: {:#?}",
                self.machine()?
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    fn call<B>(&self, method: &str, body: &B) -> anyhow::Result<()>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        call(&self.bus, method, body)
    }

    fn power_profile(&self) -> anyhow::Result<String> {
        let reply = self.bus.call_method(
            Some("org.freedesktop.UPower.PowerProfiles"),
            "/org/freedesktop/UPower/PowerProfiles",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.UPower.PowerProfiles", "ActiveProfile"),
        )?;
        let value: zbus::zvariant::OwnedValue = reply.body().deserialize()?;
        Ok(String::try_from(value)?)
    }

    fn machine(&self) -> anyhow::Result<Machine> {
        let mut records: Vec<String> = std::fs::read_dir(RECORDS)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        records.sort();
        Ok(Machine {
            falcond: format!(
                "{} {}",
                unit(FALCOND, "ActiveState")?,
                unit(FALCOND, "UnitFileState")?
            ),
            scheduler: loaded_scheduler(),
            power_profile: self.power_profile()?,
            settings: std::fs::read_to_string(CONFIG).unwrap_or_default(),
            records,
        })
    }
}

impl Times {
    fn print(&self) {
        for (what, times) in [
            ("Turbo on", &self.on),
            ("Game recognized", &self.recognized),
            ("Turbo off", &self.off),
        ] {
            let mut times = times.clone();
            times.sort();
            if let Some(longest) = times.last() {
                println!(
                    "{what}: median {:.2?}, longest {longest:.2?}, {} times",
                    times[times.len() / 2],
                    times.len()
                );
            }
        }
    }
}

/// Ended when dropped, so a failed round leaves no game behind.
struct Game(Child);

impl Drop for Game {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The window and the tray, each asking for its own state at once.
fn toggle_from_two_windows() {
    std::thread::scope(|scope| {
        for first in [true, false] {
            scope.spawn(move || -> anyhow::Result<()> {
                let bus = Connection::system()?;
                for on in [first, !first, first] {
                    call(&bus, "SetGameBackend", &on)?;
                }
                Ok(())
            });
        }
    });
}

fn call<B>(bus: &Connection, method: &str, body: &B) -> anyhow::Result<()>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    let name = "com.biglinux.BiGameMode";
    bus.call_method(
        Some(name),
        "/com/biglinux/BiGameMode",
        Some(name),
        method,
        body,
    )
    .with_context(|| method.to_owned())?;
    Ok(())
}

fn loaded_scheduler() -> String {
    std::fs::read_to_string(SCHEDULER).unwrap_or_default()
}

fn active_profile() -> String {
    std::fs::read_to_string("/var/lib/falcond/status")
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("ACTIVE_PROFILE: "))
        .unwrap_or("None")
        .to_owned()
}

fn unit(name: &str, property: &str) -> anyhow::Result<String> {
    let output = Command::new("systemctl")
        .args(["show", "--value", "--property", property, name])
        .output()?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn systemctl(arguments: &[&str]) -> anyhow::Result<()> {
    if !Command::new("systemctl")
        .args(arguments)
        .status()?
        .success()
    {
        bail!("systemctl {arguments:?} failed");
    }
    Ok(())
}

fn helper_usage() -> Option<Usage> {
    let process: u32 = unit(HELPER, "MainPID").ok()?.parse().ok()?;
    let directory = Path::new("/proc").join(process.to_string());
    let count = |what: &str| Some(std::fs::read_dir(directory.join(what)).ok()?.count());
    let status = std::fs::read_to_string(directory.join("status")).ok()?;
    let resident = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?;
    Some(Usage {
        process,
        descriptors: count("fd")?,
        threads: count("task")?,
        resident_kib: resident.split_whitespace().next()?.parse().ok()?,
    })
}
