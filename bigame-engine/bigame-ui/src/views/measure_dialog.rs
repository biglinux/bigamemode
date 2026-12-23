//! "Measure in this game": the honest answer to "does Turbo help here?".
//!
//! Never part of turning Turbo on: it starts the game several times and takes
//! minutes, and says so before it begins. Offered only for games that
//! Big Game Mode starts itself: a launcher hands the game to a process of its
//! own, whose runs could be neither ended nor told apart.

use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use bigame_core::benchmark::measure::{self, Arm, MeasureProgress, Measurement, MeasurementPlan};
use bigame_core::turbo_preset::Preset;

use crate::i18n::{error_text, i18n, tr};
use crate::widgets::number_row::NumberRow;

/// Seconds of frame times recorded per run.
const CAPTURE_SECONDS: u32 = 20;

/// Seconds a run takes besides the scene: closing the game, switching Turbo.
const OVERHEAD_SECONDS: u32 = 10;

/// What the worker sends back.
enum Event {
    Progress(MeasureProgress),
    Done(Box<anyhow::Result<Measurement>>),
}

/// Ask how to measure `title`, whose profile is kept under `process`, and do
/// it if the answer is yes.
pub fn present(parent: &impl IsA<gtk4::Widget>, title: &str, process: &str, command: &[String]) {
    // The frame times come from MangoHud's log: without it every run would
    // end, minutes later, with nothing.
    if bigame_core::capabilities::which("mangohud").is_none() {
        let dialog = adw::AlertDialog::new(
            Some(&i18n("MangoHud is not installed")),
            Some(&i18n(
                "Measure in this game reads each run's frame times from MangoHud's log. Install mangohud (and lib32-mangohud for 32-bit games), then measure again.",
            )),
        );
        dialog.add_response("close", &i18n("Close"));
        dialog.present(Some(parent));
        return;
    }

    let scene = NumberRow::new(&i18n("Seconds to reach the scene"), 30.0, (5.0, 300.0), 1.0);
    scene.set_subtitle(&i18n("From the start of the game until recording begins"));
    let runs = NumberRow::new(&i18n("Runs of each kind"), 4.0, (3.0, 11.0), 1.0);
    runs.set_subtitle(&i18n(
        "The first of each is discarded. More runs show smaller differences.",
    ));
    let rows = adw::PreferencesGroup::new();
    rows.add(&scene.row);
    rows.add(&runs.row);

    let dialog = adw::AlertDialog::new(Some(&i18n("Measure in %s?").replace("%s", title)), None);
    dialog.set_extra_child(Some(&rows));
    dialog.add_response("cancel", &i18n("Cancel"));
    dialog.add_response("measure", &i18n("Measure"));
    dialog.set_response_appearance("measure", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let plan = {
        let (command, process) = (command.to_vec(), process.to_owned());
        let (scene, runs) = (scene.clone(), runs.clone());
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "both rows are limited to small whole numbers"
        )]
        move || MeasurementPlan {
            command: command.clone(),
            process: process.clone(),
            duration_s: CAPTURE_SECONDS,
            runs_per_arm: runs.value() as usize,
            start_delay_s: scene.value() as u32,
        }
    };
    let explain = {
        let (dialog, plan, title) = (dialog.downgrade(), plan.clone(), title.to_owned());
        move || {
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_body(&explanation(&title, &plan()));
            }
        }
    };
    explain();
    for row in [&scene, &runs] {
        let explain = explain.clone();
        row.connect_changed(move |_| explain());
    }

    let anchor = parent.as_ref().clone();
    let title = title.to_owned();
    dialog.connect_response(Some("measure"), move |_, _| run(&anchor, &title, plan()));
    dialog.present(Some(parent));
}

/// What will happen, and for how long.
fn explanation(title: &str, plan: &MeasurementPlan) -> String {
    let starts = plan.order().count();
    let per_run = plan.start_delay_s + plan.duration_s + OVERHEAD_SECONDS;
    let minutes = (u64::from(per_run) * starts as u64).div_ceil(60);
    i18n(
        "%t starts %n times, by turns with Turbo off and with Turbo on, for about %m minutes. Each time, go to the same scene and play it the same way until the game closes.\n\nWhat you have not saved in the game is lost each time it closes. Afterwards Turbo is as it is now.",
    )
    .replace("%t", title)
    .replace("%n", &starts.to_string())
    .replace("%m", &minutes.to_string())
}

/// Neither Home nor the tray switches Turbo or its preset, or follows either,
/// while a measurement does.
struct TurboHeld {
    /// The actions that were there to use.
    actions: Vec<gio::SimpleAction>,
    _hold: crate::standing::Hold,
}

impl TurboHeld {
    fn hold() -> Self {
        let app = gio::Application::default().and_downcast::<gtk4::Application>();
        let actions: Vec<gio::SimpleAction> = ["turbo", "turbo-preset"]
            .into_iter()
            .filter_map(|name| app.as_ref()?.lookup_action(name)?.downcast().ok())
            .filter(gio::SimpleAction::is_enabled)
            .collect();
        for action in &actions {
            action.set_enabled(false);
        }
        Self {
            actions,
            _hold: crate::standing::Hold::new(),
        }
    }
}

impl Drop for TurboHeld {
    fn drop(&mut self) {
        for action in &self.actions {
            action.set_enabled(true);
        }
    }
}

/// Run the measurement, showing progress and then the result.
fn run(parent: &gtk4::Widget, title: &str, plan: MeasurementPlan) {
    // No cancel response: Turbo is put back only when the runs end or fail.
    let progress = adw::AlertDialog::new(Some(&i18n("Measuring…")), Some(&i18n("Starting")));
    progress.present(Some(parent));

    let (tx, rx) = mpsc::channel::<Event>();
    spawn_worker(tx, plan);
    // Quit waits for Turbo to be back: held until the answer comes.
    let held = (crate::app::Busy::hold(), TurboHeld::hold());

    let parent = parent.clone();
    let title = title.to_owned();
    glib::timeout_add_local(Duration::from_millis(250), move || {
        loop {
            match rx.try_recv() {
                Ok(Event::Progress(stage)) => progress.set_body(&describe(&stage)),
                Ok(Event::Done(result)) => {
                    let _ = &held;
                    progress.close();
                    match *result {
                        Ok(measurement) => show_result(&parent, &title, &measurement),
                        Err(e) => show_failure(&parent, &error_text(&e)),
                    }
                    return glib::ControlFlow::Break;
                }
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                // The worker ended without an answer (it panicked).
                Err(mpsc::TryRecvError::Disconnected) => {
                    progress.close();
                    show_failure(
                        &parent,
                        &i18n("The measurement stopped without an answer. Open Logs to see why."),
                    );
                    return glib::ControlFlow::Break;
                }
            }
        }
    });
}

fn spawn_worker(tx: mpsc::Sender<Event>, plan: MeasurementPlan) {
    let log_dir = bigame_core::paths::cache_home()
        .join("bigame-mode")
        .join("benchmark");
    let spawned = std::thread::Builder::new()
        .name("bigame-measure".into())
        .spawn(move || {
            let measured = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|runtime| {
                    runtime.block_on(measure::run(&plan, &log_dir, |stage| {
                        // The window may be gone; the runs still end in order.
                        let _ = tx.send(Event::Progress(stage));
                    }))
                });
            let _ = tx.send(Event::Done(Box::new(measured)));
        });
    if let Err(e) = spawned {
        tracing::error!("could not start the measurement thread: {e}");
    }
}

/// A stage, in words.
fn describe(progress: &MeasureProgress) -> String {
    match progress {
        MeasureProgress::Switching { to: Arm::Off } => i18n("Switching Turbo off…"),
        MeasureProgress::Switching { to: Arm::On } => i18n("Switching Turbo on…"),
        MeasureProgress::Running {
            arm,
            position,
            total,
            warmup,
        } => {
            let which = match arm {
                Arm::Off => i18n("Turbo off"),
                Arm::On => i18n("Turbo on"),
            };
            let text = if *warmup {
                i18n("Run %r of %t — %w (warm-up, discarded)")
            } else {
                i18n("Run %r of %t — %w")
            };
            text.replace("%r", &position.to_string())
                .replace("%t", &total.to_string())
                .replace("%w", &which)
        }
        MeasureProgress::PuttingBack => i18n("Putting Turbo back as it was"),
    }
}

/// The short answer: whether Turbo is worth keeping on in this game.
fn conclusion(preset: Preset, verdict: measure::Verdict) -> String {
    use measure::Verdict::{Better, Same, Unclear, Worse};
    match (preset, verdict) {
        (_, Unclear) => i18n(
            "The runs varied too much to say whether Turbo helps. Close other programs and measure again, with more runs.",
        ),
        (Preset::Quiet, Better) => {
            i18n("With Turbo in Quiet, the graphics card used less power. Worth keeping on.")
        }
        (Preset::Quiet, Worse | Same) => {
            i18n("Turbo in Quiet did not lower the power the graphics card uses in this game.")
        }
        (Preset::Pretty, Worse) => i18n(
            "The sharper picture of Turbo in Visual quality costs frames in this game. Keep it on if the picture is worth them.",
        ),
        (_, Worse) => i18n("The game ran worse with Turbo. Leave it off for this game."),
        (_, Better) => i18n("The game ran better with Turbo. Worth keeping on."),
        (_, Same) => i18n("Turbo made no measurable difference in this game."),
    }
}

fn show_result(parent: &gtk4::Widget, title: &str, measurement: &Measurement) {
    use measure::Verdict::{Better, Unclear, Worse};
    let verdict = measurement.verdict();
    let profile = measurement.profile.as_ref().map_or_else(
        || i18n("falcond did not confirm a profile for this game, so only the general settings were measured."),
        |name| i18n("With Turbo on, falcond applied the profile %s.").replace("%s", name),
    );
    let mut body = vec![conclusion(measurement.preset, verdict)];
    // Numbers that say nothing are not shown as if they did.
    if verdict != Unclear {
        let numbers: Vec<String> = measurement
            .outcomes
            .iter()
            .map(|outcome| tr(&outcome.describe_text()))
            .collect();
        body.push(numbers.join("\n"));
        body.push(i18n("Turbo off → Turbo on. A difference counts only when it is larger than the variation between runs of the same kind."));
    }
    body.push(profile);

    let dialog = adw::AlertDialog::new(
        Some(&i18n("Results for %t").replace("%t", title)),
        Some(&body.join("\n\n")),
    );
    dialog.add_response("close", &i18n("Close"));
    let offer = match (verdict, measurement.turbo_is_on) {
        (Better, false) => Some(i18n("Turn Turbo on")),
        (Worse, true) => Some(i18n("Turn Turbo off")),
        _ => None,
    };
    if let Some(label) = offer {
        dialog.add_response("switch", &label);
        dialog.set_response_appearance("switch", adw::ResponseAppearance::Suggested);
        dialog.connect_response(Some("switch"), |_, _| {
            if let Some(app) = gio::Application::default() {
                app.activate_action("turbo", None);
            }
        });
    }
    dialog.set_default_response(Some("close"));
    dialog.set_close_response("close");
    dialog.present(Some(parent));
}

fn show_failure(parent: &gtk4::Widget, why: &str) {
    let dialog = adw::AlertDialog::new(Some(&i18n("Measurement failed")), Some(why));
    dialog.add_response("close", &i18n("Close"));
    dialog.present(Some(parent));
}
