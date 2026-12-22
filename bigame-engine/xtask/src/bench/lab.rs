//! A/B session with `SuperTuxKart`'s own benchmark, one start per run.
//!
//! Runs alternate (A B A B) rather than grouping (A A B B): grouped runs
//! confound the arm with whatever drifts over the session, chassis
//! temperature above all, and that drift is larger than most differences
//! worth detecting. The first run is discarded: a cold shader cache and a
//! cold GPU make it unlike every run after it.

use std::fmt::Write as _;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use bigame_core::{capabilities, launcher, paths, processes};

use super::machine::{self, Machine, Settings};
use super::telemetry::Telemetry;
use super::{interrupt, log, variable};

/// A benchmark still running after this long is ended.
const TIME_LIMIT: Duration = Duration::from_secs(240);

/// What the game leaves beside its log, kept with every run.
const RUN_FILES: [&str; 3] = [
    "stdout.log",
    "stdout.log.perf-report-black_forest.csv",
    "stdout.log.profile-black_forest-cpu-0.csv",
];

/// `bench lab [ARM…]`.
pub fn run(names: &[&str]) -> Result<()> {
    let rounds = super::setting("RUNS", 3)?;
    let machine = Machine::capture()?;
    let build = match variable("STK_ROOT") {
        Some(root) => {
            Some(std::fs::canonicalize(&root).with_context(|| format!("STK_ROOT={root}"))?)
        }
        None => find_build(&paths::home_dir(), 4),
    };
    let program = match &build {
        Some(root) => Some(root.join("bin/supertuxkart")).filter(|p| p.is_file()),
        None => capabilities::which("supertuxkart"),
    }
    .context("SuperTuxKart was not found")?;

    let names = if names.is_empty() {
        &["baseline", "booster"]
    } else {
        names
    };
    let mut arms = Vec::new();
    for name in names {
        if *name == "gpu_dpm_level" {
            machine.ensure_dpm()?;
        }
        let change = change(name).with_context(|| format!("unknown arm '{name}'"))?;
        arms.push(Arm { name, change });
    }

    let out = super::session_directory("supertuxkart")?;
    log(format_args!(
        "render GPU: {}    workload: {}    output: {}",
        machine.gpu.card,
        program.display(),
        out.display()
    ));
    let session = Session::begin(machine, build, program, &out)?;

    log("warm-up run (discarded)");
    let warm_up = out.join(".warmup");
    let workload = session.apply(&arms[0])?;
    session
        .measure(&workload, &warm_up)?
        .context("the warm-up run produced no result")?;
    std::fs::remove_dir_all(&warm_up)?;

    let mut results = vec![Vec::new(); arms.len()];
    for round in 1..=rounds {
        for (arm, results) in arms.iter().zip(&mut results) {
            let name = arm.name;
            let directory = super::run_directory(&out, name, round);
            let workload = session.apply(arm)?;
            // The governor and the DPM level settle.
            interrupt::pause(Duration::from_secs(3))?;
            let Some(fps) = session.measure(&workload, &directory)? else {
                log(format_args!("{name} run {round}: NO RESULT"));
                continue;
            };
            log(format_args!("{name:<16} run {round}: {fps:8.1} fps"));
            std::fs::write(directory.join("fps.txt"), format!("{fps:.4}\n"))?;
            results.push(fps);
        }
    }

    let mut raw = String::new();
    for (arm, results) in arms.iter().zip(&results) {
        write!(raw, "{} ", arm.name)?;
        for fps in results {
            write!(raw, " {fps:.4}")?;
        }
        raw.push('\n');
    }
    let path = out.join("raw.txt");
    std::fs::write(&path, raw)?;
    log(format_args!("raw results written to {}", path.display()));
    Ok(())
}

struct Arm<'a> {
    name: &'a str,
    change: Change,
}

enum Change {
    Machine(Settings),
    /// The installed game started as is: no offload, so a hybrid laptop
    /// renders it on the GPU that drives the panel.
    Nothing,
    /// Big Game Mode's launch with one of the configurations in
    /// `benchmarks/_arms-hybrid`.
    LaunchPlan(&'static str),
}

fn change(arm: &str) -> Option<Change> {
    Some(match arm {
        "baseline" => Change::Machine(machine::BASELINE),
        "booster" => Change::Machine(Settings {
            dpm: "high",
            ..machine::PERFORMANCE
        }),
        "cpu_governor" => Change::Machine(machine::CPU_GOVERNOR),
        "gpu_dpm_level" => Change::Machine(Settings {
            dpm: "high",
            ..machine::BASELINE
        }),
        "igpu" => Change::Nothing,
        "dgpu" => Change::LaunchPlan("plain"),
        "dgpu_gamescope" => Change::LaunchPlan("gamescope"),
        "dgpu_mangohud" => Change::LaunchPlan("mangohud"),
        _ => return None,
    })
}

/// How an arm changes the way the game starts.
#[derive(Default)]
struct Workload {
    environment: Vec<(String, String)>,
    /// The whole command Big Game Mode's launcher would run; empty for the
    /// game as it is.
    command: Vec<String>,
}

/// The machine and the game's own settings, both put back when dropped.
struct Session {
    machine: Machine,
    /// A build in the user's home, instead of the installed game.
    build: Option<PathBuf>,
    program: PathBuf,
    config: PathBuf,
    /// The settings file as it was, kept beside the results so that a
    /// session that crashed still leaves a copy.
    config_backup: Option<PathBuf>,
}

impl Session {
    fn begin(
        machine: Machine,
        build: Option<PathBuf>,
        program: PathBuf,
        out: &Path,
    ) -> Result<Self> {
        let config = paths::config_home().join("supertuxkart/config-0.10");
        let settings = config.join("config.xml");
        let config_backup = settings
            .is_file()
            .then(|| out.join("workload-config.original.xml"));
        if let Some(backup) = &config_backup {
            std::fs::copy(&settings, backup).context("back up the game's settings")?;
        }
        Ok(Self {
            machine,
            build,
            program,
            config,
            config_backup,
        })
    }

    fn apply(&self, arm: &Arm) -> Result<Workload> {
        match arm.change {
            Change::Machine(settings) => self.machine.apply(settings),
            Change::Nothing => {}
            Change::LaunchPlan(configuration) => {
                let arms = Path::new(env!("CARGO_MANIFEST_DIR")).join("../benchmarks/_arms-hybrid");
                let workload = self.launch_plan(&arms.join(configuration))?;
                log(format_args!("  starts as: {}", workload.command.join(" ")));
                return Ok(workload);
            }
        }
        Ok(Workload::default())
    }

    /// The command Big Game Mode's launcher builds for the game with the
    /// settings in `directory/bigame-mode`.
    fn launch_plan(&self, directory: &Path) -> Result<Workload> {
        if let Some(build) = &self.build {
            bail!(
                "a launch plan needs the installed supertuxkart, not the build in {}",
                build.display()
            );
        }
        // A relative XDG_CONFIG_HOME is ignored, and the user's own settings
        // would be read instead of the arm's.
        let directory = std::fs::canonicalize(directory)
            .with_context(|| format!("no configuration directory {}", directory.display()))?;
        let output = Command::new(super::example("launch_plan")?)
            .env("XDG_CONFIG_HOME", directory)
            .arg(&self.program)
            .arg("--benchmark")
            .stderr(Stdio::inherit())
            .output()?;
        parse_plan(&String::from_utf8(output.stdout)?)
    }

    fn command(&self, workload: &Workload) -> Command {
        let mut command = if let [program, arguments @ ..] = workload.command.as_slice() {
            let mut command = Command::new(program);
            command.args(arguments);
            command
        } else {
            let mut command = Command::new(&self.program);
            command.arg("--benchmark");
            if let Some(root) = &self.build {
                command
                    .current_dir(root)
                    .env("LD_LIBRARY_PATH", root.join("lib"))
                    .env("SUPERTUXKART_DATADIR", root)
                    .env("SUPERTUXKART_ASSETS_DIR", root.join("data/"));
            }
            command
        };
        command
            .envs(
                workload
                    .environment
                    .iter()
                    .map(|(name, value)| (name, value)),
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Runs the benchmark into `directory` and returns its average frame
    /// rate, or `None` when it left no result.
    fn measure(&self, workload: &Workload, directory: &Path) -> Result<Option<f64>> {
        std::fs::create_dir_all(directory)?;
        let log = self.config.join("stdout.log");
        // The game writes it anew; one left by an earlier run would be taken
        // for the result of a run that never got that far.
        if log.exists() {
            std::fs::remove_file(&log)?;
        }
        let telemetry = Telemetry::start(&self.machine.gpu, &directory.join("gpu.csv"))?;
        run_to_end(self.command(workload))?;
        drop(telemetry);

        let Ok(log) = std::fs::read(log) else {
            return Ok(None);
        };
        let log = String::from_utf8_lossy(&log);
        let Some(summary) = log
            .lines()
            .rfind(|line| line.contains("Profiler: Frame count"))
        else {
            return Ok(None);
        };
        for name in RUN_FILES {
            let file = self.config.join(name);
            if file.is_file() {
                std::fs::copy(file, directory.join(name))?;
            }
        }
        let fps = average_fps(summary);
        if fps.is_some() {
            std::fs::write(directory.join("summary.txt"), format!("{summary}\n"))?;
        }
        Ok(fps)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.machine.restore();
        if let Some(backup) = &self.config_backup {
            match std::fs::copy(backup, self.config.join("config.xml")) {
                Ok(_) => log(format_args!(
                    "workload configuration restored from {}",
                    backup.display()
                )),
                Err(error) => log(format_args!(
                    "workload configuration not restored from {}: {error}",
                    backup.display()
                )),
            }
        }
    }
}

/// Runs `command` until it ends, [`TIME_LIMIT`] passes or a signal ends the
/// session; whatever it started ends with it.
fn run_to_end(mut command: Command) -> Result<()> {
    launcher::in_own_process_group(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("start {}", command.get_program().display()))?;
    let ended = processes::exit_watch(child.id())
        .context("the kernel has no pidfd")
        .and_then(|exit| interrupt::wait(Some(exit.as_fd()), Some(TIME_LIMIT)));
    if matches!(ended, Ok(true)) {
        child.wait()?;
    } else {
        launcher::terminate(&mut child)?;
    }
    ended.map(drop)
}

/// The first directory with a `bin/supertuxkart`, at most `depth` levels
/// under `directory`, links not followed.
fn find_build(directory: &Path, depth: u32) -> Option<PathBuf> {
    let program = directory.join("bin/supertuxkart");
    if program.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Some(directory.to_owned());
    }
    let depth = depth.checked_sub(1)?;
    std::fs::read_dir(directory)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .find_map(|entry| find_build(&entry.path(), depth))
}

fn assignment(text: &str) -> Result<(String, String)> {
    let (name, value) = text
        .split_once('=')
        .with_context(|| format!("{text:?} is not NAME=VALUE"))?;
    Ok((name.to_owned(), value.to_owned()))
}

/// The lines of the `launch_plan` example: `env NAME=VALUE`, `program PATH`,
/// `arg TEXT`.
fn parse_plan(text: &str) -> Result<Workload> {
    let mut workload = Workload::default();
    for line in text.lines() {
        match line.split_once(' ') {
            Some(("env", variable)) => workload.environment.push(assignment(variable)?),
            Some(("program" | "arg", word)) => workload.command.push(word.to_owned()),
            _ => {}
        }
    }
    ensure!(
        !workload.command.is_empty(),
        "the launch plan printed no command"
    );
    Ok(workload)
}

/// The rate of a `Frame count 'N', Time (ms) 'M'` line.
fn average_fps(summary: &str) -> Option<f64> {
    let quoted = |label: &str| {
        let (_, rest) = summary.split_once(label)?;
        rest.strip_prefix(" '")?
            .split('\'')
            .next()?
            .parse::<u32>()
            .ok()
    };
    let frames = quoted("Frame count")?;
    let milliseconds = quoted("Time (ms)").filter(|ms| *ms > 0)?;
    Some(f64::from(frames) / (f64::from(milliseconds) / 1000.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_rate_comes_from_the_game_s_summary() {
        let line = "[info   ] Profiler: Frame count '3523', Time (ms) '38134', Steady FPS '36', Mostly stable FPS '54', Typical FPS '92'";
        let fps = average_fps(line).map(|fps| format!("{fps:.4}"));
        assert_eq!(fps.as_deref(), Some("92.3847"));
        assert_eq!(average_fps("Frame count '10', Time (ms) '0'"), None);
        assert_eq!(average_fps("Frame count ''"), None);
    }

    #[test]
    fn a_launch_plan_keeps_empty_arguments_and_spaces() {
        let plan = parse_plan("env A=b=c d\nprogram /usr/bin/x\narg -W\narg \narg two words\n");
        let plan = plan.unwrap();
        assert_eq!(plan.environment, [("A".to_owned(), "b=c d".to_owned())]);
        assert_eq!(plan.command, ["/usr/bin/x", "-W", "", "two words"]);
        assert!(parse_plan("env A=b\n").is_err());
    }

    #[test]
    fn a_build_is_found_within_the_depth() {
        let home = tempfile::tempdir().unwrap();
        let build = home.path().join("games/stk");
        std::fs::create_dir_all(build.join("bin")).unwrap();
        std::fs::write(build.join("bin/supertuxkart"), "").unwrap();
        assert_eq!(find_build(home.path(), 2), Some(build));
        assert_eq!(find_build(home.path(), 1), None);
    }
}
