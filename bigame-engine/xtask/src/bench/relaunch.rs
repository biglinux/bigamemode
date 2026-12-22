//! One launch per run, for arms that need the game closed to change: its
//! files (`OptiScaler` in or out), its graphics API, frame generation.
//!
//! The game is closed, the arm is applied, the game starts through
//! Steam, its benchmark is opened from the main menu (Options, Video and
//! graphics, `[R]`), that pass warms up and the next one is measured.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use bigame_core::capabilities;

use super::game::{self, Game};
use super::machine::Machine;
use super::sottr_arms::Arm;
use super::windows::Windows;
use super::{interrupt, key, log, processes, seconds, signal};

const SECOND: Duration = Duration::from_secs(1);

/// `bench relaunch ARM…`.
pub fn run(arms: &[&str]) -> Result<()> {
    ensure!(!arms.is_empty(), "name the arms");
    let arms = arms
        .iter()
        .map(|name| Ok((*name, Arm::named(name)?)))
        .collect::<Result<Vec<_>>>()?;
    for program in ["steam", "kdotool"] {
        ensure!(capabilities::which(program).is_some(), "needs {program}");
    }
    ensure!(key::available(), "needs a writable /dev/uinput");
    let rounds = super::setting("RUNS", 2)?;
    let results = game::results_directory()?;
    let out = super::session_directory("sottr")?;
    log(format_args!(
        "arms: {}    runs: {rounds}    output: {}",
        arms.iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(" "),
        out.display()
    ));

    let _closed_at_the_end = CloseGame;
    for round in 1..=rounds {
        for (name, arm) in super::rotated(&arms, round) {
            log(format_args!("round {round}: {name}"));
            if close_game() {
                // Steam takes a moment to see the game gone; a launch before
                // that is refused as "already running".
                interrupt::pause(15 * SECOND)?;
            }
            arm.apply()
                .with_context(|| format!("arm {name} could not be applied"))?;
            open_benchmark(&results)
                .with_context(|| format!("could not reach the benchmark for {name}"))?;
            let directory = super::run_directory(&out, name, round);
            let game = Game::attach()?;
            game.warm_up()?;
            game.measure(
                &Machine::capture()?,
                &directory,
                &format!("round {round}: {name}"),
            )
            .with_context(|| format!("the measured pass of {name} failed"))?;
        }
    }
    log(format_args!("session complete: {}", out.display()));
    Ok(())
}

struct CloseGame;

impl Drop for CloseGame {
    fn drop(&mut self) {
        close_game();
    }
}

/// Ends the game, by force after a minute, and says whether it was running.
/// Also called once a signal has ended the session, so it does not wait
/// through [`interrupt`].
fn close_game() -> bool {
    let running = || processes(game::PROCESS);
    if running().is_empty() {
        return false;
    }
    for (request, patience) in [(libc::SIGTERM, 60 * SECOND), (libc::SIGKILL, 5 * SECOND)] {
        for pid in running() {
            signal(pid, request);
        }
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline {
            if running().is_empty() {
                return true;
            }
            std::thread::sleep(SECOND);
        }
    }
    true
}

/// Launches the game, passes its launcher and starts the first pass.
fn open_benchmark(results: &Path) -> Result<()> {
    // Waited for on a thread: Steam started by this command stays running.
    std::thread::spawn(|| {
        Command::new("steam")
            .args(["-applaunch", game::APP_ID])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    });
    let launcher = appearing(game::WINDOW_NAME)?.context("the launcher did not appear")?;
    interrupt::pause(4 * SECOND)?;
    ensure!(
        Windows::Kdotool.activate(&launcher)?,
        "the launcher did not take the focus"
    );
    press(&["enter"])?;
    // The game's own window is titled with its build ("v1.0 build …").
    let window =
        appearing(&format!("{} v", game::WINDOW_NAME))?.context("the game did not start")?;
    // Splash screens, then the main menu, "Continue" selected.
    interrupt::pause(seconds("MENU_WAIT_S", 60)?)?;

    let before = game::starts(results);
    for attempt in 1..=3 {
        if !Windows::Kdotool.activate(&window)? {
            log(format_args!("the game has no focus (try {attempt})"));
            interrupt::pause(5 * SECOND)?;
            continue;
        }
        press(&["down", "down", "down", "down", "enter"])?; // Options
        interrupt::pause(3 * SECOND)?;
        press(&["down", "down", "down", "enter"])?; // Video and graphics
        interrupt::pause(4 * SECOND)?;
        key::press("r", Duration::from_millis(250))?; // benchmark
        if game::started_after(results, before)? {
            return Ok(());
        }
        log(format_args!(
            "the benchmark did not start (try {attempt}); back to the main menu"
        ));
        press(&["esc"])?;
        interrupt::pause(2 * SECOND)?;
        press(&["esc"])?;
        interrupt::pause(3 * SECOND)?;
    }
    bail!("the benchmark did not start")
}

fn press(keys: &[&str]) -> Result<()> {
    keys.iter()
        .try_for_each(|name| key::press(name, Duration::from_millis(150)))
}

/// The window called `name`, once there is one, within three minutes.
fn appearing(name: &str) -> Result<Option<String>> {
    let mut window = None;
    interrupt::until(180 * SECOND, 2 * SECOND, || {
        window = Windows::Kdotool.find(name);
        window.is_some()
    })?;
    Ok(window)
}
