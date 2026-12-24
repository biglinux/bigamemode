//! The game information the library shows, and when it is asked for again.
//!
//! What is kept is read once, off the main thread, and shown at once; the
//! library never waits for a network. A pass ([`request`]) asks the sources
//! only for what aged past what each allows, in a worker thread, and only
//! when it may: the setting is on, the library is on screen (the page asks),
//! and no game is running. A game that starts stops a pass between two
//! requests ([`stop`]); nothing is asked while it runs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk4::{gio, glib};

use bigame_core::error::UserError;
use bigame_core::game_info::{Change, GameRef, Snapshot, Source, Wants};

use crate::i18n::{N_, i18n};

type Listener = Box<dyn Fn(&Rc<Snapshot>, &[Change]) -> glib::ControlFlow>;

thread_local! {
    static SNAPSHOT: RefCell<Rc<Snapshot>> = RefCell::new(Rc::new(Snapshot::default()));
    static LOADED: Cell<bool> = const { Cell::new(false) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    /// The pass running, by its stop flag.
    static RUNNING: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    /// Whether what was downloaded is removed once the pass running ends.
    static CLEAR_AFTER: Cell<bool> = const { Cell::new(false) };
    /// How many removals of what was downloaded are running.
    static CLEARING: Cell<u32> = const { Cell::new(0) };
    /// The games of an update asked for while a stopped pass or a removal
    /// was ending; it runs after them.
    static NEXT: RefCell<Option<Vec<GameRef>>> = const { RefCell::new(None) };
    static WATCHING: Cell<bool> = const { Cell::new(false) };
    /// The library's games, as the library page last asked about them.
    static LIBRARY: RefCell<Vec<GameRef>> = const { RefCell::new(Vec::new()) };
}

/// What is known now (empty until the kept information is read).
#[must_use]
pub fn snapshot() -> Rc<Snapshot> {
    SNAPSHOT.with(|s| Rc::clone(&s.borrow()))
}

/// Be told whenever what is known changes, with the anti-cheat changes a
/// new list brought, until the listener returns
/// [`glib::ControlFlow::Break`].
pub fn subscribe(f: impl Fn(&Rc<Snapshot>, &[Change]) -> glib::ControlFlow + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Box::new(f)));
}

fn publish(snap: Snapshot, changes: &[Change]) {
    let snap = Rc::new(snap);
    SNAPSHOT.with(|s| *s.borrow_mut() = Rc::clone(&snap));
    LISTENERS.with(|l| l.borrow_mut().retain(|f| f(&snap, changes).is_continue()));
}

/// Read what is kept, once, off the main thread.
pub fn load() {
    watch_games();
    if LOADED.with(|l| l.replace(true)) {
        return;
    }
    glib::spawn_future_local(async move {
        if let Ok(snap) = gio::spawn_blocking(Snapshot::load).await {
            publish(snap, &[]);
        }
    });
}

/// What the settings let a pass ask for.
#[must_use]
pub fn wants() -> Wants {
    let s = crate::settings::load();
    if !s.game_info_online {
        return Wants::default();
    }
    Wants {
        protondb: s.show_linux_rating,
        anticheat: s.show_anticheat,
        players: s.show_players,
        now: false,
    }
}

/// Whether `settings` let a pass ask for anything.
#[must_use]
pub const fn wants_any(settings: &crate::settings::Settings) -> bool {
    settings.game_info_online
        && (settings.show_linux_rating || settings.show_anticheat || settings.show_players)
}

/// The library's games, as the library page last listed them.
pub fn set_library(games: Vec<GameRef>) {
    LIBRARY.with(|l| *l.borrow_mut() = games);
}

/// Ask about every game of the library again, whatever the age of what is
/// kept ("Update"). Returns whether the sources are being asked.
pub async fn update_library() -> bool {
    let mut games = LIBRARY.with(|l| l.borrow().clone());
    if games.is_empty() {
        // The library page was not opened yet.
        games = gio::spawn_blocking(|| {
            let found = bigame_core::games::detect_all();
            found.iter().map(GameRef::of).collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        set_library(games.clone());
    }
    request(games, true)
}

/// Why asking now brings nothing new, or not all of it.
pub fn why_not() -> Option<String> {
    let wants = wants();
    if !wants.any() {
        return Some(i18n("Online game information is off in Settings"));
    }
    if crate::game_watch::current().is_some() {
        return Some(i18n("Game information is updated only while no game runs"));
    }
    if RUNNING.with(|r| r.borrow().is_some()) {
        return Some(i18n("Game information is already being updated"));
    }
    let now = bigame_core::unix_now();
    let snapshot = snapshot();
    let resting: Vec<&str> = [
        (wants.protondb, Source::Protondb, "ProtonDB"),
        (wants.anticheat, Source::Anticheat, "AreWeAntiCheatYet"),
        (wants.players, Source::Steam, "Steam"),
    ]
    .into_iter()
    .filter(|(wanted, source, _)| *wanted && snapshot.store.resting(*source, now))
    .map(|(.., name)| name)
    .collect();
    (!resting.is_empty()).then(|| {
        i18n("%s did not answer and is asked again later").replace("%s", &resting.join(", "))
    })
}

/// Ask the sources about `games`, if a pass may run now and none is;
/// `now`: whatever the age of what is kept. Returns whether one runs.
pub fn request(games: Vec<GameRef>, now: bool) -> bool {
    let wants = Wants { now, ..wants() };
    if games.is_empty() || crate::game_watch::current().is_some() {
        return false;
    }
    let clearing = CLEARING.with(Cell::get) > 0;
    let ending = RUNNING.with(|r| r.borrow().as_ref().map(|s| s.load(Ordering::Relaxed)));
    if clearing || ending.is_some() {
        if now && (clearing || ending == Some(true)) {
            NEXT.with(|n| *n.borrow_mut() = Some(games));
        }
        return true;
    }
    let stop = Arc::new(AtomicBool::new(false));
    RUNNING.with(|r| *r.borrow_mut() = Some(Arc::clone(&stop)));
    glib::spawn_future_local(async move {
        let flag = Arc::clone(&stop);
        let pass =
            gio::spawn_blocking(move || bigame_core::game_info::refresh(&games, wants, &flag))
                .await;
        RUNNING.with(|r| r.borrow_mut().take());
        if CLEAR_AFTER.with(|c| c.replace(false)) {
            if let Err(e) = remove_downloaded().await {
                tracing::warn!(target: "game_info", error = %format!("{e:#}"), "the game information could not be cleared");
            }
        } else if let Ok((snap, done)) = pass {
            for c in &done.changes {
                tracing::info!(target: "game_info", game = %c.title, before = ?c.before, after = ?c.after, "a game's anti-cheat status changed in the list");
            }
            // A pass stopped for a game still keeps what it learnt.
            publish(snap, &done.changes);
        }
        request_next();
    });
    true
}

/// Run the update that waited, once nothing is ending.
fn request_next() {
    if CLEARING.with(Cell::get) == 0
        && RUNNING.with(|r| r.borrow().is_none())
        && let Some(games) = NEXT.with(|n| n.borrow_mut().take())
    {
        request(games, true);
    }
}

/// Stop the pass running, between two requests.
pub fn stop() {
    RUNNING.with(|r| {
        if let Some(flag) = r.borrow().as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    });
}

/// Forget everything downloaded, and show what is left (nothing but what
/// this machine says). A pass running saves what it holds as it ends, so it
/// is stopped and what it kept goes too.
///
/// # Errors
/// Returns why it stays.
pub async fn clear() -> anyhow::Result<()> {
    NEXT.with(|n| n.borrow_mut().take());
    if RUNNING.with(|r| r.borrow().is_some()) {
        CLEAR_AFTER.with(|c| c.set(true));
        stop();
    }
    let cleared = remove_downloaded().await;
    request_next();
    cleared
}

async fn remove_downloaded() -> anyhow::Result<()> {
    CLEARING.with(|c| c.set(c.get() + 1));
    let cleared = gio::spawn_blocking(|| {
        let r = bigame_core::game_info::clear();
        (r, Snapshot::load())
    })
    .await;
    CLEARING.with(|c| c.set(c.get() - 1));
    let (cleared, snap) = cleared.map_err(|_| UserError::plain(N_("the worker thread stopped")))?;
    publish(snap, &[]);
    cleared
}

/// A game that starts stops a pass.
fn watch_games() {
    if WATCHING.with(|w| w.replace(true)) {
        return;
    }
    crate::game_watch::subscribe(|game| {
        if game.is_some() {
            stop();
        }
        glib::ControlFlow::Continue
    });
}
