//! What Turbo does to one game: the game runs with Turbo off and with Turbo on,
//! by turns, and the frame times decide.
//!
//! It is never part of turning Turbo on: it starts the game several times and
//! takes minutes. The rules, each there because skipping it gives a confident
//! wrong answer:
//!
//! * the arms take turns, and take turns at going first (off-on, on-off), so a
//!   machine that warms up does not favour either;
//! * the first run of each arm is discarded: shader compilation and cold
//!   caches;
//! * a difference counts only above the spread of the runs themselves
//!   ([`benchmark::compare_arms`]);
//! * Turbo ends as it was found, on every path.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::benchmark::{self, FrameStats};
use crate::booster::report::Outcome;
use crate::error::UserError;
use crate::launcher::LaunchPlan;
use crate::standing::{AppliedProfile, Standing};
use crate::text::N_;
use crate::turbo::{self, State};
use crate::turbo_preset::Preset;

/// What to run, how long, and how many times.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeasurementPlan {
    /// The game and its arguments. It must keep rendering for `duration_s`.
    pub command: Vec<String>,
    /// The process its profile and launch settings are kept under.
    pub process: String,
    /// Seconds of frame times to record per run.
    pub duration_s: u32,
    /// Runs per arm, the discarded first one included.
    pub runs_per_arm: usize,
    /// Seconds from the start of the game to the scene that is recorded.
    pub start_delay_s: u32,
}

impl MeasurementPlan {
    /// Two counted runs per arm at least: one has no spread to judge against.
    fn is_usable(&self) -> bool {
        !self.command.is_empty() && self.duration_s >= 5 && self.runs_per_arm >= 3
    }

    /// Every run, in the order they are made: `(run, arm)`, runs from 1.
    pub fn order(&self) -> impl Iterator<Item = (usize, Arm)> + use<> {
        (1..=self.runs_per_arm).flat_map(|run| {
            let arms = if run.is_multiple_of(2) {
                [Arm::On, Arm::Off]
            } else {
                [Arm::Off, Arm::On]
            };
            arms.map(|arm| (run, arm))
        })
    }
}

/// Which side of the comparison a run belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    /// Turbo off.
    Off,
    /// Turbo on, with the preset chosen and the game's own profile.
    On,
}

/// Progress of a measurement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeasureProgress {
    /// Turbo is being turned on or off.
    Switching {
        /// The arm being switched to.
        to: Arm,
    },
    /// The game is starting.
    Running {
        /// Which arm.
        arm: Arm,
        /// Position among every run, from 1.
        position: usize,
        /// Runs in all.
        total: usize,
        /// Whether this run is discarded.
        warmup: bool,
    },
    /// The runs are done; Turbo is going back to how it was.
    PuttingBack,
}

/// A completed measurement.
#[derive(Debug, Clone)]
pub struct Measurement {
    /// The counted runs with Turbo off.
    pub off: Vec<FrameStats>,
    /// The counted runs with Turbo on.
    pub on: Vec<FrameStats>,
    /// The preset Turbo was turned on with.
    pub preset: Preset,
    /// The profile falcond had applied in the last run with Turbo on.
    pub profile: Option<String>,
    /// What may be said of each metric.
    pub outcomes: Vec<Outcome>,
    /// Whether Turbo was on before the measurement, and so is on after it.
    pub turbo_is_on: bool,
}

impl Measurement {
    /// Whether Turbo is worth keeping on for this game.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        verdict(self.preset, &self.outcomes)
    }
}

/// Whether Turbo did, in this game, what its preset is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// It did.
    Better,
    /// The opposite: the game ran worse, for nothing.
    Worse,
    /// No difference above the variation between runs.
    Same,
    /// The runs disagree, or what the preset is for could not be measured.
    Unclear,
}

/// Judge `outcomes` by what `preset` promises: Performance by the frames,
/// Quiet by the power the graphics card uses (its cap lowers the frames on
/// purpose), Visual quality by what the sharper picture costs in frames.
#[must_use]
pub fn verdict(preset: Preset, outcomes: &[Outcome]) -> Verdict {
    let judged = outcomes
        .iter()
        .filter(|o| (o.metric() == Some(benchmark::GPU_POWER)) == (preset == Preset::Quiet));
    let (mut better, mut worse, mut same, mut unclear) = (false, false, false, false);
    for outcome in judged {
        match outcome {
            Outcome::Improved { .. } => better = true,
            Outcome::Regressed { .. } => worse = true,
            Outcome::NoChange { .. } => same = true,
            Outcome::Inconclusive { .. } | Outcome::NotMeasured => unclear = true,
        }
    }
    match (better, worse) {
        (true, false) => Verdict::Better,
        (false, true) => Verdict::Worse,
        (false, false) if same && !unclear => Verdict::Same,
        _ => Verdict::Unclear,
    }
}

/// Start the game once under the settings in force: its frame times (`None`
/// when it rendered too few to say anything) and the profile falcond had
/// applied while it ran. `stop` ends the game early.
fn record_run(
    plan: &MeasurementPlan,
    log_dir: &Path,
    stop: &AtomicBool,
) -> Result<(Option<FrameStats>, Option<String>)> {
    std::fs::create_dir_all(log_dir)
        .with_context(|| format!("create log dir: {}", log_dir.display()))?;
    for entry in std::fs::read_dir(log_dir)?.flatten() {
        std::fs::remove_file(entry.path())
            .with_context(|| format!("remove {}", entry.path().display()))?;
    }

    let mut child = LaunchPlan::for_process(&plan.command, &plan.process)
        .context("empty game command")?
        .logging_to(log_dir, plan.duration_s, plan.start_delay_s)?
        .spawn()?;

    // MangoHud writes the log when its time is over: a few seconds more cover
    // the start of the game and the write.
    let start = std::time::Instant::now();
    let recorded = Duration::from_secs(u64::from(plan.duration_s) + u64::from(plan.start_delay_s));
    let budget = recorded + Duration::from_secs(10);
    let waited = (|| {
        while start.elapsed() < budget && !stop.load(Ordering::Relaxed) {
            if start.elapsed() > recorded && benchmark::newest_capture_in(log_dir)?.is_some() {
                break;
            }
            if child.try_wait().context("wait for the game")?.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        anyhow::Ok(())
    })();
    let profile = match Standing::read(crate::running::detect()).profile {
        AppliedProfile::Own { name, .. } => Some(name),
        AppliedProfile::GenericProton => Some("Proton".to_owned()),
        AppliedProfile::None | AppliedProfile::Other(_) => None,
    };
    crate::launcher::terminate(&mut child)?;
    waited?;
    std::thread::sleep(Duration::from_millis(500));

    let stats = match benchmark::newest_capture_in(log_dir)? {
        Some(capture) => benchmark::read_capture(&capture)?.stats(),
        None => None,
    };
    Ok((stats, profile))
}

/// Bring Turbo to `arm`, and check that it is there.
async fn switch(arm: Arm) -> Result<()> {
    let wanted = match arm {
        Arm::Off => State::Off,
        Arm::On => State::On,
    };
    if turbo::state().await? == wanted {
        return Ok(());
    }
    match arm {
        Arm::Off => turbo::turn_off(|_| {}).await?,
        Arm::On => turbo::turn_on(|_| {}).await?,
    };
    anyhow::ensure!(
        turbo::state().await? == wanted,
        UserError::plain(N_("Turbo could not be switched between two runs"))
    );
    Ok(())
}

/// Measure what Turbo does to the game of `plan`, and leave Turbo as it was.
/// `None` when `stop` was set meanwhile.
///
/// # Errors
/// Returns an error if the plan cannot give a comparison, or if Turbo or the
/// game could not be started.
pub async fn run(
    plan: &MeasurementPlan,
    log_dir: &Path,
    stop: &AtomicBool,
    progress: impl FnMut(MeasureProgress),
) -> Result<Option<Measurement>> {
    let turbo_was_on = turbo::state().await? == State::On;
    let mut profile = None;
    let Some(runs) = take_turns(
        plan,
        stop,
        if turbo_was_on { Arm::On } else { Arm::Off },
        switch,
        |arm| {
            let (stats, applied) = record_run(plan, log_dir, stop)?;
            if arm == Arm::On {
                profile = applied;
            }
            Ok(stats)
        },
        progress,
    )
    .await?
    else {
        tracing::info!(target: "turbo", game = %plan.process, "the measurement was stopped");
        return Ok(None);
    };

    let outcomes = benchmark::compare_arms(&runs.off, &runs.on);
    let measurement = Measurement {
        preset: crate::turbo_preset::chosen(),
        profile,
        outcomes,
        turbo_is_on: turbo_was_on,
        off: runs.off,
        on: runs.on,
    };
    tracing::info!(
        target: "turbo",
        game = %plan.process,
        runs = measurement.on.len(),
        preset = measurement.preset.id(),
        verdict = ?measurement.verdict(),
        "measured the game with Turbo off and on"
    );
    Ok(Some(measurement))
}

#[derive(Default)]
struct Runs {
    off: Vec<FrameStats>,
    on: Vec<FrameStats>,
}

/// Make every run of `plan`, then bring Turbo back to `before`, also after a
/// run that failed or once `stop` is set, which gives `None`.
async fn take_turns(
    plan: &MeasurementPlan,
    stop: &AtomicBool,
    before: Arm,
    switch: impl AsyncFn(Arm) -> Result<()>,
    mut record: impl FnMut(Arm) -> Result<Option<FrameStats>>,
    mut progress: impl FnMut(MeasureProgress),
) -> Result<Option<Runs>> {
    anyhow::ensure!(
        plan.is_usable(),
        UserError::plain(N_(
            "a measurement needs a game to start, at least 5 seconds of it, and at least 3 runs with Turbo off and with Turbo on"
        ))
    );
    let mut runs = Runs::default();
    let measured = async {
        for (position, (run, arm)) in plan.order().enumerate() {
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            progress(MeasureProgress::Switching { to: arm });
            switch(arm).await?;
            let warmup = run == 1;
            progress(MeasureProgress::Running {
                arm,
                position: position + 1,
                total: plan.runs_per_arm * 2,
                warmup,
            });
            let recorded = record(arm)?;
            if stop.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let stats = recorded.context(UserError::plain(N_(
                "The game rendered too few frames to measure: it may have closed, or not started through MangoHud. Install mangohud (and lib32-mangohud for a 32-bit game) or give the game more seconds to reach the scene, then measure again.",
            )))?;
            if !warmup {
                match arm {
                    Arm::Off => runs.off.push(stats),
                    Arm::On => runs.on.push(stats),
                }
            }
        }
        anyhow::Ok(true)
    }
    .await;

    progress(MeasureProgress::PuttingBack);
    let put_back = switch(before).await;
    let complete = measured?;
    put_back?;
    Ok(complete.then_some(runs))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn plan() -> MeasurementPlan {
        MeasurementPlan {
            command: vec!["game".into()],
            process: "game".into(),
            duration_s: 20,
            runs_per_arm: 3,
            start_delay_s: 14,
        }
    }

    fn stats(low: f64) -> FrameStats {
        FrameStats {
            frames: 1000,
            duration_s: 10.0,
            avg_fps: low * 1.5,
            mean_ms: 1000.0 / low,
            median_ms: 1000.0 / low,
            p95_ms: 1000.0 / low,
            p99_ms: 1000.0 / low,
            low_1_fps: low,
            low_0_1_fps: Some(low * 0.9),
            stutters: 0,
            gpu_power_w: Some(low),
        }
    }

    /// Run [`take_turns`] with a Turbo that starts `before`; `fail_at` makes
    /// that recording fail, `stop_at` asks to stop during that one. Returns
    /// the result, every recorded run's arm and Turbo's state at the end.
    async fn turns(
        plan: &MeasurementPlan,
        before: Arm,
        fail_at: Option<usize>,
        stop_at: Option<usize>,
    ) -> (Result<Option<Runs>>, Vec<Arm>, Arm) {
        let stop = AtomicBool::new(false);
        let turbo = RefCell::new(before);
        let mut recorded = Vec::new();
        let result = take_turns(
            plan,
            &stop,
            before,
            async |arm| {
                *turbo.borrow_mut() = arm;
                Ok(())
            },
            |arm| {
                assert_eq!(*turbo.borrow(), arm, "a run under the other arm's settings");
                recorded.push(arm);
                stop.store(Some(recorded.len()) == stop_at, Ordering::Relaxed);
                Ok((Some(recorded.len()) != fail_at).then(|| stats(60.0)))
            },
            |_| {},
        )
        .await;
        (result, recorded, turbo.into_inner())
    }

    #[tokio::test]
    async fn the_arms_take_turns_and_the_first_runs_are_discarded() {
        use Arm::{Off, On};
        let (runs, recorded, _) = turns(&plan(), Off, None, None).await;
        let runs = runs.unwrap().unwrap();
        assert_eq!(recorded, [Off, On, On, Off, Off, On]);
        assert_eq!((runs.off.len(), runs.on.len()), (2, 2));
    }

    /// Guards: recovery: Turbo is left as it was found, after a failed run too.
    #[tokio::test]
    async fn turbo_ends_as_it_was() {
        for before in [Arm::Off, Arm::On] {
            for fail_at in [None, Some(1), Some(2), Some(5)] {
                let (result, _, after) = turns(&plan(), before, fail_at, None).await;
                assert_eq!(result.is_err(), fail_at.is_some());
                assert_eq!(after, before, "failing at {fail_at:?}");
            }
            for stop_at in [1, 3] {
                // A run stopped halfway has no frame times either.
                for fail_at in [None, Some(stop_at)] {
                    let (result, recorded, after) =
                        turns(&plan(), before, fail_at, Some(stop_at)).await;
                    assert!(result.unwrap().is_none());
                    assert_eq!(recorded.len(), stop_at);
                    assert_eq!(after, before, "stopped at {stop_at}");
                }
            }
        }
    }

    #[tokio::test]
    async fn an_unusable_plan_starts_nothing() {
        for bad in [
            MeasurementPlan {
                command: Vec::new(),
                ..plan()
            },
            MeasurementPlan {
                duration_s: 2,
                ..plan()
            },
            MeasurementPlan {
                runs_per_arm: 2,
                ..plan()
            },
        ] {
            let (result, recorded, _) = turns(&bad, Arm::Off, None, None).await;
            assert!(result.is_err() && recorded.is_empty(), "{bad:?}");
        }
    }

    #[test]
    fn a_preset_is_judged_by_what_it_is_for() {
        let slow = [stats(40.0), stats(40.4), stats(39.8)];
        let fast = [stats(50.0), stats(50.3), stats(49.9)];
        let wild = [stats(30.0), stats(70.0), stats(50.0)];
        let judge = |preset, off: &[FrameStats], on: &[FrameStats]| {
            verdict(preset, &benchmark::compare_arms(off, on))
        };
        // `stats` uses as many watts as frames: more of one is more of both.
        assert_eq!(judge(Preset::Fastest, &slow, &fast), Verdict::Better);
        assert_eq!(judge(Preset::Fastest, &fast, &slow), Verdict::Worse);
        assert_eq!(judge(Preset::Quiet, &fast, &slow), Verdict::Better);
        assert_eq!(judge(Preset::Quiet, &slow, &fast), Verdict::Worse);
        assert_eq!(judge(Preset::Pretty, &fast, &slow), Verdict::Worse);
        for preset in crate::turbo_preset::ALL {
            assert_eq!(judge(preset, &slow, &slow), Verdict::Same);
            assert_eq!(judge(preset, &slow, &wild), Verdict::Unclear);
        }
        // No power sensor: nothing can be said of Quiet.
        let blind = |runs: &[FrameStats]| {
            let mut runs = runs.to_vec();
            runs[0].gpu_power_w = None;
            runs
        };
        assert_eq!(
            judge(Preset::Quiet, &blind(&fast), &blind(&slow)),
            Verdict::Unclear
        );
    }
}
