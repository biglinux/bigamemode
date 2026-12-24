//! How Turbo stands, for every surface at once.
//!
//! One reading of [`Standing`] feeds Home, the tray and the error indicator,
//! so they cannot disagree. It is taken again when the running game,
//! falcond's status or its unit changes, after Turbo is switched here, and,
//! for what nothing signals (a power profile put back by hand), on a slow
//! timer.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use gtk4::gio;
use gtk4::glib;

use bigame_core::standing::{AppliedProfile, Headline, Standing};
use bigame_core::systemd::UnitChanges;
use bigame_core::turbo::WithoutFalcond;

use crate::i18n::{i18n, tr};

/// How often to look when nothing has signalled a change.
const POLL: Duration = Duration::from_secs(60);

/// The same while systemd's own notices do not reach us.
const POLL_UNFOLLOWED: Duration = Duration::from_secs(10);

/// How soon to look again at what is about to change by itself.
const SOON: Duration = Duration::from_secs(3);

type Listener = Box<dyn Fn(&Standing)>;
type HeldListener = Box<dyn Fn(bool)>;

thread_local! {
    static CURRENT: RefCell<Option<Standing>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    static READING: Cell<bool> = const { Cell::new(false) };
    /// Asked again while a reading was under way.
    static STALE: Cell<bool> = const { Cell::new(false) };
    static LOOKING_SOON: Cell<bool> = const { Cell::new(false) };
    static HELD: Cell<bool> = const { Cell::new(false) };
    static ON_HELD: RefCell<Vec<HeldListener>> = const { RefCell::new(Vec::new()) };
    /// systemd tells of changes to falcond's unit.
    static FOLLOWED: Cell<bool> = const { Cell::new(false) };
}

/// Turbo switched back and forth by a measurement: until this is dropped, no
/// surface follows it, and none takes the switches for someone else's.
#[must_use = "Turbo is followed again once this is dropped"]
pub struct Hold(());

impl Hold {
    /// Stop following Turbo until the returned value is dropped.
    pub fn new() -> Self {
        HELD.set(true);
        ON_HELD.with_borrow(|all| all.iter().for_each(|f| f(true)));
        Self(())
    }
}

/// Whether a measurement holds Turbo now.
#[must_use]
pub fn held() -> bool {
    HELD.get()
}

/// Call `f` when a measurement takes hold of Turbo and when it lets go.
pub fn connect_held(f: impl Fn(bool) + 'static) {
    ON_HELD.with_borrow_mut(|all| all.push(Box::new(f)));
}

impl Drop for Hold {
    fn drop(&mut self) {
        HELD.set(false);
        ON_HELD.with_borrow(|all| all.iter().for_each(|f| f(false)));
        refresh();
    }
}

/// Start following Turbo. Call once, from the main thread, after
/// [`crate::game_watch::start`].
pub fn start() {
    crate::game_watch::subscribe(|_| {
        refresh();
        glib::ControlFlow::Continue
    });
    glib::spawn_future_local(async {
        let mut status = bigame_core::status::follow();
        while status.changed().await.is_ok() {
            refresh();
        }
    });
    glib::spawn_future_local(async {
        loop {
            let follow = || UnitChanges::follow(bigame_core::turbo::BACKEND_UNIT);
            if let Ok(Ok(mut changes)) = gio::spawn_blocking(follow).await {
                FOLLOWED.set(true);
                refresh();
                while changes.next().await {
                    refresh();
                }
                FOLLOWED.set(false);
            }
            glib::timeout_future(POLL).await;
        }
    });
    schedule();
}

fn schedule() {
    let wait = if FOLLOWED.get() {
        POLL
    } else {
        POLL_UNFOLLOWED
    };
    glib::timeout_add_local_once(wait, || {
        refresh();
        schedule();
    });
}

/// Read it again now.
pub fn refresh() {
    if HELD.get() {
        return;
    }
    if READING.replace(true) {
        STALE.set(true);
        return;
    }
    glib::spawn_future_local(async {
        loop {
            STALE.set(false);
            let game = crate::game_watch::current();
            let read = gio::spawn_blocking(move || Standing::read(game)).await;
            if STALE.get() {
                continue;
            }
            READING.set(false);
            if let Ok(standing) = read {
                publish(&standing);
            }
            return;
        }
    });
}

fn publish(standing: &Standing) {
    if HELD.get() {
        return;
    }
    if matches!(
        standing.headline(),
        Headline::AwaitingProfile | Headline::Changing | Headline::FalcondSilent
    ) && !LOOKING_SOON.replace(true)
    {
        glib::timeout_add_local_once(SOON, || {
            LOOKING_SOON.set(false);
            refresh();
        });
    }
    CURRENT.set(Some(standing.clone()));
    LISTENERS.with_borrow(|all| {
        for listener in all {
            listener(standing);
        }
    });
}

/// The last reading, once there is one.
#[must_use]
pub fn current() -> Option<Standing> {
    CURRENT.with_borrow(Clone::clone)
}

/// Be given every reading, starting with the last one.
pub fn subscribe(listener: impl Fn(&Standing) + 'static) {
    if let Some(standing) = current() {
        listener(&standing);
    }
    LISTENERS.with_borrow_mut(|all| all.push(Box::new(listener)));
}

/// The state in one line for anyone, the same words on every surface.
#[must_use]
pub fn line(standing: &Standing) -> String {
    let game = standing
        .game
        .as_ref()
        .map_or("", |g| g.display_name.as_str());
    match standing.headline() {
        Headline::TurboOff => i18n("Turn Turbo on to use your games' profiles."),
        Headline::RestorePending => {
            let left: Vec<String> = standing.left.iter().map(tr).collect();
            still_to_restore(&left)
        }
        Headline::Changing => i18n("Waiting for confirmation"),
        Headline::ReadyWaiting => i18n("Turbo is ready. Open a game as usual."),
        Headline::AwaitingProfile => i18n("Game detected. Waiting for its profile."),
        Headline::Optimizing => match standing.profile {
            AppliedProfile::GenericProton => {
                i18n("General Proton profile applied to %s").replace("%s", game)
            }
            _ => i18n("Profile of %s applied").replace("%s", game),
        },
        Headline::GameWithoutProfile => i18n("%s is running without a profile").replace("%s", game),
        Headline::ProfileNotApplied => {
            i18n("falcond is not applying the profile of %s").replace("%s", game)
        }
        Headline::Partial(_) => i18n("General settings active. Per-game profiles unavailable."),
        Headline::FalcondSilent => i18n("Waiting for confirmation from falcond"),
        Headline::FalcondFailed => standing.service.failure().map_or_else(
            || i18n("falcond stopped unexpectedly"),
            |failure| {
                let isa = bigame_core::isa::CpuIsa::detect();
                tr(&bigame_core::turbo::explain_backend_failure(failure, &isa).title)
            },
        ),
        Headline::TurboUnreadable => i18n("Turbo's state cannot be read: systemd did not answer"),
    }
}

/// Where this state is explained: what the button that opens it says, and the
/// Optimization tab it opens. `None` where the Turbo button is the next step.
#[must_use]
pub fn explained_in(headline: Headline) -> Option<(String, &'static str)> {
    match headline {
        Headline::Optimizing => Some((i18n("See what is in effect"), "details")),
        Headline::AwaitingProfile
        | Headline::GameWithoutProfile
        | Headline::ProfileNotApplied
        | Headline::FalcondSilent
        | Headline::FalcondFailed
        | Headline::TurboUnreadable => Some((i18n("See the diagnosis"), "details")),
        Headline::Partial(_) => Some((i18n("See how to fix it"), "overview")),
        Headline::TurboOff
        | Headline::RestorePending
        | Headline::Changing
        | Headline::ReadyWaiting => None,
    }
}

/// What Turbo off has not put back, by name.
#[must_use]
pub fn still_to_restore(settings: &[String]) -> String {
    i18n("Still to be restored: %s").replace("%s", &settings.join(", "))
}

/// Why Turbo is only partly on, and what the person can do.
#[must_use]
pub fn why_partial(why: WithoutFalcond) -> String {
    match why {
        WithoutFalcond::NotInstalled => {
            i18n("falcond, which applies a profile to each game, is not installed.")
        }
        WithoutFalcond::Masked => i18n(
            "An administrator blocked falcond's service (masked). It stays blocked until they allow it.",
        ),
        WithoutFalcond::CannotRun => i18n("The installed falcond cannot run on this processor."),
    }
}
