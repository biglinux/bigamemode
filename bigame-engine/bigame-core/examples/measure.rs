//! Measure what Turbo does to a program, as *Measure in this game* does:
//! Turbo is switched off and on between the runs, and left as it was.
//!
//! Usage: `measure <log-dir> <seconds> <runs-per-arm> <start-delay> <process> -- <command> [args…]`
use std::sync::atomic::AtomicBool;

use anyhow::Context as _;
use bigame_core::benchmark::measure::{self, MeasurementPlan};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [
        log_dir,
        seconds,
        runs,
        delay,
        process,
        separator,
        command @ ..,
    ] = args.as_slice()
    else {
        anyhow::bail!(
            "usage: measure <log-dir> <seconds> <runs-per-arm> <start-delay> <process> -- <command>"
        );
    };
    anyhow::ensure!(separator == "--", "the command goes after --");
    let plan = MeasurementPlan {
        command: command.to_vec(),
        process: process.clone(),
        duration_s: seconds.parse()?,
        runs_per_arm: runs.parse()?,
        start_delay_s: delay.parse()?,
    };
    let measured = measure::run(&plan, log_dir.as_ref(), &AtomicBool::new(false), |stage| {
        println!("{stage:?}");
    })
    .await?
    .context("stopped")?;

    for (arm, runs) in [("off", &measured.off), ("on", &measured.on)] {
        for run in runs {
            println!(
                "turbo {arm:<3} {:>6} frames  avg {:>7.1} fps  1% low {:>7.1} fps  p95 {:>6.2} ms  p99 {:>6.2} ms  {:?} W",
                run.frames, run.avg_fps, run.low_1_fps, run.p95_ms, run.p99_ms, run.gpu_power_w
            );
        }
    }
    for outcome in &measured.outcomes {
        println!("{}", outcome.describe_text().english());
    }
    println!(
        "preset {} | profile {:?} | {:?}",
        measured.preset.id(),
        measured.profile,
        measured.verdict()
    );
    Ok(())
}
