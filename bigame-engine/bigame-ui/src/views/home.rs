//! The Home screen.
//!
//! One decision drives this view: a beginner should be able to open the
//! application, press one thing, and go and play. Turbo is that one thing —
//! the master switch. Off, Big Game Mode does not intervene in games; on, it
//! detects them and optimizes them.
//!
//! Two cards side by side. **Turbo**: the disc, the three presets under it
//! with what the chosen one does, and Back to normal. **Now**: the game
//! being played — its cover, name, launcher, how long it has run, what
//! `ProtonDB` and the anti-cheat list say of it, and what it really got (one
//! coloured flag per feature: active, configured but not seen, off,
//! unavailable) with what can be done next; with no game, what Turbo is
//! doing and where to start one. The full Turbo report is one button away,
//! in Records. In advanced mode, three live readings follow.
//!
//! Transitions run on a worker thread with its own Tokio runtime and report
//! back through a channel the GTK main loop drains, so D-Bus round trips and
//! Polkit prompts never stall the window.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;

use adw::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use bigame_core::hardware::Hardware;
use bigame_core::overview::{Snapshot, State as Fact};
use bigame_core::running::GameIdentity;
use bigame_core::standing::{AppliedProfile, Headline, Standing};
use bigame_core::turbo::{self, Report, Section, Step};

use bigame_core::turbo_preset;

use super::optimization;
use crate::i18n::{error_text, i18n, labelled, ni18n, tr};
use crate::widgets::booster_button::{self, BoosterButton, State};
use crate::widgets::launcher_notice::LauncherNotice;
use crate::widgets::layout;
use crate::widgets::sparkline::{self, SparkHandle};
use crate::widgets::status::Chip;
use crate::widgets::turbo_presets::{Mode, PresetPicker};

/// What the worker thread sends back to the UI.
enum Event {
    /// A stage began.
    Step(Step),
    /// The transition finished, and how Turbo stands afterwards.
    Done(Box<Report>, Box<Standing>),
    /// It could not start at all.
    Failed(String),
}

/// How Home hands the window a Turbo report, to keep in Records, and asks
/// it to open it there (`true`).
pub type ShowReport = Rc<dyn Fn(&Report, bool)>;

/// Turn Turbo off, or put back what an earlier Turbo off left; told how
/// Turbo stands at the end.
pub type TurnOff = Rc<dyn Fn(Ended)>;
type Ended = Box<dyn FnOnce(&State)>;

/// How often the live readings refresh with no game running.
const TILE_REFRESH: std::time::Duration = std::time::Duration::from_secs(2);

/// Refresh every this many ticks while a game runs: 10 s instead of 2 s.
/// The readings are for glancing at, and the game is what should get the CPU.
const IN_GAME_EVERY: u32 = 5;

/// Latency is a `ping` process: every this many ticks.
const PING_EVERY: u32 = 5;

/// Build the Home page.
///
/// `show_report` is how the page hands the window a Turbo report, to keep
/// in Records, and asks it to open it there (`true`), so navigation stays
/// the window's concern. Turbo and its preset are given to
/// `app` as the stateful actions `app.turbo` and `app.turbo-preset`: their
/// state is what this page shows, read from the systems that hold it, and
/// changing it runs what the Turbo button and the preset picker run. The
/// tray reads and changes Turbo through them, never beside them.
#[must_use]
#[expect(
    clippy::too_many_lines,
    clippy::needless_pass_by_value,
    reason = "the page, built top to bottom; its caller hands the callbacks over"
)]
pub fn build(
    app: &adw::Application,
    show_report: ShowReport,
    launcher_notice: Rc<LauncherNotice>,
) -> (gtk4::Widget, TurnOff) {
    let button = BoosterButton::new();
    let last_report: Rc<RefCell<Option<Report>>> = Rc::new(RefCell::new(Report::load_last()));

    // The machine, named once its hardware has been read.
    let machine = gtk4::Label::new(Some(&i18n("Checking your system…")));
    machine.add_css_class("dim-label");
    machine.add_css_class("caption");
    machine.set_wrap(true);
    machine.set_justify(gtk4::Justification::Center);

    // ── The card: Turbo's result, or the running game ───────────────────
    let card = InfoCard::new(Rc::clone(&last_report), Rc::clone(&show_report));

    let presets = PresetPicker::new();

    let tip = tip_banner();

    // ── The page: Turbo on the left, the game on the right ──────────────
    let page = layout::Page::new();
    let (left, right) = page.card_columns();
    // Each card takes the height of the one beside it.
    left.set_valign(gtk4::Align::Fill);
    let turbo_card = layout::panel(&i18n("Turbo"), "power-profile-performance-symbolic");
    turbo_card.add_css_class("home-turbo");
    turbo_card.set_vexpand(true);
    let disc = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
    disc.set_valign(gtk4::Align::Center);
    disc.set_vexpand(true);
    disc.append(button.widget());
    disc.append(button.caption());
    disc.append(&machine);
    turbo_card.append(&disc);
    // The presets, part of the same card: what Turbo is for, chosen where
    // it is switched on.
    turbo_card.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));
    turbo_card.append(presets.widget());
    // The one way out, for anyone: the window's Back to normal.
    let normal = gtk4::Button::builder()
        .label(i18n("Back to normal"))
        .tooltip_text(i18n(
            "Turbo off, the choice back to Performance, every setting as it started",
        ))
        .action_name("win.back-to-normal")
        .halign(gtk4::Align::Center)
        .css_classes(["pill"])
        .margin_bottom(4)
        .build();
    turbo_card.append(&normal);
    left.append(&turbo_card);
    right.set_valign(gtk4::Align::Fill);
    card.widget().set_vexpand(true);
    right.append(card.widget());

    // ── Live readings, for people who know what they read ───────────────
    let readings_title = page.section(&i18n("Live readings"));
    let cpu_tile = MiniTile::new(&i18n("CPU"), "bigame-cpu-symbolic");
    let gpu_tile = MiniTile::new(&i18n("GPU"), "video-display-symbolic");
    let net_tile = MiniTile::new(&i18n("Network"), "network-transmit-receive-symbolic");
    let readings = layout::row_box();
    readings.append(cpu_tile.widget());
    readings.append(gpu_tile.widget());
    readings.append(net_tile.widget());
    page.stack_when_tiny(&readings);
    page.add(&readings);
    {
        let readings = readings.clone();
        crate::settings::follow_advanced(move |on| {
            readings.set_visible(on);
            readings_title.set_visible(on);
        });
    }

    let home_root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    home_root.append(&tip);
    page.widget().set_vexpand(true);
    home_root.append(page.widget());

    let turbo_on = Rc::new(Cell::new(false));
    // What the last switch from here did not manage, while it still explains
    // how Turbo stands.
    let attempt: Rc<RefCell<Option<Report>>> = Rc::new(RefCell::new(None));
    // A preset is being put in force while Turbo is on: Turbo and the
    // presets wait for it.
    let switching_preset = Rc::new(Cell::new(false));

    // ── Turbo and its preset, for the application (the tray) ────────────
    let turbo_action = gio::SimpleAction::new_stateful("turbo", None, &false.to_variant());
    turbo_action.set_enabled(false);
    let preset_action = gio::SimpleAction::new_stateful(
        "turbo-preset",
        Some(glib::VariantTy::STRING),
        &presets.shown().id().to_variant(),
    );
    preset_action.set_enabled(false);
    app.add_action(&turbo_action);
    app.add_action(&preset_action);
    // What the page shows, handed to the actions: called whenever it changes.
    let publish: Rc<dyn Fn()> = {
        let (button, presets, switching) = (
            Rc::clone(&button),
            Rc::clone(&presets),
            Rc::clone(&switching_preset),
        );
        let (turbo_action, preset_action) = (turbo_action.clone(), preset_action.clone());
        Rc::new(move || {
            let state = button.state();
            turbo_action.set_state(&state.is_on().to_variant());
            turbo_action.set_enabled(
                state.is_interactive() && !switching.get() && !crate::standing::held(),
            );
            preset_action.set_state(&presets.shown().id().to_variant());
            preset_action.set_enabled(presets.is_open());
        })
    };
    // Nothing here switches Turbo while a measurement does.
    {
        let (button, presets, publish) =
            (Rc::clone(&button), Rc::clone(&presets), Rc::clone(&publish));
        crate::standing::connect_held(move |held| {
            let state = button.state();
            button
                .widget()
                .set_sensitive(!held && state.is_interactive());
            presets.set_mode(if held { Mode::Locked } else { mode_in(&state) });
            publish();
        });
    }

    // With Turbo off a pick is for when it is switched on; with Turbo on it
    // changes the preset in force. Nothing is picked while either switches.
    {
        let (presets, switching, publish) = (
            Rc::clone(&presets),
            Rc::clone(&switching_preset),
            Rc::clone(&publish),
        );
        button.connect_state_changed(move |state| {
            let mode = if switching.get() {
                Mode::Locked
            } else {
                mode_in(state)
            };
            if mode == Mode::Live {
                // The one in force is the one shown.
                presets.show(turbo_preset::active());
            }
            presets.set_mode(mode);
            publish();
        });
    }
    {
        let presets_weak = Rc::downgrade(&presets);
        let (button, switching, publish, card, notice) = (
            Rc::clone(&button),
            Rc::clone(&switching_preset),
            Rc::clone(&publish),
            card.clone(),
            Rc::clone(&launcher_notice),
        );
        presets.connect_picked(move |preset| {
            let Some(presets) = presets_weak.upgrade() else {
                return;
            };
            if !button.state().is_on() {
                if let Err(e) = turbo_preset::set_chosen(preset) {
                    crate::widgets::toast::error(
                        presets.widget(),
                        &i18n("The preset could not be changed"),
                        &error_text(&e),
                    );
                }
                publish();
                return;
            }
            // Turbo is on: the session's environment changes, off the main
            // thread, and nothing else switches meanwhile.
            switching.set(true);
            presets.set_mode(Mode::Locked);
            button.widget().set_sensitive(false);
            publish();
            let (button, switching, publish, card, notice) = (
                Rc::clone(&button),
                Rc::clone(&switching),
                Rc::clone(&publish),
                card.clone(),
                Rc::clone(&notice),
            );
            // Quit waits for the session's environment to be in one state.
            let busy = crate::app::Busy::hold();
            glib::spawn_future_local(async move {
                let result = gio::spawn_blocking(move || turbo_preset::switch(preset)).await;
                drop(busy);
                switching.set(false);
                let state = button.state();
                button.widget().set_sensitive(state.is_interactive());
                match result {
                    Ok(Ok(_)) => {
                        tracing::info!(target: "turbo", preset = preset.id(), "Turbo preset changed");
                        notice.check(true);
                    }
                    Ok(Err(e)) => crate::widgets::toast::error(
                        presets.widget(),
                        &i18n("The preset could not be changed"),
                        &error_text(&e),
                    ),
                    Err(_) => crate::widgets::toast::error(
                        presets.widget(),
                        &i18n("The preset could not be changed"),
                        &i18n("the worker thread stopped"),
                    ),
                }
                // What is in force, read back.
                presets.show(turbo_preset::active());
                presets.set_mode(mode_in(&state));
                card.show_again();
                card.refresh_preset();
                publish();
            });
        });
    }
    // The tray asks for a preset as a click on it would.
    {
        let presets = Rc::downgrade(&presets);
        preset_action.connect_change_state(move |_, value| {
            let Some(preset) = value
                .and_then(glib::Variant::str)
                .and_then(turbo_preset::Preset::from_id)
            else {
                return;
            };
            if let Some(presets) = presets.upgrade()
                && presets.is_open()
                && presets.shown() != preset
            {
                presets.select(preset);
            }
        });
    }

    // The button is deliberately NOT focused on start-up: a focused button is
    // the target of any activation the toolkit delivers, and this one changes
    // system state. It is one Tab away.
    button.set_state(&State::Reading);

    // ── Activation: the button, or `app.turbo` from the tray ────────────
    let start: Rc<dyn Fn(bool, Ended)> = {
        let button = Rc::clone(&button);
        let last = Rc::clone(&last_report);
        let show = Rc::clone(&show_report);
        let turbo_on = Rc::clone(&turbo_on);
        let attempt = Rc::clone(&attempt);
        let card = card.clone();
        let notice = Rc::clone(&launcher_notice);
        let switching = Rc::clone(&switching_preset);
        Rc::new(move |turning_off, ended| {
            if !button.state().is_interactive() || switching.get() || crate::standing::held() {
                ended(&button.state());
                return;
            }
            let working = if turning_off {
                State::Restoring
            } else {
                State::Working {
                    step: i18n("Reading hardware and tools"),
                }
            };
            button.set_state(&working);
            booster_button::set_pulse(button.widget(), false);

            let (tx, rx) = mpsc::channel::<Event>();
            spawn_worker(tx, turning_off);
            // Quit waits for the transition: half of Turbo on (or off) is a
            // state no surface describes. Released when the result is in.
            let busy = std::cell::RefCell::new(Some(crate::app::Busy::hold()));
            let ended = Cell::new(Some(ended));

            let button = Rc::clone(&button);
            let last = Rc::clone(&last);
            let show = Rc::clone(&show);
            let turbo_on = Rc::clone(&turbo_on);
            let attempt = Rc::clone(&attempt);
            let card = card.clone();
            let notice = Rc::clone(&notice);
            glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
                let end = || {
                    if let Some(ended) = ended.take() {
                        ended(&button.state());
                    }
                };
                loop {
                    let event = match rx.try_recv() {
                        Ok(event) => event,
                        Err(mpsc::TryRecvError::Empty) => break,
                        // The worker ended without an answer (it panicked):
                        // say so rather than stay on "working" for ever.
                        Err(mpsc::TryRecvError::Disconnected) => {
                            busy.borrow_mut().take();
                            button.set_state(&State::Error {
                                detail: i18n(
                                    "The change stopped without an answer. Open Logs to see why.",
                                ),
                            });
                            end();
                            return glib::ControlFlow::Break;
                        }
                    };
                    match event {
                        Event::Step(step) => {
                            if !turning_off {
                                button.set_state(&State::Working {
                                    step: step_text(&step),
                                });
                                button.set_progress(step_progress(&step));
                            }
                        }
                        Event::Done(report, standing) => {
                            busy.borrow_mut().take();
                            let report = *report;
                            turbo_on.set(standing.on);
                            button.set_state(&shown(&standing, Some(&report)));
                            booster_button::set_pulse(button.widget(), !standing.on);
                            attempt.replace(Some(report.clone()));
                            // The session's environment changed: a launcher
                            // opened before keeps the old one.
                            notice.check(true);
                            *last.borrow_mut() = Some(report);
                            card.show(&standing);
                            card.refresh_preset();
                            crate::game_watch::check();
                            crate::standing::refresh();
                            // Kept in Records. Home stays: what went wrong
                            // and the way to try again are here.
                            if let Some(r) = last.borrow().as_ref() {
                                show(r, false);
                            }
                            end();
                            return glib::ControlFlow::Break;
                        }
                        Event::Failed(detail) => {
                            busy.borrow_mut().take();
                            button.set_state(&State::Error { detail });
                            end();
                            return glib::ControlFlow::Break;
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
        })
    };
    // On switches off, off switches on, and what a Turbo off left is
    // restored again. After an error, what a failed start
    // may have left (falcond enabled, a preset, Booster changes) is switched
    // off first: an error must never be a state nothing can leave.
    let toggle: Rc<dyn Fn()> = {
        let button = Rc::clone(&button);
        let switching = Rc::clone(&switching_preset);
        let start = Rc::clone(&start);
        Rc::new(move || {
            let state = button.state();
            if !state.is_interactive() || switching.get() {
                return;
            }
            if !matches!(state, State::Error { .. }) {
                start(
                    state.is_on() || matches!(state, State::NotRestored { .. }),
                    Box::new(|_| {}),
                );
                return;
            }
            let start = Rc::clone(&start);
            glib::spawn_future_local(async move {
                let left = gio::spawn_blocking(turbo::something_left_blocking)
                    .await
                    .unwrap_or(true);
                start(left, Box::new(|_| {}));
            });
        })
    };
    let turn_off: TurnOff = {
        let button = Rc::clone(&button);
        Rc::new(move |ended| {
            let (state, start) = (button.state(), Rc::clone(&start));
            glib::spawn_future_local(async move {
                let left = state.is_on()
                    || gio::spawn_blocking(turbo::something_left_blocking)
                        .await
                        .unwrap_or(true);
                if left {
                    start(true, ended);
                } else {
                    ended(&State::Off);
                }
            });
        })
    };
    {
        let toggle = Rc::clone(&toggle);
        button.connect_activated(move || toggle());
    }
    {
        let button = Rc::clone(&button);
        turbo_action.connect_change_state(move |_, value| {
            // A request, not the result: the state follows once Turbo has
            // really switched.
            if let Some(wanted) = value.and_then(bool::from_variant)
                && wanted != button.state().is_on()
            {
                toggle();
            }
        });
    }

    // ── Every reading of how Turbo stands ───────────────────────────────
    // The first one, a game starting or ending, falcond applying a profile,
    // and Turbo changed elsewhere (the command-line tool, systemctl, another
    // session): Home follows what the system says, not what it last did.
    {
        let button = Rc::clone(&button);
        let turbo_on = Rc::clone(&turbo_on);
        let last = Rc::clone(&last_report);
        let card = card.clone();
        let notice = Rc::clone(&launcher_notice);
        let switching = Rc::clone(&switching_preset);
        let root = home_root.clone();
        let show = Rc::clone(&show_report);
        let (known, resynced) = (Cell::new(false), Rc::new(Cell::new(false)));
        crate::standing::subscribe(move |standing| {
            // A switch from here answers for itself when it ends.
            if switching.get() || (known.get() && !button.state().is_interactive()) {
                return;
            }
            let headline = standing.headline();
            // Between two states, or unreadable: what is shown stays, since
            // neither is Turbo going off.
            let settled = !matches!(headline, Headline::Changing | Headline::TurboUnreadable);
            if known.get() && !settled {
                return;
            }
            let first = !known.replace(true);
            let on = standing.on;
            let switched = !first && on != turbo_on.get();
            turbo_on.set(on);
            if switched {
                attempt.take();
                // falcond stopped without Big Game Mode (systemctl, a crash,
                // Settings → Hand back): what Turbo laid over the session and
                // the machine goes too, as Turbo off does.
                if !on {
                    tidy_up(&root, &card);
                }
                if let Some(report) = Report::load_last()
                    && last.borrow().as_ref().map(|r| r.at) != Some(report.at)
                {
                    show(&report, false);
                    last.replace(Some(report));
                }
                notice.check(false);
            }
            if settled && !resynced.replace(true) {
                resync_preset(on, &resynced, &card, &notice);
            }
            let state = shown(standing, attempt.borrow().as_ref());
            if button.state() != state {
                button.set_state(&state);
                booster_button::set_pulse(button.widget(), !on);
            }
            card.show(standing);
            // A launcher opened again, or closed, by hand leaves the notice.
            if root.is_mapped() {
                notice.recheck();
                card.refresh_preset();
            }
        });
    }
    // The preset's flag, read again when the page is shown: the unit
    // readings refresh it only while the page is on screen.
    {
        let card = card.clone();
        home_root.connect_map(move |_| card.refresh_preset());
    }

    // ── Live readings ───────────────────────────────────────────────────
    {
        let root = home_root.clone();
        // Read once, off the main thread: the CPU model and the GPUs do not
        // change while the application runs, and naming the GPUs reads the
        // PCI database. Until then (and if it fails) the tiles still run.
        let hw: Rc<RefCell<Option<std::sync::Arc<Hardware>>>> = Rc::new(RefCell::new(None));
        {
            let hw = Rc::clone(&hw);
            glib::spawn_future_local(async move {
                let Ok(read) = gio::spawn_blocking(|| {
                    let hw = Hardware::detect();
                    let line = machine_line(&hw);
                    (hw, line)
                })
                .await
                else {
                    machine.set_label(&i18n("Unknown CPU"));
                    return;
                };
                let (read, (line, tooltip)) = read;
                machine.set_label(&line);
                machine.set_tooltip_text(tooltip.as_deref());
                *hw.borrow_mut() = Some(std::sync::Arc::new(read));
            });
        }
        {
            let card = card.clone();
            home_root.connect_root_notify(move |page| {
                let card = card.clone();
                if let Some(window) = page.root().and_downcast::<gtk4::Window>() {
                    window.connect_is_active_notify(move |_| card.tick());
                }
            });
        }
        let tick = Cell::new(0u32);
        let gpu_busy = Rc::new(Cell::new(false));
        let refresh = Refresh {
            update: Box::new(move |n| {
                // Hidden in simple mode: nothing to read for them.
                if !readings.is_visible() {
                    card.tick();
                    return;
                }
                if let Some(khz) = crate::views::telemetry::read_cpu_khz() {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "a clock rate in kHz is far below 2^53"
                    )]
                    let ghz = khz as f64 / 1_000_000.0;
                    cpu_tile.set(&format!("{ghz:.1} GHz"), ghz);
                }
                // Off the main thread, as Details reads it: NVIDIA's reading
                // loads NVML on first use and makes several calls per tick.
                if let Some(hw) = hw.borrow().clone().filter(|_| !gpu_busy.replace(true)) {
                    let running = crate::game_watch::current().and_then(|g| g.render_card);
                    let (tile, busy) = (gpu_tile.clone(), Rc::clone(&gpu_busy));
                    glib::spawn_future_local(async move {
                        let reading =
                            gio::spawn_blocking(move || gpu_reading(&hw, running.as_deref())).await;
                        busy.set(false);
                        if let Ok(Some((text, value))) = reading {
                            tile.set(&text, value);
                        }
                    });
                }
                if n % PING_EVERY == 1 {
                    let net = net_tile.clone();
                    glib::spawn_future_local(async move {
                        let target = crate::settings::load().ping_target;
                        let ping = gio::spawn_blocking(move || {
                            crate::views::telemetry::read_ping_ms(&target)
                        })
                        .await;
                        if let Ok(Ok(Some(ms))) = ping {
                            net.set(&format!("{ms:.1} ms"), ms);
                        } else {
                            net.set(&net_fallback(), 0.0);
                        }
                    });
                }
                card.tick();
            }),
            root,
            tick,
        };
        // Once as soon as the page is shown, then on the timer -- otherwise
        // the tiles read "—" until the first tick, ten seconds into a game.
        let refresh = Rc::new(refresh);
        {
            let refresh = Rc::clone(&refresh);
            home_root.connect_map(move |_| {
                refresh.force();
            });
        }
        // Nothing to do while the window is hidden or on another page: the
        // loop waits for the page to be shown instead of waking to find out.
        glib::spawn_future_local(async move {
            loop {
                crate::views::details::in_view(&refresh.root).await;
                glib::timeout_future(TILE_REFRESH).await;
                refresh.tick();
            }
        });
    }

    (home_root.upcast(), turn_off)
}

/// What picking a preset does while the button shows `state`.
fn mode_in(state: &State) -> Mode {
    if !state.is_interactive() {
        Mode::Locked
    } else if state.is_on() {
        Mode::Live
    } else {
        Mode::Next
    }
}

/// One thing outside Big Game Mode that makes games smoother, in a line
/// anyone can act on: a game library on a hard disk, or adaptive sync off.
/// Read once, off the main thread, when the page is built; "OK" hides it
/// until the next start.
fn tip_banner() -> adw::Banner {
    let banner = adw::Banner::builder()
        .button_label(i18n("OK"))
        .revealed(false)
        .build();
    banner.connect_button_clicked(|b| b.set_revealed(false));
    let shown = banner.clone();
    glib::spawn_future_local(async move {
        let found = gio::spawn_blocking(|| {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
            let on_hard_disk = bigame_core::games::steam_libraries(&home)
                .iter()
                .any(|l| bigame_core::hardware::on_hard_disk(l) == Some(true));
            if on_hard_disk {
                return Some(Tip::HardDisk);
            }
            let primary = bigame_core::screen::primary()?;
            (primary.vrr == Some(bigame_core::screen::Vrr::Never)).then_some(Tip::AdaptiveSync)
        })
        .await
        .ok()
        .flatten();
        if let Some(tip) = found {
            shown.set_title(&match tip {
                Tip::HardDisk => i18n(
                    "Your games are on a slow hard disk. Moving them to an SSD in Steam's Storage settings makes them smoother.",
                ),
                Tip::AdaptiveSync => i18n(
                    "Adaptive sync (VRR) is off on your screen. Turning it on in the display settings makes games smoother.",
                ),
            });
            shown.set_revealed(true);
        }
    });
    banner
}

/// What [`tip_banner`] can say.
enum Tip {
    HardDisk,
    AdaptiveSync,
}

/// Take away the preset and the Booster's changes a Turbo switched off from
/// outside left in force, off the main thread.
fn tidy_up(anchor: &gtk4::Box, card: &InfoCard) {
    let (anchor, card) = (anchor.clone(), card.clone());
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(turbo::tidy_up_blocking).await;
        match result {
            Ok(Ok(())) => {
                tracing::info!(target: "turbo", "Turbo went off from outside; its preset and Booster changes were put back");
            }
            Ok(Err(e)) => crate::widgets::toast::error(
                &anchor,
                &i18n("Some settings could not be put back"),
                &error_text(&e),
            ),
            Err(_) => crate::widgets::toast::error(
                &anchor,
                &i18n("Some settings could not be put back"),
                &i18n("the worker thread stopped"),
            ),
        }
        card.refresh_preset();
        crate::standing::refresh();
    });
}

/// The live readings' refresh: forced when the page appears, then paced.
struct Refresh {
    /// Called with the tick number.
    update: Box<dyn Fn(u32)>,
    root: gtk4::Box,
    tick: Cell<u32>,
}

impl Refresh {
    fn force(&self) {
        (self.update)(1);
    }

    fn tick(&self) {
        // Hidden, or left behind a game, while the loop waited.
        if !crate::views::details::showing(&self.root) {
            return;
        }
        let n = self.tick.get().wrapping_add(1);
        self.tick.set(n);
        let playing = crate::game_watch::current().is_some();
        if !playing || n.is_multiple_of(IN_GAME_EVERY) {
            (self.update)(n);
        }
    }
}

/// A preset lives only in the running session: after a login it is set again
/// while Turbo is on, and dropped if Turbo is off. Then a launcher opened
/// before that is asked to reopen. `resynced` is cleared when falcond's
/// state could not be told, for the next reading to ask again.
fn resync_preset(
    on: bool,
    resynced: &Rc<Cell<bool>>,
    card: &InfoCard,
    notice: &Rc<LauncherNotice>,
) {
    let (resynced, card, notice) = (Rc::clone(resynced), card.clone(), Rc::clone(notice));
    glib::spawn_future_local(async move {
        match gio::spawn_blocking(turbo::resync_preset_blocking).await {
            Ok(Ok(done)) => resynced.set(done),
            Ok(Err(e)) => {
                tracing::warn!(error = %format!("{e:#}"), "could not bring the Turbo preset back");
            }
            Err(_) => {}
        }
        card.refresh_preset();
        if on {
            notice.check(false);
        }
    });
}

fn step_text(step: &Step) -> String {
    match step {
        Step::Detecting => i18n("Reading hardware and tools"),
        Step::SwitchingBackend => i18n("Starting per-game optimization"),
        Step::Booster(_) => i18n("Checking global settings"),
        Step::Restoring => i18n("Putting global settings back"),
    }
}

/// How far switching on has got at `step`, for the artwork.
fn step_progress(step: &Step) -> f64 {
    match step {
        Step::Detecting => 0.1,
        Step::SwitchingBackend => 0.5,
        Step::Booster(_) => 0.75,
        Step::Restoring => 0.0,
    }
}

/// What the button shows for how Turbo stands. `attempt`, the last switch
/// made from here, adds what the system cannot say by itself: what did not
/// take effect, and why Turbo did not come on.
fn shown(standing: &Standing, attempt: Option<&Report>) -> State {
    let detail = crate::standing::line(standing);
    let failed = attempt.map_or(0, |r| r.count(Section::Failed));
    let not_applied = |r: &Report| {
        r.items
            .iter()
            .find(|i| i.section == Section::Failed && i.kind == turbo::Kind::GameBackend)
            // What is wrong, when systemd said why ("falcond is not compatible
            // with this processor"); the report holds the rest.
            .and_then(|i| i.title.as_ref())
            .map_or_else(|| i18n("Per-game optimization could not be started"), tr)
    };
    match (standing.headline(), attempt) {
        (Headline::TurboUnreadable | Headline::FalcondFailed, _) => State::Error { detail },
        (Headline::RestorePending, _) => State::NotRestored { detail },
        (_, Some(r)) if !standing.on && r.turned_on => State::Error {
            detail: not_applied(r),
        },
        (_, Some(r)) if !standing.on && failed > 0 => State::NotRestored {
            detail: crate::standing::still_to_restore(&not_restored(r)),
        },
        _ if !standing.on => State::Off,
        (_, Some(r)) if !r.turned_on && failed > 0 => State::Partial {
            detail: still_on(r),
        },
        (Headline::Partial(_), _) => State::Partial { detail },
        (_, Some(r)) if r.turned_on && failed > 0 => State::Partial {
            detail: ni18n(
                "%n did not take effect — see details",
                "%n did not take effect — see details",
                failed,
            ),
        },
        _ => State::On { detail },
    }
}

/// Why Turbo is on after a Turbo off.
fn still_on(report: &Report) -> String {
    let why = report
        .items
        .iter()
        .find(|i| i.section == Section::Failed && i.kind == turbo::Kind::GameBackend)
        .map(|i| i.text.as_ref().map_or_else(|| i.detail.clone(), tr));
    match why {
        Some(why) => i18n("Turbo could not be turned off: %s").replace("%s", &why),
        None => i18n("Turbo could not be turned off"),
    }
}

/// What a Turbo off could not put back, by name.
fn not_restored(report: &Report) -> Vec<String> {
    report
        .items
        .iter()
        .filter(|i| i.section == Section::Failed)
        .map(|i| match (&i.title, &i.kind) {
            (Some(title), _) => tr(title),
            (None, turbo::Kind::Scheduler) => i18n("Scheduler"),
            (None, _) => i.owner.clone(),
        })
        .collect()
}

/// Run a transition off the main thread.
fn spawn_worker(tx: mpsc::Sender<Event>, turning_off: bool) {
    let game = crate::game_watch::current();
    let spawned = std::thread::Builder::new()
        .name("bigame-turbo".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Event::Failed(format!("{e}")));
                    return;
                }
            };
            let steps = tx.clone();
            let on_step = move |s| {
                let _ = steps.send(Event::Step(s));
            };
            let report = runtime.block_on(async {
                if turning_off {
                    turbo::turn_off(on_step).await
                } else {
                    turbo::turn_on(on_step).await
                }
            });
            // Read back, not what the transition meant to reach.
            let _ = tx.send(Event::Done(
                Box::new(report),
                Box::new(Standing::read(game)),
            ));
        });
    if let Err(e) = spawned {
        tracing::error!("could not start the Turbo worker thread: {e}");
    }
}

// ── The card ─────────────────────────────────────────────────────────────────

/// One flag on the card: a feature, coloured by what it really got.
struct Flag {
    state: Fact,
    text: String,
}

impl Flag {
    fn new(state: Fact, text: impl Into<String>) -> Self {
        Self {
            state,
            text: text.into(),
        }
    }
}

/// Width and height of the cover on the Now card: Steam's portrait art,
/// 2:3.
const COVER_WIDTH: i32 = 132;
const COVER_HEIGHT: i32 = 198;

/// The Now card: the game being played — cover, name, launcher, how long it
/// has run, what `ProtonDB` and the anti-cheat list say of it, one flag per
/// feature, and what can be done next — or, with no game, what Turbo is
/// doing and where to start one.
#[derive(Clone)]
struct InfoCard {
    root: gtk4::Box,
    /// The cover, or Turbo's symbol while no game runs.
    cover: gtk4::Picture,
    cover_frame: gtk4::Overlay,
    icon: gtk4::Image,
    name: gtk4::Label,
    /// Launcher · runtime · graphics API.
    facts: gtk4::Label,
    /// "Running · 00:12:34", with its dot.
    running: gtk4::Box,
    running_text: gtk4::Label,
    /// `ProtonDB`'s rating and the anti-cheat status, and the players line.
    tags: gtk4::Box,
    players: gtk4::Label,
    badges: Rc<RefCell<Option<crate::widgets::game_info_tags::Badges>>>,
    /// The game's launcher, once the library has said it.
    launcher: Rc<Cell<Option<&'static str>>>,
    flags_title: gtk4::Label,
    flags: adw::WrapBox,
    details: gtk4::Button,
    create: gtk4::Button,
    /// Opens the game's own profile, which falcond is not applying.
    edit: gtk4::Button,
    /// Opens where the state is explained.
    explain: gtk4::Button,
    open_games: gtk4::Button,
    game: Rc<RefCell<Option<GameIdentity>>>,
    turbo_on: Rc<Cell<bool>>,
    /// The Turbo preset the session really holds, read off the main thread
    /// ([`turbo_preset::in_session`]); the record alone outlives a login.
    preset_in_session: Rc<Cell<Option<turbo_preset::Preset>>>,
    /// The pid whose FSR 4 question was answered, and the answer
    /// ([`bigame_core::graphics::native_fsr4_applies`]): asked once per game.
    fsr4_applies: Rc<Cell<Option<(u32, bool)>>>,
    last_report: Rc<RefCell<Option<Report>>>,
}

/// A label of the Now card: centred, wrapped.
fn centred(classes: &[&str]) -> gtk4::Label {
    let l = gtk4::Label::new(None);
    for c in classes {
        l.add_css_class(c);
    }
    l.set_wrap(true);
    l.set_justify(gtk4::Justification::Center);
    l.set_halign(gtk4::Align::Center);
    l
}

impl InfoCard {
    #[expect(clippy::too_many_lines, reason = "one view, built top to bottom")]
    fn new(last_report: Rc<RefCell<Option<Report>>>, show_report: ShowReport) -> Self {
        // The cover in a frame of its size: the picture over it is neither
        // measured nor let out of it, so the art never sizes the card.
        let frame = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        frame.set_size_request(COVER_WIDTH, COVER_HEIGHT);
        let cover = gtk4::Picture::builder()
            .content_fit(gtk4::ContentFit::Cover)
            .can_shrink(true)
            .build();
        cover.add_css_class("home-cover");
        let cover_frame = gtk4::Overlay::new();
        cover_frame.set_child(Some(&frame));
        cover_frame.add_overlay(&cover);
        cover_frame.set_measure_overlay(&cover, false);
        cover_frame.set_clip_overlay(&cover, true);
        cover_frame.set_halign(gtk4::Align::Center);
        cover_frame.add_css_class("home-cover-frame");
        // With no game: Turbo's own symbol in the cover's place.
        let icon = gtk4::Image::from_icon_name("power-profile-performance-symbolic");
        icon.set_pixel_size(64);
        icon.set_halign(gtk4::Align::Center);
        icon.set_margin_top(12);
        icon.set_margin_bottom(6);
        icon.add_css_class("home-card-icon");

        let name = centred(&["title-3"]);
        name.set_lines(2);
        name.set_ellipsize(gtk4::pango::EllipsizeMode::End);
        name.set_max_width_chars(28);
        let facts = centred(&["caption", "dim-label"]);
        facts.set_max_width_chars(40);

        let dot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        dot.add_css_class("home-running-dot");
        dot.set_valign(gtk4::Align::Center);
        let running_text = gtk4::Label::new(None);
        running_text.add_css_class("caption-heading");
        running_text.add_css_class("numeric");
        let running = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        running.set_halign(gtk4::Align::Center);
        running.add_css_class("home-running");
        running.append(&dot);
        running.append(&running_text);

        let tags = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        tags.set_halign(gtk4::Align::Center);
        tags.add_css_class("home-game-tags");
        let players = centred(&["caption", "dim-label"]);

        let flags_title = centred(&["caption-heading", "dim-label"]);
        flags_title.set_label(&i18n("Optimization"));
        flags_title.set_margin_top(6);
        let flags = adw::WrapBox::new();
        flags.set_child_spacing(6);
        flags.set_line_spacing(6);
        flags.set_align(0.5);

        let details = gtk4::Button::builder()
            .label(i18n("View the Turbo report"))
            .css_classes(["flat", "home-details"])
            .build();
        {
            let last = Rc::clone(&last_report);
            details.connect_clicked(move |_| {
                if let Some(report) = last.borrow().as_ref() {
                    show_report(report, true);
                }
            });
        }
        let create = gtk4::Button::builder()
            .label(i18n("Create profile"))
            .css_classes(["pill", "suggested-action"])
            .visible(false)
            .build();
        create.set_action_name(Some("app.profile-review"));
        // The action takes the process name. Until a game is running there is
        // none, but without a target of the right type GTK rejects the
        // button on every update ("parameter type mismatch").
        create.set_action_target_value(Some(&glib::variant::ToVariant::to_variant("")));
        let edit = gtk4::Button::builder()
            .label(i18n("Edit profile"))
            .css_classes(["pill"])
            .visible(false)
            .build();
        edit.connect_clicked(|_| {
            if let Some(missed) = crate::standing::current().and_then(|s| s.profile_not_applied) {
                glib::spawn_future_local(super::profiles::open_for(missed.name));
            }
        });
        let open_games = gtk4::Button::builder()
            .label(i18n("Open Games"))
            .css_classes(["pill"])
            .action_name("win.go")
            .action_target(&"games".to_variant())
            .build();
        let explain = gtk4::Button::builder()
            .css_classes(["pill"])
            .visible(false)
            .build();
        explain.connect_clicked(|button| {
            let shown = crate::standing::current().map(|s| s.headline());
            let Some((_, tab)) = shown.and_then(crate::standing::explained_in) else {
                return;
            };
            // Details is hidden in simple mode; Overview says it in brief.
            let hidden = optimization::ADVANCED_TABS.contains(&tab)
                && !crate::settings::load().advanced_mode;
            let tab = if hidden { "overview" } else { tab };
            let place = format!("optimization/{tab}").to_variant();
            if let Err(e) = button.activate_action("win.go", Some(&place)) {
                tracing::warn!(error = %e, "could not open Optimization");
            }
        });
        let actions = adw::WrapBox::new();
        actions.set_child_spacing(8);
        actions.set_line_spacing(6);
        actions.set_align(0.5);
        actions.set_margin_top(6);
        actions.append(&create);
        actions.append(&edit);
        actions.append(&explain);
        actions.append(&open_games);
        actions.append(&details);

        let body = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        body.set_valign(gtk4::Align::Center);
        body.set_vexpand(true);
        body.append(&cover_frame);
        body.append(&icon);
        body.append(&name);
        body.append(&facts);
        body.append(&running);
        body.append(&tags);
        body.append(&players);
        body.append(&flags_title);
        body.append(&flags);
        body.append(&actions);

        let root = layout::panel(&i18n("Now"), "input-gaming-symbolic");
        root.add_css_class("home-card");
        root.add_css_class("now-card");
        root.append(&body);

        let me = Self {
            root,
            cover,
            cover_frame,
            icon,
            name,
            facts,
            running,
            running_text,
            tags,
            players,
            badges: Rc::new(RefCell::new(None)),
            launcher: Rc::new(Cell::new(None)),
            flags_title,
            flags,
            details,
            create,
            edit,
            explain,
            open_games,
            game: Rc::new(RefCell::new(None)),
            turbo_on: Rc::new(Cell::new(false)),
            preset_in_session: Rc::new(Cell::new(None)),
            fsr4_applies: Rc::new(Cell::new(None)),
            last_report,
        };
        // What ProtonDB and the anti-cheat list say, as it arrives.
        {
            let weak = me.root.downgrade();
            let badges = Rc::clone(&me.badges);
            crate::game_info::subscribe(move |snap, _| {
                if weak.upgrade().is_none() {
                    return glib::ControlFlow::Break;
                }
                if let Some(b) = badges.borrow().as_ref() {
                    b.show(snap, &crate::settings::load(), bigame_core::unix_now());
                }
                glib::ControlFlow::Continue
            });
        }
        me.show(&Standing::default());
        me
    }

    fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    fn offer(&self, offer: ProfileOffer) {
        self.create.set_visible(offer == ProfileOffer::Create);
        self.edit.set_visible(offer == ProfileOffer::Edit);
    }

    fn set_flags(&self, flags: &[Flag]) {
        while let Some(child) = self.flags.first_child() {
            self.flags.remove(&child);
        }
        for f in flags {
            let chip = Chip::new(f.state);
            chip.set(f.state, Some(&f.text));
            self.flags.append(chip.widget());
        }
        self.flags.set_visible(!flags.is_empty());
        self.flags_title.set_visible(!flags.is_empty());
    }

    /// The report's button.
    fn show_report(&self) {
        self.details
            .set_visible(self.last_report.borrow().is_some());
    }

    /// Show the last reading again: the preset changed.
    fn show_again(&self) {
        if let Some(standing) = crate::standing::current() {
            self.show(&standing);
        }
    }

    // The empty card and the game's, side by side: one reads as the other.
    #[expect(
        clippy::too_many_lines,
        reason = "every widget of the card follows one state"
    )]
    fn show(&self, standing: &Standing) {
        let game = standing.game.as_ref();
        let turbo_on = standing.on;
        // The same game shown again (its graphics API found, Turbo or the
        // preset changed): its cover, name, launcher and tags stay.
        let same_game =
            game.is_some() && self.game.borrow().as_ref().map(|g| g.pid) == game.map(|g| g.pid);
        *self.game.borrow_mut() = game.cloned();
        self.turbo_on.set(turbo_on);
        self.show_report();
        let explained = crate::standing::explained_in(standing.headline());
        self.explain.set_visible(explained.is_some());
        if let Some((label, _)) = explained {
            self.explain.set_label(&label);
        }
        let Some(g) = game else {
            self.cover_frame.set_visible(false);
            self.cover.set_paintable(None::<&gtk4::gdk::Paintable>);
            self.icon.set_visible(true);
            self.offer(ProfileOffer::Nothing);
            self.open_games.set_visible(true);
            self.running.set_visible(false);
            self.tags.set_visible(false);
            self.players.set_visible(false);
            *self.badges.borrow_mut() = None;
            while let Some(child) = self.tags.first_child() {
                self.tags.remove(&child);
            }
            self.facts.set_visible(true);
            self.name.set_label(&i18n("No game running"));
            // Whether a game started now is optimized is said beside the
            // Turbo button; here, where to start one.
            self.facts.set_label(&match standing.headline() {
                Headline::Partial(why) => crate::standing::why_partial(why),
                _ => i18n("Start one from Steam, Heroic, Lutris, the application menu or Games."),
            });
            if turbo_on {
                self.icon.remove_css_class("dim-label");
                let mut flags = vec![Flag::new(Fact::Active, i18n("Turbo"))];
                if let Some(preset) = self.preset_in_session.get() {
                    flags.push(Flag::new(Fact::Active, i18n(preset.label())));
                }
                self.set_flags(&flags);
            } else {
                self.icon.add_css_class("dim-label");
                self.set_flags(&[Flag::new(Fact::Off, i18n("Turbo"))]);
            }
            self.root
                .set_visible(standing.headline() != Headline::TurboUnreadable);
            return;
        };
        self.root.set_visible(true);
        self.icon.set_visible(false);
        self.open_games.set_visible(false);
        self.running.set_visible(true);
        self.create
            .set_action_target_value(Some(&glib::variant::ToVariant::to_variant(&g.process_name)));
        if same_game {
            self.facts.set_label(&runtime_facts(g, self.launcher.get()));
            self.tick();
            return;
        }
        // Another game: nothing of the one before stays on the card.
        self.offer(ProfileOffer::Nothing);
        self.launcher.set(None);
        *self.badges.borrow_mut() = None;
        while let Some(child) = self.tags.first_child() {
            self.tags.remove(&child);
        }
        self.tags.set_visible(false);
        self.players.set_visible(false);
        self.name.set_label(&g.display_name);
        self.facts.set_label(&runtime_facts(g, None));
        // Steam's cover by its id; any other launcher's from the library,
        // which also says which launcher it is. Found and decoded off the
        // main thread at the size shown; dropped if another game took the
        // card meanwhile.
        self.cover_frame.set_visible(false);
        {
            let me = self.clone();
            let shown = Rc::clone(&self.game);
            let pid = g.pid;
            let scale = self.cover.scale_factor().max(1);
            let app_id = g.steam_app_id.clone();
            let bare_name = g.display_name == g.process_name;
            let identity = g.clone();
            glib::spawn_future_local(async move {
                let found = gio::spawn_blocking(move || {
                    let steam = app_id.as_ref().and_then(|id| {
                        let home = std::env::var_os("HOME")?;
                        bigame_core::games::steam_cover(std::path::Path::new(&home), id)
                    });
                    // Its own file first: two games can share a name.
                    let installed = bigame_core::games::installed_game_for_running(&identity);
                    let launcher = match &installed {
                        Some(i) => Some(i.source.label()),
                        None => app_id.as_ref().map(|_| "Steam"),
                    };
                    let reference = installed.as_ref().map_or_else(
                        || bigame_core::game_info::GameRef {
                            steam: app_id.as_deref().and_then(|id| id.parse().ok()),
                            title: identity.display_name.clone(),
                            linux_build: identity.runtime == bigame_core::running::Runtime::Native,
                        },
                        bigame_core::game_info::GameRef::of,
                    );
                    let title = installed.as_ref().map(|g| g.name.clone());
                    let texture =
                        steam
                            .or_else(|| installed.and_then(|g| g.cover))
                            .and_then(|path| {
                                crate::widgets::game_card::decode_cover(
                                    &path,
                                    COVER_WIDTH * scale,
                                    COVER_HEIGHT * scale,
                                )
                            });
                    (title, texture, launcher, reference)
                })
                .await
                .ok();
                let still_shown = shown.borrow().as_ref().is_some_and(|g| g.pid == pid);
                let Some((title, texture, launcher, reference)) = found.filter(|_| still_shown)
                else {
                    return;
                };
                if let Some(title) = title.filter(|_| bare_name) {
                    me.name.set_label(&title);
                }
                if let Some(texture) = texture {
                    me.cover.set_paintable(Some(&texture));
                    me.cover_frame.set_visible(true);
                }
                me.launcher.set(launcher);
                if let Some(g) = shown.borrow().as_ref() {
                    me.facts.set_label(&runtime_facts(g, launcher));
                }
                me.show_badges(&reference);
            });
        }
        self.tick();
    }

    /// The game's `ProtonDB` rating and anti-cheat status, and its players.
    fn show_badges(&self, game: &bigame_core::game_info::GameRef) {
        while let Some(child) = self.tags.first_child() {
            self.tags.remove(&child);
        }
        let title = self.name.label().to_string();
        let badges =
            crate::widgets::game_info_tags::Badges::new(game, &title, &self.tags, &self.players);
        badges.show(
            &crate::game_info::snapshot(),
            &crate::settings::load(),
            bigame_core::unix_now(),
        );
        *self.badges.borrow_mut() = Some(badges);
        self.tags.set_visible(true);
        self.players.set_visible(true);
        // Nothing is asked while a game runs: what is kept is shown.
    }

    /// Read again which preset the session holds, and show it.
    fn refresh_preset(&self) {
        let me = self.clone();
        glib::spawn_future_local(async move {
            let read = gio::spawn_blocking(turbo_preset::in_session).await;
            let preset = match read {
                Ok(Ok(preset)) => preset,
                Ok(Err(e)) => {
                    tracing::warn!(error = %format!("{e:#}"), "the session's environment could not be read");
                    None
                }
                Err(_) => None,
            };
            if me.preset_in_session.replace(preset) != preset && me.game.borrow().is_none() {
                me.show_again();
            }
        });
    }

    /// Refresh what changes while the game runs.
    fn tick(&self) {
        let Some(g) = self.game.borrow().clone() else {
            return;
        };
        // Behind the game nothing is read, and a clock that stopped would be
        // wrong: then the card says only that the game runs.
        let in_front = crate::views::details::showing(&self.root);
        let clock = in_front
            .then(|| bigame_core::running::running_for(g.pid))
            .flatten();
        self.running_text.set_label(&match clock {
            Some(secs) => labelled(
                &i18n("Running"),
                &format!(
                    "{:02}:{:02}:{:02}",
                    secs / 3600,
                    (secs / 60) % 60,
                    secs % 60
                ),
            ),
            None => i18n("Running"),
        });
        // The flags read the game's process, its install folder (the FSR 4
        // question) and the GPU: not for a card nobody sees, such as a
        // window in the tray while the game loads. The page's loop reads
        // them once it is in front again.
        if !in_front {
            return;
        }
        // Everything the flags say is read from the running game and the
        // kernel, as Details reads it; the FSR 4 question is asked once per
        // game. All of it off the main thread.
        let me = self.clone();
        let fsr4_cache = Rc::clone(&self.fsr4_applies);
        let known = fsr4_cache
            .get()
            .filter(|(pid, _)| *pid == g.pid)
            .map(|(_, a)| a);
        let turbo_on = self.turbo_on.get();
        glib::spawn_future_local(async move {
            let pid = g.pid;
            let Ok((snap, applies, native_fsr4)) = gio::spawn_blocking(move || {
                let applies =
                    known.unwrap_or_else(|| bigame_core::graphics::native_fsr4_applies(&g));
                let native = applies
                    .then(|| bigame_core::graphics::native_fsr4_loaded(g.pid))
                    .flatten();
                (Snapshot::collect(Some(g)), applies, native)
            })
            .await
            else {
                return;
            };
            if me.game.borrow().as_ref().map(|g| g.pid) != Some(pid) {
                return;
            }
            fsr4_cache.set(Some((pid, applies)));
            let flags = game_flags(&snap, native_fsr4, turbo_on);
            me.set_flags(&flags);
            me.offer(if turbo_on {
                profile_offer(&snap.standing)
            } else {
                ProfileOffer::Nothing
            });
        });
    }
}

/// The launcher (once known), how the game runs and its graphics API:
/// "Steam · Proton 10.0 · Vulkan".
fn runtime_facts(g: &GameIdentity, launcher: Option<&str>) -> String {
    let mut facts: Vec<String> = launcher.map(str::to_owned).into_iter().collect();
    facts.push(match &g.runtime {
        bigame_core::running::Runtime::Native => i18n("Native"),
        bigame_core::running::Runtime::Proton(tool) if !tool.is_empty() => tool.clone(),
        bigame_core::running::Runtime::Proton(_) => "Proton".into(),
        bigame_core::running::Runtime::Wine => "Wine".into(),
    });
    if g.graphics != bigame_core::running::Graphics::Unknown {
        facts.push(g.graphics.label().to_owned());
    }
    facts.join(" · ")
}

/// What the card's button does for the running game's profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfileOffer {
    Nothing,
    Create,
    Edit,
}

/// With Turbo on: a profile is created only where falcond has none for the
/// game and the helper would take one under its process name.
fn profile_offer(standing: &Standing) -> ProfileOffer {
    if standing.profile_not_applied.is_some() {
        return match standing.headline() {
            Headline::ProfileNotApplied => ProfileOffer::Edit,
            _ => ProfileOffer::Nothing,
        };
    }
    let nameable = standing
        .game
        .as_ref()
        .is_some_and(|g| bigame_core::profiles::valid_name(&g.process_name));
    match standing.profile {
        AppliedProfile::None | AppliedProfile::GenericProton if nameable => ProfileOffer::Create,
        _ => ProfileOffer::Nothing,
    }
}

/// The flag of the running game's profile, with Turbo on.
fn profile_flag(standing: &Standing) -> Flag {
    if let Some(missed) = &standing.profile_not_applied {
        return if standing.headline() == Headline::ProfileNotApplied {
            Flag::new(
                Fact::NotDetected,
                i18n("%s: not applied").replace("%s", &missed.name),
            )
        } else {
            Flag::new(Fact::Waiting, missed.name.clone())
        };
    }
    match &standing.profile {
        AppliedProfile::Own { name, .. } | AppliedProfile::Other(name) => {
            Flag::new(Fact::Active, name.clone())
        }
        AppliedProfile::GenericProton => Flag::new(Fact::Active, i18n("Proton (general)")),
        AppliedProfile::None => Flag::new(Fact::NotDetected, i18n("No profile")),
    }
}

/// One flag per feature for the running game, from what Details reads.
fn game_flags(snap: &Snapshot, native_fsr4: Option<bool>, turbo: bool) -> Vec<Flag> {
    use crate::views::details::overview::{frame_generation_summary, upscaling_summary};
    let mut flags = Vec::new();
    if turbo {
        flags.push(profile_flag(&snap.standing));
        let sched = snap.scheduler.loaded.clone().or_else(|| {
            (!snap.scheduler.requested.is_empty() && snap.scheduler.requested != "none")
                .then(|| snap.scheduler.requested.clone())
        });
        flags.push(Flag::new(
            snap.scheduler.state(true),
            sched.map_or_else(|| i18n("Scheduler"), |s| format!("scx_{s}")),
        ));
        if let Some(p) = &snap.power_profile {
            flags.push(Flag::new(snap.power_state(), p.clone()));
        }
    } else {
        flags.push(Flag::new(Fact::Off, i18n("Turbo")));
    }
    flags.push(Flag::new(snap.gamescope_state(), "Gamescope"));
    let (state, text) = upscaling_summary(snap);
    match (native_fsr4, state) {
        (Some(true), Fact::Off) => flags.push(Flag::new(Fact::Active, "FSR 4")),
        (_, state) => flags.push(Flag::new(state, text.unwrap_or_else(|| i18n("Upscaling")))),
    }
    let (state, text) = frame_generation_summary(snap);
    flags.push(Flag::new(
        state,
        text.unwrap_or_else(|| i18n("Frame generation")),
    ));
    flags.push(Flag::new(snap.mangohud_state(), "MangoHud"));
    flags.push(Flag::new(
        snap.vkbasalt_state(),
        if snap
            .in_game
            .as_ref()
            .is_some_and(|g| !g.vkbasalt && g.vkbasalt_in_gamescope)
        {
            "vkBasalt (Gamescope)"
        } else {
            "vkBasalt"
        },
    ));
    if let Some(fps) = snap.in_game.as_ref().and_then(|g| g.frame_cap) {
        flags.push(Flag::new(Fact::Active, format!("{fps} FPS")));
    }
    flags
}

// ── Readings ─────────────────────────────────────────────────────────────────

/// The machine in one line — its processor and the GPU games render on —
/// and a tooltip that says which GPU does what.
///
/// On a hybrid laptop, where another GPU drives the display and games are
/// sent to the discrete one, both are named, the games' first: `Intel Core
/// i7-13700H · NVIDIA GeForce RTX 4060 Laptop GPU + Intel UHD Graphics`.
/// Elsewhere only the games' GPU is: an idle integrated GPU beside a card
/// that drives the monitor would be noise.
fn machine_line(hw: &Hardware) -> (String, Option<String>) {
    use bigame_core::graphics::report::{GpuInfo, gpu_infos};
    let cpu = short_cpu(&hw.cpu);
    let (gpus, render) = gpu_infos(hw, None);
    let name = |g: &GpuInfo| {
        g.product
            .clone()
            .unwrap_or_else(|| vendor_gpu(g.vendor).unwrap_or_else(|| i18n("GPU")))
    };
    let Some(games) = render.and_then(|i| gpus.get(i)) else {
        return (cpu, None);
    };
    let games_name = name(games);
    let display = render
        .and_then(|i| bigame_core::hardware::offload_for(&hw.gpus, i).map(|_| i))
        .and_then(|i| {
            hw.gpus
                .iter()
                .enumerate()
                .find(|(j, g)| *j != i && !g.connected_outputs.is_empty())
                .and_then(|(j, _)| gpus.get(j))
        })
        .map(name)
        .filter(|n| *n != games_name);
    match display {
        Some(display) => (
            format!("{cpu} · {games_name} + {display}"),
            Some(
                i18n("Games render on %g; %d drives the display.")
                    .replace("%g", &games_name)
                    .replace("%d", &display),
            ),
        ),
        None => (
            format!("{cpu} · {games_name}"),
            Some(i18n("Games render on %s.").replace("%s", &games_name)),
        ),
    }
}

/// The processor's name as the pages show it
/// ([`bigame_core::hardware::cpu_display_name`]); with no name in
/// `/proc/cpuinfo`, its maker.
pub(crate) fn short_cpu(cpu: &bigame_core::hardware::Cpu) -> String {
    use bigame_core::hardware::{CpuVendor, UNKNOWN_CPU, cpu_display_name};
    if cpu.model != UNKNOWN_CPU {
        return cpu_display_name(&cpu.model);
    }
    match cpu.vendor {
        CpuVendor::Amd => i18n("%s processor").replace("%s", "AMD"),
        CpuVendor::Intel => i18n("%s processor").replace("%s", "Intel"),
        CpuVendor::Other => i18n(UNKNOWN_CPU),
    }
}

/// "NVIDIA GPU", for a GPU the PCI database does not name.
fn vendor_gpu(vendor: bigame_core::hardware::GpuVendor) -> Option<String> {
    let maker = match vendor {
        bigame_core::hardware::GpuVendor::Amd => "AMD",
        bigame_core::hardware::GpuVendor::Nvidia => "NVIDIA",
        bigame_core::hardware::GpuVendor::Intel => "Intel",
        bigame_core::hardware::GpuVendor::Other => return None,
    };
    Some(i18n("%s GPU").replace("%s", maker))
}

/// The card games use: the one the running game has open (`running`), else
/// the expected one. Its load when the driver reports it, else its
/// temperature. Blocking: from a worker thread.
fn gpu_reading(hw: &Hardware, running: Option<&str>) -> Option<(String, f64)> {
    let gpu =
        bigame_core::gpu_telemetry::games_gpu(&hw.gpus, running).and_then(|i| hw.gpus.get(i))?;
    let s = bigame_core::gpu_telemetry::sample(gpu);
    if s.asleep {
        return Some((i18n("Asleep"), 0.0));
    }
    match (s.busy_pct, s.temp_c) {
        (Some(b), _) => Some((format!("{b}%"), f64::from(b))),
        #[expect(clippy::cast_possible_truncation, reason = "a temperature in degrees")]
        (None, Some(t)) => Some((format!("{} °C", t.round() as i64), t)),
        (None, None) => None,
    }
}

/// The network reading when there is no latency to show.
fn net_fallback() -> String {
    bigame_core::network::primary_link_brief().map_or_else(
        || i18n("Offline"),
        |l| match l.speed_mbps {
            Some(mbps) => format!("{mbps} Mb/s"),
            None => l.name,
        },
    )
}

/// A small live reading with its chart.
#[derive(Clone)]
struct MiniTile {
    root: gtk4::Box,
    value: gtk4::Label,
    spark: SparkHandle,
}

impl MiniTile {
    fn new(label: &str, icon: &str) -> Self {
        let root = layout::card(label, icon);
        let value = layout::fixed_label("—", &["title-2", "telemetry-value"]);
        value.set_margin_top(6);
        root.append(&value);
        let spark = sparkline::chart(sparkline::Scale::AtLeast(1.0), 40);
        spark.area.set_margin_top(8);
        root.append(&spark.area);
        Self { root, value, spark }
    }

    fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    fn set(&self, text: &str, value: f64) {
        self.value.set_label(text);
        self.spark.push(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bigame_core::standing::Service;

    #[test]
    fn an_unnamed_processor_is_named_by_its_maker() {
        let hw = Hardware::detect();
        let mut cpu = hw.cpu;
        cpu.model = "Intel(R) Core(TM) i7-12700K CPU @ 3.60GHz".into();
        assert_eq!(short_cpu(&cpu), "Intel Core i7-12700K");
        cpu.model = bigame_core::hardware::UNKNOWN_CPU.into();
        cpu.vendor = bigame_core::hardware::CpuVendor::Amd;
        assert_eq!(short_cpu(&cpu), "AMD processor");
        cpu.vendor = bigame_core::hardware::CpuVendor::Other;
        assert_eq!(short_cpu(&cpu), "Unknown CPU");
    }

    /// A game running with Turbo on, its process named `process`.
    fn playing(process: &str) -> Standing {
        Standing {
            on: true,
            service: Service::Running,
            falcond: Some(bigame_core::status::FalcondStatus::default()),
            game: Some(GameIdentity {
                pid: 1,
                process_name: process.into(),
                display_name: process.into(),
                steam_app_id: None,
                install_path: None,
                compatdata_path: None,
                executable: process.into(),
                runtime: bigame_core::running::Runtime::Native,
                graphics: bigame_core::running::Graphics::Unknown,
                render_card: None,
                tree: Vec::new(),
            }),
            ..Standing::default()
        }
    }

    #[test]
    fn a_profile_not_applied_is_opened() {
        let mut s = playing("Game.exe");
        s.profile_not_applied = Some(bigame_core::standing::ProfileNotApplied {
            name: "Game.exe".into(),
            renamed_to: None,
            falcond_misses_renamed: false,
        });
        for applied in [AppliedProfile::None, AppliedProfile::GenericProton] {
            s.profile = applied;
            assert_eq!(profile_offer(&s), ProfileOffer::Edit);
            let flag = profile_flag(&s);
            assert_eq!(flag.state, Fact::NotDetected);
            assert!(flag.text.contains("Game.exe"), "{}", flag.text);
        }
        s.profile = AppliedProfile::None;
        s.settling = true;
        assert_eq!(profile_offer(&s), ProfileOffer::Nothing);
    }

    #[test]
    fn create_needs_a_usable_name() {
        for (process, offer) in [
            ("Game.exe", ProfileOffer::Create),
            ("R&D Game.exe", ProfileOffer::Nothing),
        ] {
            assert_eq!(profile_offer(&playing(process)), offer, "{process}");
        }
        let mut applied = playing("Game.exe");
        applied.profile = AppliedProfile::Other("Game.exe".into());
        assert_eq!(profile_offer(&applied), ProfileOffer::Nothing);
    }

    fn report(sections: &[Section]) -> Report {
        Report {
            turned_on: true,
            at: 0,
            items: sections
                .iter()
                .map(|s| turbo::Item {
                    kind: turbo::Kind::Knob("x".into()),
                    section: *s,
                    owner: "falcond".into(),
                    detail: String::new(),
                    text: None,
                    title: None,
                })
                .collect(),
        }
    }

    fn standing(on: bool) -> Standing {
        Standing {
            on,
            service: if on {
                Service::Running
            } else {
                Service::Stopped
            },
            falcond: on.then(Default::default),
            ..Standing::default()
        }
    }

    fn backend_failed(title: Option<&'static str>) -> Report {
        let mut r = report(&[]);
        r.items.push(turbo::Item {
            kind: turbo::Kind::GameBackend,
            section: Section::Failed,
            owner: "falcond".into(),
            detail: "systemd reports it failed".into(),
            text: None,
            title: title.map(bigame_core::text::Text::plain),
        });
        r
    }

    #[test]
    fn a_backend_that_did_not_start_is_not_reported_as_on() {
        let r = backend_failed(None);
        assert!(matches!(
            shown(&standing(false), Some(&r)),
            State::Error { .. }
        ));
        // A start that reported an error but brought falcond up is on:
        // Turbo's state is the unit's.
        assert!(matches!(
            shown(&standing(true), Some(&r)),
            State::Partial { .. }
        ));
    }

    #[test]
    fn a_falcond_that_cannot_run_here_says_why_on_home() {
        // Issue #4: the report names the cause, and Home shows it rather
        // than a generic failure.
        let why = "falcond is not compatible with this processor";
        assert_eq!(
            shown(&standing(false), Some(&backend_failed(Some(why)))),
            State::Error { detail: why.into() }
        );
    }

    #[test]
    fn a_partial_failure_is_on_but_says_so() {
        let r = report(&[Section::Verified, Section::Failed]);
        assert!(matches!(
            shown(&standing(true), Some(&r)),
            State::Partial { .. }
        ));
        // A Turbo on that reads off afterwards is not shown on.
        assert!(matches!(
            shown(&standing(false), Some(&report(&[Section::Verified]))),
            State::Error { .. }
        ));
    }

    #[test]
    fn what_is_not_restored_is_named_and_can_be_tried_again() {
        let left = Standing {
            left: vec![bigame_core::text::Text::plain("Power profile")],
            ..standing(false)
        };
        let State::NotRestored { detail } = shown(&left, None) else {
            panic!("shown as {:?}", shown(&left, None));
        };
        assert!(detail.contains("Power profile"));
        // Known only from the switch itself.
        let mut r = report(&[]);
        r.turned_on = false;
        r.items.push(turbo::Item {
            kind: turbo::Kind::Scheduler,
            section: Section::Failed,
            owner: "falcond".into(),
            detail: String::new(),
            text: None,
            title: None,
        });
        assert!(matches!(
            shown(&standing(false), Some(&r)),
            State::NotRestored { .. }
        ));
        assert_eq!(shown(&standing(false), None), State::Off);
    }

    #[test]
    fn turbo_without_falcond_is_only_partly_on() {
        let s = Standing {
            service: Service::Without(bigame_core::turbo::WithoutFalcond::Masked),
            falcond: None,
            ..standing(true)
        };
        assert!(matches!(shown(&s, None), State::Partial { .. }));
    }

    #[test]
    fn the_flags_say_what_the_game_got() {
        let snap = Snapshot::default();
        let flags = game_flags(&snap, None, true);
        let texts: Vec<&str> = flags.iter().map(|f| f.text.as_str()).collect();
        assert!(texts.contains(&"Gamescope") && texts.contains(&"MangoHud"));
        assert!(flags.iter().all(|f| !f.text.is_empty()));
        // FSR 4 loaded by the game's own path shows even with nothing else.
        let flags = game_flags(&snap, Some(true), false);
        assert!(
            flags
                .iter()
                .any(|f| f.text == "FSR 4" && f.state == Fact::Active)
        );
    }
}
