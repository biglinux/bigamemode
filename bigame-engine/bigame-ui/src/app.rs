//! Application setup and lifecycle.
//!
//! Supports background daemon mode: closing the window hides it
//! instead of quitting. Re-activate to show again.

use adw::prelude::*;
use gtk4::glib;
use libadwaita as adw;

use bigame_core::standing::{Service, Standing};

use crate::i18n::{i18n, tr};
use crate::style;
use crate::tray;
use crate::window;

thread_local! {
    /// The tray's action channel and the application it acts on.
    static TRAY: std::cell::RefCell<
        Option<(std::sync::mpsc::Receiver<tray::TrayAction>, glib::WeakRef<adw::Application>)>,
    > = const { std::cell::RefCell::new(None) };
}

/// Handle whatever the tray has sent. Called on the main thread, when the
/// tray thread wakes it.
pub fn drain_tray_actions() {
    TRAY.with(|t| {
        let guard = t.borrow();
        let Some((rx, app)) = guard.as_ref() else {
            return;
        };
        let Some(app) = app.upgrade() else {
            return;
        };
        while let Ok(action) = rx.try_recv() {
            match action {
                tray::TrayAction::Activate => {
                    if let Some(w) = app
                        .active_window()
                        .or_else(|| app.windows().into_iter().next())
                    {
                        w.set_visible(true);
                        w.present();
                    }
                }
                // The same actions Home's button and picker answer to: the
                // tray never switches anything beside them.
                tray::TrayAction::SetTurbo(on) => {
                    app.change_action_state("turbo", &on.to_variant());
                }
                tray::TrayAction::SetPreset(preset) => {
                    app.change_action_state("turbo-preset", &preset.id().to_variant());
                }
                tray::TrayAction::Quit => request_quit(&app),
            }
        }
    });
}

thread_local! {
    /// Work that must finish once started (a measurement, a Turbo change):
    /// how many are running, and whether Quit waits for them.
    static BUSY: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static QUIT_WHEN_DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Quit is asking the person something.
    static IS_ASKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Held while work runs that quitting would leave half done; Quit then asks
/// first and, if told to, waits for the last one to be dropped.
#[must_use = "the work counts as running only while this is held"]
pub struct Busy(());

impl Busy {
    /// Mark work as running until the returned value is dropped.
    pub fn hold() -> Self {
        BUSY.with(|b| b.set(b.get() + 1));
        Self(())
    }

    /// Whether any work holds one.
    pub fn is_held() -> bool {
        BUSY.with(std::cell::Cell::get) > 0
    }
}

/// Take back *Quit When Finished*: the work ended in something the person has
/// to read. Called while the work still holds its [`Busy`].
pub fn stay_open() {
    QUIT_WHEN_DONE.with(|q| q.set(false));
}

impl Drop for Busy {
    fn drop(&mut self) {
        let left = BUSY.with(|b| {
            b.set(b.get().saturating_sub(1));
            b.get()
        });
        if left == 0 && QUIT_WHEN_DONE.with(std::cell::Cell::take) {
            // Out of the drop: quitting tears down what may be dropping us.
            // Asked again: the work may be a save that was refused.
            glib::idle_add_local_once(|| {
                if let Some(app) = gtk4::gio::Application::default().and_downcast() {
                    request_quit(&app);
                }
            });
        }
    }
}

/// Quit, once the person said what becomes of a profile's changes that are not
/// saved and the work that quitting would cut short has finished.
fn request_quit(app: &adw::Application) {
    if IS_ASKING.with(|asking| asking.replace(true)) {
        crate::profile_offer::show_window(app);
        return;
    }
    let app = app.clone();
    glib::spawn_future_local(async move {
        let may_quit =
            crate::views::profiles::leave_editors(&app).await && may_leave_work(&app).await;
        IS_ASKING.with(|asking| asking.set(false));
        if may_quit {
            app.quit();
        }
    });
}

/// Whether no work is running that quitting would cut short; otherwise ask
/// whether to quit once it has finished.
async fn may_leave_work(app: &adw::Application) -> bool {
    if !Busy::is_held() {
        return true;
    }
    let Some(win) = crate::profile_offer::show_window(app) else {
        QUIT_WHEN_DONE.with(|q| q.set(true));
        return false;
    };
    let dialog = adw::AlertDialog::new(
        Some(&i18n("Quit when finished?")),
        Some(&i18n(
            "Big Game Mode is in the middle of something it has to finish, such as a measurement or switching Turbo. Quitting now could leave a change applied.",
        )),
    );
    dialog.add_response("cancel", &i18n("Cancel"));
    dialog.add_response("quit", &i18n("Quit When Finished"));
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    if dialog.choose_future(&win).await != "quit" {
        stay_open();
        return false;
    }
    let is_done = !Busy::is_held();
    QUIT_WHEN_DONE.with(|q| q.set(!is_done));
    is_done
}

/// Reverse-domain application identifier.
pub(crate) const APP_ID: &str = "com.biglinux.BiGameMode";

/// The product's name, as people see it. Identifiers — the application id,
/// the D-Bus names, the package, the paths — keep their technical names.
pub(crate) const NAME: &str = "Big Game Mode";

/// Create, configure, and run the Big Game Mode application.
///
/// The app stays alive in the background after the window is closed.
/// Re-activating (e.g. via desktop file) will re-present the window.
pub fn run() -> adw::glib::ExitCode {
    // `--background` (from the login autostart entry) starts everything --
    // tray, game watcher, profile offer -- without showing the window. It is
    // taken out of the arguments because GApplication rejects options it was
    // not told about.
    let args: Vec<String> = std::env::args().collect();
    let background = std::cell::Cell::new(args.iter().any(|a| a == "--background"));
    let args: Vec<String> = args.into_iter().filter(|a| a != "--background").collect();

    // The name notifications and the desktop show; left unset, GLib uses the
    // program name and notifications are signed "bigame-ui".
    adw::glib::set_application_name(NAME);
    replace_outdated_instance();
    let app = adw::Application::builder().application_id(APP_ID).build();

    app.connect_startup(|app| {
        style::load_css();
        crate::theme::apply_saved();
        // Keep app alive even when all windows are closed.
        // Intentionally leak the guard — app should never release.
        std::mem::forget(app.hold());

        // Re-broadcasts falcond's status file as a D-Bus signal, so other tools
        // can subscribe to com.biglinux.BiGameMode1 instead of reading the file.
        bigame_core::dbus::service::start();

        // An AI Graphics apply cut short by a crash or a power loss is rolled
        // back before anything reads the game's files.
        std::thread::spawn(|| {
            match bigame_core::graphics::transaction::recover(&bigame_core::graphics::state_dir()) {
                Ok(done) => {
                    for (game, outcome) in done {
                        match outcome {
                            Ok(_) => tracing::info!(target: "graphics", game, "interrupted apply rolled back"),
                            Err(e) => tracing::warn!(target: "graphics", game, error = %e, "interrupted apply could not be rolled back"),
                        }
                    }
                }
                Err(e) => tracing::warn!(target: "graphics", error = %e, "could not check for interrupted applies"),
            }
        });

        // An lsfg-vk file in the layout an earlier Big Game Mode wrote makes
        // lsfg-vk ignore it entirely; convert it before a game starts.
        std::thread::spawn(|| match bigame_core::fg::convert_legacy_file() {
            Ok(true) => tracing::info!(target: "fg", "lsfg-vk configuration converted to the installed lsfg-vk's layout"),
            Ok(false) => {}
            Err(e) => tracing::warn!(target: "fg", error = %format!("{e:#}"), "could not convert the lsfg-vk configuration"),
        });

        // A launch option half written when the program last ended.
        std::thread::spawn(bigame_core::launcher_change::take_back_unfinished);

        // Profiles saved for a falcond build that read another directory.
        std::thread::spawn(|| {
            if let Err(e) = bigame_core::profiles::settle_unread() {
                tracing::warn!(target: "turbo", error = %format!("{e:#}"), "profiles falcond does not read could not be moved");
            }
        });

        // Booster changes still in force while Turbo is off (falcond stopped
        // from outside, or the application killed mid-way) are put back.
        std::thread::spawn(|| match bigame_core::turbo::reconcile_blocking() {
            Ok(0) => {}
            Ok(n) => tracing::info!(target: "turbo", restored = n, "left-over Booster changes restored"),
            Err(e) => tracing::warn!(target: "turbo", error = %e, "could not check for left-over Booster changes"),
        });

        // An autostart entry an older version wrote gets TryExec.
        std::thread::spawn(crate::settings::refresh_autostart_entry);

        // A game AI Graphics changed that an update gave anti-cheat since:
        // said once per start, a while after it and not during a game.
        warn_anti_cheat_later(app);

        // Programs a previous run paused from Details and could not resume
        // (it was killed, or crashed) are resumed before anything else: a
        // program must never stay frozen because Big Game Mode went away.
        match bigame_core::processes::resume_all() {
            0 => {}
            n => tracing::info!(target: "processes", resumed = n, "programs left paused by an earlier run resumed"),
        }

        let quit = adw::gio::ActionEntry::builder("quit")
            .activate(|app: &adw::Application, _, _| request_quit(app))
            .build();

        let about = adw::gio::ActionEntry::builder("about")
            .activate(|app: &adw::Application, _, _| {
                show_about_dialog(app);
            })
            .build();

        app.add_action_entries([quit, about]);

        app.set_accels_for_action("app.quit", &["<Control>q"]);

        // Which game is running, for Home, the first-run profile offer and
        // the word that a game crashed.
        // Started here, not with the window: the application keeps running
        // with its window closed, and that is when games are played.
        crate::game_watch::start();
        crate::standing::start();
        crate::profile_offer::install(app);
        crate::crash_watch::install(app);
    });

    app.connect_activate(move |app| {
        // Re-present existing window or build new one
        if let Some(win) = app.active_window() {
            win.present();
        } else {
            let (win, error_indicator) = window::build(app);
            // Hide on close instead of destroying
            win.connect_close_request(|w| {
                w.set_visible(false);
                // Once GTK has let the window's textures go, what the pages
                // used goes back to the system: the tray needs little.
                glib::timeout_add_local_once(std::time::Duration::from_secs(5), || {
                    bigame_core::processes::release_free_memory();
                });
                glib::Propagation::Stop
            });
            // In the tray for hours, the watchers' and scans' freed memory
            // goes back now and then too.
            {
                let hidden = win.downgrade();
                glib::timeout_add_seconds_local(600, move || {
                    if hidden.upgrade().is_some_and(|w| !w.is_visible()) {
                        bigame_core::processes::release_free_memory();
                    }
                    glib::ControlFlow::Continue
                });
            }
            // Started at login: stay out of the way until asked for.
            if background.replace(false) {
                win.set_visible(false);
            } else {
                win.present();
            }

            // System tray — poll actions from GTK main loop
            let (tray_handle, tray_rx) = tray::spawn();

            // Tray actions arrive when the tray thread wakes the main loop.
            TRAY.with(|t| *t.borrow_mut() = Some((tray_rx, app.downgrade())));

            let tray_handle = std::rc::Rc::new(tray_handle);
            follow_turbo(app, &tray_handle);
            follow_problems(tray_handle, &error_indicator);
        }
    });

    app.connect_shutdown(leave);

    app.run_with_args(&args)
}

/// What quitting (the tray's Quit, Ctrl+Q) still has to do.
fn leave(app: &adw::Application) {
    // A window that was closed was saved then.
    for window in app.windows().iter().filter(|w| w.is_visible()) {
        if let Some(window) = window.downcast_ref::<adw::ApplicationWindow>() {
            crate::window::save_geometry(window);
        }
    }
    // The Resume button of Details goes away with the window, so the programs
    // it paused must not stay behind frozen.
    match bigame_core::processes::resume_all() {
        0 => {}
        n => tracing::info!(target: "processes", resumed = n, "paused programs resumed on quit"),
    }
}

/// Ask a running instance whose program was replaced on disk to quit, and
/// wait for it to go.
///
/// `GApplication` is single-instance: opening Big Game Mode activates the one
/// already running. After a package upgrade that is the tray instance the
/// login started, still the old version, and it would stay what the user
/// sees until the next login. Its executable then reads as `… (deleted)` in
/// `/proc`; a build started from elsewhere next to an installed instance
/// does not, and leaves it alone. It is asked through its own exported
/// `quit` action, so it shuts down as from the tray (paused programs are
/// resumed), and this process becomes the instance.
fn replace_outdated_instance() {
    use adw::gio;
    use adw::glib::variant::ToVariant as _;

    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let owner_pid = || {
        bus.call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            Some(&(APP_ID,).to_variant()),
            Some(glib::VariantTy::new("(u)").expect("valid type string")),
            gio::DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        )
        .ok()
        .and_then(|v| v.get::<(u32,)>())
        .map(|(pid,)| pid)
    };
    let Some(pid) = owner_pid() else {
        return;
    };
    let replaced = std::fs::read_link(format!("/proc/{pid}/exe"))
        .is_ok_and(|p| p.to_string_lossy().ends_with(" (deleted)"));
    if pid == std::process::id() || !replaced {
        return;
    }
    tracing::info!(
        pid,
        "an instance of an earlier version is running; asking it to quit"
    );
    let object_path = format!("/{}", APP_ID.replace('.', "/"));
    let platform_data = std::collections::HashMap::<String, glib::Variant>::new();
    if let Err(e) = bus.call_sync(
        Some(APP_ID),
        &object_path,
        "org.gtk.Actions",
        "Activate",
        Some(&("quit", Vec::<glib::Variant>::new(), platform_data).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2000,
        gio::Cancellable::NONE,
    ) {
        tracing::warn!(pid, error = %e, "the earlier instance did not take the request to quit");
        return;
    }
    // Its shutdown resumes paused programs and releases the name; five
    // seconds is far more than that takes.
    for _ in 0..50 {
        if owner_pid() != Some(pid) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    tracing::warn!(
        pid,
        "the earlier instance is still running; opening it instead"
    );
}

/// Keep the tray's Turbo and preset in step with Home's `app.turbo` and
/// `app.turbo-preset`, as their state changes: no polling.
fn follow_turbo(app: &adw::Application, tray_handle: &std::rc::Rc<tray::TrayHandle>) {
    let show_turbo = {
        let tray_handle = std::rc::Rc::clone(tray_handle);
        move |app: &adw::Application| {
            let on = app
                .action_state("turbo")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            tray_handle.set_turbo(on, app.is_action_enabled("turbo"));
        }
    };
    let show_preset = {
        let tray_handle = std::rc::Rc::clone(tray_handle);
        move |app: &adw::Application| {
            let preset = app
                .action_state("turbo-preset")
                .and_then(|v| v.str().and_then(bigame_core::turbo_preset::Preset::from_id))
                .unwrap_or_default();
            tray_handle.set_preset(preset, app.is_action_enabled("turbo-preset"));
        }
    };
    show_turbo(app);
    show_preset(app);
    {
        let show = show_turbo.clone();
        app.connect_action_state_changed(Some("turbo"), move |app, _, _| {
            if let Some(app) = app.downcast_ref::<adw::Application>() {
                show(app);
            }
        });
    }
    app.connect_action_enabled_changed(Some("turbo"), move |app, _, _| {
        if let Some(app) = app.downcast_ref::<adw::Application>() {
            show_turbo(app);
        }
    });
    {
        let show = show_preset.clone();
        app.connect_action_state_changed(Some("turbo-preset"), move |app, _, _| {
            if let Some(app) = app.downcast_ref::<adw::Application>() {
                show(app);
            }
        });
    }
    app.connect_action_enabled_changed(Some("turbo-preset"), move |app, _, _| {
        if let Some(app) = app.downcast_ref::<adw::Application>() {
            show_preset(app);
        }
    });
}

/// What the launch settings ask for and the system does not have.
#[derive(Clone)]
struct MissingRuntime {
    packages: Vec<String>,
    /// How to install `packages`, worked out on the worker: asking
    /// whether the repositories have them runs pacman.
    install: Option<Vec<String>>,
    install_shell_command: Option<String>,
    asked: std::time::SystemTime,
}

impl MissingRuntime {
    /// Read what is missing. pacman is asked again only about other packages
    /// than in `last`, or once its package lists were updated.
    fn read(last: Option<Self>) -> Self {
        let packages = detect_missing_runtime_packages();
        if let Some(last) = last
            && last.packages == packages
            && last.outlives_the_lists()
        {
            return last;
        }
        // Offered only when every package installs from this system's
        // repositories.
        let available = !packages.is_empty()
            && packages
                .iter()
                .all(|p| bigame_core::capabilities::in_repositories(p));
        Self {
            install: available
                .then(|| install_missing_packages_action(&packages))
                .flatten(),
            install_shell_command: available
                .then(|| install_missing_packages_shell_command(&packages))
                .flatten(),
            packages,
            asked: std::time::SystemTime::now(),
        }
    }

    /// Whether pacman's package lists are as they were when it was asked.
    /// `in_repositories` keeps a "no" for a minute, so an answer from the
    /// minute after an update may be older than it.
    fn outlives_the_lists(&self) -> bool {
        std::fs::metadata("/var/lib/pacman/sync")
            .and_then(|lists| lists.modified())
            .is_ok_and(|updated| {
                self.asked
                    .duration_since(updated)
                    .is_ok_and(|since| since.as_secs() > 60)
            })
    }
}

/// Keep the tray's warning and the error indicator in step with every
/// reading of Turbo's standing.
fn follow_problems(
    tray_handle: std::rc::Rc<tray::TrayHandle>,
    error_indicator: &std::rc::Rc<crate::widgets::error_indicator::ErrorIndicator>,
) {
    {
        let error_indicator = std::rc::Rc::clone(error_indicator);
        let last = std::rc::Rc::new(std::cell::RefCell::new(None));
        crate::standing::subscribe(move |_| {
            let (tray_handle, error_indicator, last) = (
                std::rc::Rc::clone(&tray_handle),
                std::rc::Rc::clone(&error_indicator),
                std::rc::Rc::clone(&last),
            );
            glib::spawn_future_local(async move {
                let before: Option<MissingRuntime> = last.borrow().clone();
                let read = move || MissingRuntime::read(before);
                let missing = gtk4::gio::spawn_blocking(read).await;
                // The last standing, which may be newer than the one that
                // started this reading.
                if let (Ok(missing), Some(standing)) = (missing, crate::standing::current()) {
                    show_problems(&standing, &missing, &tray_handle, &error_indicator);
                    last.replace(Some(missing));
                }
            });
        });
    }
    // After "Install Missing Packages", read again at once.
    error_indicator.connect_action_done(crate::standing::refresh);
}

/// Look, a minute and a half after start and with no game running, for
/// games that still have `OptiScaler` and show anti-cheat now, and send a
/// notification for each.
fn warn_anti_cheat_later(app: &adw::Application) {
    let app = app.downgrade();
    glib::timeout_add_seconds_local_once(90, move || {
        if crate::game_watch::current().is_some() {
            return;
        }
        glib::spawn_future_local(async move {
            let found = gtk4::gio::spawn_blocking(bigame_core::graphics::installed_with_anti_cheat)
                .await
                .unwrap_or_default();
            let Some(app) = app.upgrade() else {
                return;
            };
            for (game, anti_cheat) in found {
                tracing::warn!(target: "graphics", %game, %anti_cheat, "a game with OptiScaler shows anti-cheat now");
                let n = gtk4::gio::Notification::new(
                    &crate::i18n::i18n("%s now has anti-cheat").replace("%s", &game),
                );
                n.set_body(Some(
                    &crate::i18n::i18n(
                        "%s found, and OptiScaler from AI Graphics is still in the game. Restore its graphics before playing online: Games → the game's menu → Restore the game's graphics.",
                    )
                    .replace("%s", &anti_cheat),
                ));
                n.set_priority(gtk4::gio::NotificationPriority::High);
                app.send_notification(Some(&format!("anti-cheat-{game}")), &n);
            }
        });
    });
}

/// Put one reading on the tray and the error indicator.
fn show_problems(
    standing: &Standing,
    missing: &MissingRuntime,
    tray_handle: &tray::TrayHandle,
    error_indicator: &crate::widgets::error_indicator::ErrorIndicator,
) {
    let missing_runtime = &missing.packages;
    let failed = match &standing.service {
        Service::Failed(failure) => Some(failure.as_ref()),
        _ => None,
    };
    let warning = if let Some(Some(failure)) = failed {
        // The cause systemd gives, explained: a crash on an illegal CPU
        // instruction is not fixed by turning Turbo off and on again.
        let why = bigame_core::turbo::explain_backend_failure(
            failure,
            &bigame_core::isa::CpuIsa::detect(),
        );
        let title = tr(&why.title);
        error_indicator.set_error(&title, &tr(&why.summary), &tr(&why.advice));
        Some(title)
    } else if failed.is_some() {
        error_indicator.set_error(
            &i18n("falcond stopped unexpectedly"),
            &i18n("The per-game optimization service failed, so games are not being optimized."),
            &i18n("Open Logs to see why. Turning Turbo off and on again restarts it."),
        );
        Some(i18n("falcond stopped unexpectedly"))
    } else if !missing_runtime.is_empty() {
        let missing_csv = missing_runtime.join(", ");
        let action = missing.install.clone();
        // The confirmation shows the very command the button runs.
        let install_hint = install_missing_packages_hint(
            missing_runtime,
            action
                .as_deref()
                .map(|a| a.join(" "))
                .or_else(|| missing.install_shell_command.clone()),
        );
        if let Some(cmd) = action {
            let copy_cmd = missing.install_shell_command.clone().unwrap_or_default();
            error_indicator.set_error_with_action_and_copy(
                &i18n("Missing Runtime Dependencies"),
                &format!(
                    "{}: {}",
                    i18n("Required packages were not found in the system"),
                    missing_csv
                ),
                &install_hint,
                &i18n("Install Missing Packages"),
                cmd,
                &i18n("Copy Install Command"),
                &copy_cmd,
            );
        } else {
            error_indicator.set_error(
                &i18n("Missing Runtime Dependencies"),
                &format!(
                    "{}: {}",
                    i18n("Required packages were not found in the system"),
                    missing_csv
                ),
                &install_hint,
            );
        }
        Some(i18n("Missing Runtime Dependencies"))
    } else {
        error_indicator.clear();
        None
    };

    tray_handle.set_warning(warning);
    tray_handle.set_line(crate::standing::line(standing));
}

#[must_use]
fn detect_missing_runtime_packages() -> Vec<String> {
    let cfg = bigame_core::video_config::load();
    let mut missing = Vec::new();

    if cfg.upscaling.gamescope_enabled && bigame_core::capabilities::which("gamescope").is_none() {
        missing.push("gamescope".to_string());
    }
    // vkBasalt is a Vulkan implicit layer (no CLI binary).
    if cfg.upscaling.vkbasalt_enabled && !bigame_core::capabilities::vkbasalt_installed() {
        missing.push("vkbasalt".to_string());
    }

    missing
}

/// What to do about the missing packages; `runs` is the command that
/// installs them here, if one does.
#[must_use]
fn install_missing_packages_hint(missing: &[String], runs: Option<String>) -> String {
    if let Some(cmd) = runs {
        return format!(
            "1) {}\n2) {}\n\n{}\n{}",
            i18n("Install missing packages"),
            i18n("Open Optimization after starting a game to see what it really got"),
            i18n("Command"),
            cmd
        );
    }

    format!(
        "{}\n\n{}\n\n{}: {}",
        i18n(
            "Not in this system's repositories. Update the package lists (sudo pacman -Syu): BigLinux and BigCommunity carry it in biglinux-stable; other distributions, in the AUR"
        ),
        i18n("Or switch off, in Optimization → Tuning, the setting that needs it."),
        i18n("Missing packages"),
        missing.join(", ")
    )
}

#[must_use]
fn install_missing_packages_action(missing: &[String]) -> Option<Vec<String>> {
    // Prefer pamac-installer (full GUI window with graphical polkit auth).
    if bigame_core::capabilities::which("pamac-installer").is_some() {
        let mut argv = vec!["pamac-installer".to_string()];
        argv.extend(missing.iter().cloned());
        return Some(argv);
    }
    // Fallback: non-interactive pacman via pkexec so it doesn't block on stdin.
    // Arguments are passed as an argv, never through a shell: a root command
    // assembled into a string for `sh -c` is one quoting mistake away from
    // running something else.
    if bigame_core::capabilities::which("pacman").is_some() {
        let mut argv: Vec<String> = ["pkexec", "pacman", "-S", "--needed", "--noconfirm"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        argv.extend(missing.iter().cloned());
        return Some(argv);
    }
    None
}

#[must_use]
fn install_missing_packages_shell_command(missing: &[String]) -> Option<String> {
    if bigame_core::capabilities::which("pamac-installer").is_some() {
        return Some(format!("pamac-installer {}", missing.join(" ")));
    }
    if bigame_core::capabilities::which("pacman").is_some() {
        return Some(format!("sudo pacman -S --needed {}", missing.join(" ")));
    }
    None
}

/// Where the project lives: the About dialog's website, and the base of its
/// issue tracker.
const WEBSITE: &str = "https://github.com/biglinux/bigamemode";

/// Present the About dialog.
fn show_about_dialog(app: &adw::Application) {
    let dialog = adw::AboutDialog::builder()
        .application_name(NAME)
        .application_icon(APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        // The line under the name, as AppStream's <developer> names it: a
        // person's name, not translated.
        .developer_name("Rafael Ruscher")
        .website(WEBSITE)
        .issue_url(format!("{WEBSITE}/issues"))
        .license_type(gtk4::License::Gpl30)
        .comments(format!(
            "{}\n\n{}",
            i18n(
                "Big Game Mode is BigLinux's gaming hub. With one button, Turbo, games run with the right performance profile, applied by falcond when they open and undone when they close. The app shows what is really in force, measures whether a change helped, and takes care of what happens inside the game, such as upscaling and frame generation, always with a full backup and undo.",
            ),
            i18n(
                "One rule runs through the project: nothing is offered that the machine cannot do, and nothing is called an improvement without a measurement.",
            ),
        ))
        .debug_info(i18n("Gathering system information…"))
        .debug_info_filename("bigame-mode-debug.txt")
        .build();
    // Translators put their names here; untranslated, the msgid comes back
    // and there is no one to credit.
    let translators = i18n("translator-credits");
    if translators != "translator-credits" {
        dialog.set_translator_credits(&translators);
    }

    // libadwaita shows "Name <address>" as the name alone, with a button
    // that writes to the address (mailto:), and "Name https://…" as a link
    // to the page: the addresses are reachable without being printed. A
    // social-media handle is neither, so it stays text.
    dialog.add_credit_section(
        Some(&i18n("Lead Developer")),
        &["Rafael Ruscher <rruscher@gmail.com>"],
    );
    dialog.add_credit_section(
        Some(&i18n("Special Thanks")),
        &[
            "Bruno Gonçalves <bigbruno@gmail.com>",
            "Barnabé di Kartola <barnabedikartola@gmail.com>",
            "Alexasandro Pacheco Feliciano (Pacheco) @pachecogameroficial",
            "Alessandro e Silva Xavier (Alessandro) @alessandro741",
            "Narayan Silva (Nara Linux) <narayancloud@gmail.com>",
        ],
    );
    dialog.add_acknowledgement_section(
        Some(&i18n("vkBasalt configuration")),
        &["Narayan (Nara Linux) https://www.youtube.com/watch?v=GGBC-qMB_0Y"],
    );
    // What Big Game Mode drives rather than reimplements (README, "Projetos
    // utilizados").
    dialog.add_acknowledgement_section(
        Some(&i18n("Built on")),
        &[
            "falcond https://git.pika-os.com/general-packages/falcond",
            "sched-ext https://github.com/sched-ext/scx",
            "Gamescope https://github.com/ValveSoftware/gamescope",
            "MangoHud https://github.com/flightlessmango/MangoHud",
            "vkBasalt https://github.com/DadSchoorse/vkBasalt",
            "lsfg-vk https://github.com/PancakeTAS/lsfg-vk",
            "OptiScaler https://github.com/optiscaler/OptiScaler",
        ],
    );

    // The support report Details copies and `bigame-ui --diagnostics`
    // prints: one report, so what support reads here is what it reads
    // everywhere, with the same redaction. It asks systemd and D-Bus and
    // reads the package database, so it is gathered on a worker and filled
    // in when it arrives; the dialog opens at once.
    glib::spawn_future_local(glib::clone!(
        #[weak]
        dialog,
        async move {
            if let Ok(info) =
                gtk4::gio::spawn_blocking(|| bigame_core::diagnostics::report(false)).await
            {
                dialog.set_debug_info(&info);
            }
        }
    ));

    if let Some(win) = app.active_window() {
        dialog.present(Some(&win));
    }
}
