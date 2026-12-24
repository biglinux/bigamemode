//! A/B session against a game's own built-in benchmark.
//!
//! The Crystal Dynamics titles end their benchmark on a results screen that
//! offers "\[R\] Run benchmark" again. One launch is then enough for a whole
//! session: the game stays loaded, its caches stay warm, and every run after
//! the first, which is discarded, differs only in what the arm changes.
//!
//! The game must already be on that screen, or in its first pass, which
//! becomes the warm-up.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use bigame_core::benchmark::native;
use bigame_core::{capabilities, fg, paths};

use super::machine::{self, Machine, Settings};
use super::scheduler::Switcher;
use super::telemetry::Telemetry;
use super::windows::Windows;
use super::{interrupt, key, log, processes, seconds, signal, variable};

/// The one game driven so far: Shadow of the Tomb Raider.
pub const APP_ID: &str = "750920";
pub const PROCESS: &str = "SOTTR.exe";
pub const WINDOW_NAME: &str = "^Shadow of the Tomb Raider";
const TITLE: &str = "Shadow of the Tomb Raider";
const RERUN_KEY: &str = "r";

enum Arm {
    /// A machine state and nothing else.
    Machine(Settings),
    /// The product's own overhead: its running window polls as usual, or is
    /// frozen, so that nothing it owns is restored or torn down.
    WindowFrozen(bool),
    /// Turbo as the Home button switches it.
    Turbo(bool),
    /// The game's lsfg-vk multiplier, 1 for no frame generation. lsfg-vk
    /// reads the entry again while the game runs.
    FrameGeneration(u32),
    /// A scheduler and its mode, through falcond.
    Scheduler(&'static str, &'static str),
}

impl Arm {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "baseline" => Self::Machine(machine::BASELINE),
            "rest" => Self::Machine(machine::PERFORMANCE),
            "gpu_dpm_level" => Self::Machine(Settings {
                dpm: "high",
                ..machine::PERFORMANCE
            }),
            "cpu_governor" => Self::Machine(machine::CPU_GOVERNOR),
            "ui_polling" => Self::WindowFrozen(false),
            "ui_paused" => Self::WindowFrozen(true),
            "turbo_off" => Self::Turbo(false),
            "turbo_on" => Self::Turbo(true),
            "fg_off" => Self::FrameGeneration(1),
            "fg_x2" => Self::FrameGeneration(2),
            "fg_x3" => Self::FrameGeneration(3),
            "scx_none" => Self::Scheduler("none", "default"),
            "scx_lavd" => Self::Scheduler("lavd", "gaming"),
            "scx_bpfland" => Self::Scheduler("bpfland", "gaming"),
            _ => return None,
        })
    }
}

/// `bench game [ARM…]`.
pub fn run(names: &[&str]) -> Result<()> {
    if let Some(game) = variable("GAME") {
        ensure!(game == "sottr", "unknown GAME '{game}'");
    }
    let rounds = super::setting("RUNS", 3)?;
    let game = Game::attach()?;
    let mut session = Session::capture()?;

    let names = if names.is_empty() {
        &["rest", "gpu_dpm_level"]
    } else {
        names
    };
    let arms = names
        .iter()
        .map(|name| Ok((*name, session.arm(name)?)))
        .collect::<Result<Vec<_>>>()?;

    let out = super::session_directory("sottr")?;
    log(format_args!(
        "{TITLE}  window {}  GPU {}  output {}",
        game.window,
        session.machine.gpu.card,
        out.display()
    ));
    std::fs::write(out.join("state-before.txt"), session.machine.original())?;

    // The Polkit prompt comes before the warm-up, so a refusal costs nothing.
    if arms
        .iter()
        .any(|(_, arm)| matches!(arm, Arm::Scheduler(..)))
    {
        session.switcher = Some(Switcher::start()?);
    }
    game.warm_up()?;
    for round in 1..=rounds {
        for (name, arm) in super::rotated(&arms, round) {
            session.apply(arm)?;
            game.measure(
                &session.machine,
                &super::run_directory(&out, name, round),
                &format!("{name:<10} run {round}"),
            )
            .with_context(|| {
                format!(
                    "session INCOMPLETE, stopped at {name} run {round}; results so far: {}",
                    out.display()
                )
            })?;
        }
    }
    log(format_args!("session complete: {}", out.display()));
    Ok(())
}

/// What the arms change, put back when dropped.
struct Session {
    machine: Machine,
    switcher: Option<Switcher>,
    window_process: Option<libc::pid_t>,
    /// Whether Turbo was on, once an arm has switched it.
    turbo_before: Option<bool>,
}

impl Session {
    fn capture() -> Result<Self> {
        Ok(Self {
            machine: Machine::capture()?,
            switcher: None,
            window_process: processes("bigame-ui").first().copied(),
            turbo_before: None,
        })
    }

    /// The arm called `name`, refused here when this machine cannot run it.
    fn arm(&self, name: &str) -> Result<Arm> {
        let arm = Arm::named(name).with_context(|| format!("unknown arm '{name}'"))?;
        match arm {
            Arm::Machine(Settings { dpm: "high", .. }) => self.machine.ensure_dpm()?,
            Arm::WindowFrozen(true) => {
                self.window_process.context("no bigame-ui is running")?;
            }
            Arm::FrameGeneration(_) => {
                frame_generation_process()?;
            }
            Arm::Turbo(_) => {
                turbo_program()?;
            }
            _ => {}
        }
        Ok(arm)
    }

    fn apply(&mut self, arm: &Arm) -> Result<()> {
        match *arm {
            Arm::Machine(settings) => self.machine.apply(settings),
            Arm::WindowFrozen(frozen) => {
                self.machine.apply(machine::PERFORMANCE);
                if let Some(pid) = self.window_process {
                    signal(pid, if frozen { libc::SIGSTOP } else { libc::SIGCONT });
                }
            }
            Arm::Turbo(on) => {
                if self.turbo_before.is_none() {
                    let falcond = bigame_core::turbo::read_backend();
                    self.turbo_before = Some(falcond.is_some_and(|unit| unit.is_active()));
                }
                switch_turbo(on)?;
                if on {
                    // falcond looks at running processes again every 9 s.
                    interrupt::pause(Duration::from_secs(12))?;
                }
            }
            Arm::FrameGeneration(multiplier) => {
                self.machine.apply(machine::PERFORMANCE);
                fg::write_profile(
                    &frame_generation_process()?,
                    multiplier,
                    100,
                    false,
                    false,
                    1,
                )
                .context("lsfg-vk entry not written")?;
            }
            Arm::Scheduler(scheduler, mode) => {
                self.machine.apply(machine::PERFORMANCE);
                self.switcher
                    .as_mut()
                    .context("the scheduler switcher is not running")?
                    .switch(scheduler, mode)?;
            }
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.switcher = None;
        if let Some(pid) = self.window_process {
            signal(pid, libc::SIGCONT);
        }
        self.machine.restore();
        if let Some(on) = self.turbo_before {
            match switch_turbo(on) {
                Ok(()) => log(format_args!("Turbo put back {}", on_off(on))),
                Err(error) => log(format_args!("Turbo was not put back: {error:#}")),
            }
        }
    }
}

fn frame_generation_process() -> Result<String> {
    variable("FG_PROCESS").context("set FG_PROCESS to the process name of the game")
}

fn turbo_program() -> Result<PathBuf> {
    variable("TURBO_BIN").map_or_else(|| super::example("turbo"), |path| Ok(path.into()))
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn switch_turbo(on: bool) -> Result<()> {
    let status = Command::new(turbo_program()?)
        .arg(on_off(on))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    ensure!(status.success(), "Turbo {} failed", on_off(on));
    Ok(())
}

/// The running game: its window, and the files it writes.
pub struct Game {
    windows: Windows,
    window: String,
    results: PathBuf,
    timeout: Duration,
}

impl Game {
    pub fn attach() -> Result<Self> {
        let results = results_directory()?;
        let on_x11 = Windows::Xdotool.find(WINDOW_NAME);
        let windows = if on_x11.is_some() {
            Windows::Xdotool
        } else if capabilities::which("kdotool").is_some() && key::available() {
            Windows::Kdotool
        } else {
            bail!(
                "neither xdotool (X11) nor kdotool with a writable /dev/uinput (KDE Wayland) \
                 finds {TITLE}"
            );
        };
        let window = on_x11
            .or_else(|| windows.find(WINDOW_NAME))
            .with_context(|| format!("{TITLE} is not running"))?;
        Ok(Self {
            windows,
            window,
            results,
            timeout: seconds("TIMEOUT_S", 600)?,
        })
    }

    /// Discards the pass that is running, or starts one to discard.
    pub fn warm_up(&self) -> Result<()> {
        let stops = stops(&self.results);
        if starts(&self.results) > stops {
            log("a pass is already running; it is the warm-up (discarded)");
        } else {
            log("warm-up run (discarded)");
            self.start_run().context("could not start the warm-up")?;
        }
        ensure!(self.wait_for_stop(stops)?, "the warm-up did not finish");
        Ok(())
    }

    /// Measures one run into `directory`. A run that ends without a result is
    /// logged and leaves the session going.
    ///
    /// # Errors
    /// The game would not start a run, or a signal ended the session.
    pub fn measure(&self, machine: &Machine, directory: &Path, label: &str) -> Result<()> {
        // Clocks, governor and temperature settle.
        interrupt::pause(seconds("SETTLE_S", 20)?)?;
        std::fs::create_dir_all(directory)?;
        std::fs::write(directory.join("state.txt"), machine.state())?;
        let since = SystemTime::now();
        let telemetry = Telemetry::start(&machine.gpu, &directory.join("gpu.csv"))?;
        let stops = stops(&self.results);
        self.start_run()?;
        self.log_presented_frames()?;
        let finished = self.wait_for_stop(stops)?;
        drop(telemetry);
        if !finished {
            log(format_args!("{label}: NO RESULT"));
            return Ok(());
        }
        copy_newer(&self.results, "txt", since, directory)?;
        if let Some(captures) = variable("MANGOHUD_CSV_DIR") {
            copy_newer(Path::new(&captures), "csv", since, directory)?;
        }
        match frame_times(directory)? {
            Some(file) => match native::read_crystal(&file) {
                Ok(run) => {
                    let average = run.reported_avg_fps;
                    let average = average.map_or_else(|| "?".to_owned(), |fps| format!("{fps:.1}"));
                    log(format_args!("{label}: Average FPS: {average}"));
                }
                Err(e) => log(format_args!("{label}: NO RESULT: {e:#}")),
            },
            None => log(format_args!("{label}: the game wrote no result files")),
        }
        Ok(())
    }

    /// Presses the rerun key until the game's log says a run started. A press
    /// can be lost: the game drops input for a moment when it regains focus,
    /// and a native dialog can hold the keyboard while X still reports the
    /// game as active. Loading takes up to about 20 s, so a press is repeated
    /// only after 45.
    fn start_run(&self) -> Result<()> {
        let before = starts(&self.results);
        for press in 1..=3 {
            self.press_rerun()?;
            if started_after(&self.results, before)? {
                return Ok(());
            }
            log(format_args!("the game did not start a run (press {press})"));
        }
        bail!("the game would not start a run")
    }

    /// Only while the game has focus, so the key never lands in whatever else
    /// the person is doing.
    fn press_rerun(&self) -> Result<()> {
        let mut told = false;
        let mut running = true;
        let focused = interrupt::until(self.timeout, Duration::from_secs(2), || {
            if self.windows.has_focus(&self.window) {
                return true;
            }
            // A game that has exited will never take focus again.
            running = self.windows.exists(&self.window);
            if running && !told {
                told = true;
                log(format_args!("waiting for {TITLE} to regain keyboard focus"));
            }
            !running
        })?;
        ensure!(running, "the game exited");
        ensure!(focused, "the game did not regain keyboard focus");
        match self.windows {
            Windows::Xdotool => Windows::hold(&[RERUN_KEY]),
            Windows::Kdotool => key::press(RERUN_KEY, Duration::from_millis(250)),
        }
    }

    fn wait_for_stop(&self, before: usize) -> Result<bool> {
        let mut running = true;
        let stopped = interrupt::until(self.timeout, Duration::from_secs(5), || {
            if stops(&self.results) > before {
                return true;
            }
            running = !processes(PROCESS).is_empty();
            !running
        })?;
        if !running {
            log("the game exited");
            return Ok(false);
        }
        // The files are written just after the log line.
        interrupt::pause(Duration::from_secs(3))?;
        Ok(stopped)
    }

    /// Presses `MangoHud`'s logging key once the run has started. `MangoHud`
    /// ends the log itself (`log_duration` in its configuration, together
    /// with `output_folder = MANGOHUD_CSV_DIR`).
    fn log_presented_frames(&self) -> Result<()> {
        if variable("MANGOHUD_CSV_DIR").is_none() {
            return Ok(());
        }
        // Past the scene's loading frames.
        interrupt::pause(seconds("MANGOHUD_LOG_DELAY_S", 8)?)?;
        if self.windows == Windows::Xdotool && self.windows.has_focus(&self.window) {
            return Windows::hold(&["Shift_L", "F2"]);
        }
        log("no focus under X11: MangoHud log not started");
        Ok(())
    }
}

/// Where the game writes its log and results, in the library that holds its
/// manifest: Steam leaves the old prefix behind when a game moves to another
/// library, and that one would be stale.
pub fn results_directory() -> Result<PathBuf> {
    bigame_core::games::steam_libraries(&paths::home_dir())
        .iter()
        .map(|library| library.join("steamapps"))
        .find(|apps| apps.join(format!("appmanifest_{APP_ID}.acf")).is_file())
        .map(|apps| {
            apps.join("compatdata")
                .join(APP_ID)
                .join("pfx/drive_c/users/steamuser/Documents")
                .join(TITLE)
        })
        .filter(|results| results.is_dir())
        .with_context(|| format!("{TITLE}'s Proton prefix was not found"))
}

/// Whether the game's log counts more started runs than `before` within 45 s.
pub fn started_after(results: &Path, before: usize) -> Result<bool> {
    interrupt::until(Duration::from_secs(45), Duration::from_secs(1), || {
        starts(results) > before
    })
}

pub fn starts(results: &Path) -> usize {
    logged(results, "[Benchmark] Benchmark started")
}

fn stops(results: &Path) -> usize {
    logged(results, "[Benchmark] Benchmark stopped")
}

fn logged(results: &Path, event: &str) -> usize {
    std::fs::read(results.join(format!("{TITLE}.log"))).map_or(0, |log| {
        String::from_utf8_lossy(&log).matches(event).count()
    })
}

/// Copies the `extension` files of `from` modified after `since`.
fn copy_newer(from: &Path, extension: &str, since: SystemTime, to: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == extension) && entry.metadata()?.modified()? > since
        {
            std::fs::copy(&path, to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

/// The game's own record of every frame, if this run left one.
fn frame_times(directory: &Path) -> io::Result<Option<PathBuf>> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.contains("_frametimes_") && name.ends_with(".txt") {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}
