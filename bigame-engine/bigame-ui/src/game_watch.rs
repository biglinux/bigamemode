//! Which game is running, for everything in the UI that cares.
//!
//! One watcher for the whole application, alive for as long as the
//! application is (it keeps running in the background with its window
//! closed). Home shows the game; the profile offer asks about it.
//!
//! Event first, poll second. falcond's status changes whenever it activates
//! or drops a profile, and its generic Proton profile matches any Windows
//! game, so following it catches most games the moment they start. A slow poll
//! catches the rest (native games falcond has no profile for). Each check is
//! one fork-free `/proc` walk, about 9 ms.
//!
//! While a game runs, its exit is an event too: a pidfd of the game's
//! process becomes readable when it exits. The poll then only looks for a
//! second game, once a minute, so the game has the machine.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::gio;
use gtk4::glib;

use bigame_core::running::GameIdentity;

/// How often to look when nothing has signalled a change.
const POLL: std::time::Duration = std::time::Duration::from_secs(5);

/// How often to look while a game is known: the game should have the
/// machine, and a look walks `/proc`. Its exit is caught at once by its
/// pidfd, or falcond dropping its profile; this is for what neither says.
const POLL_PLAYING: std::time::Duration = std::time::Duration::from_secs(60);

/// Returns [`glib::ControlFlow::Break`] to stop listening.
type Listener = Box<dyn Fn(Option<&GameIdentity>) -> glib::ControlFlow>;

#[derive(Default)]
struct Watch {
    current: RefCell<Option<GameIdentity>>,
    listeners: RefCell<Vec<Listener>>,
    checking: std::cell::Cell<bool>,
    /// Asked again while a check was under way.
    stale: std::cell::Cell<bool>,
    /// The next look, counted from the end of the last.
    next: RefCell<Option<glib::SourceId>>,
    started: std::cell::Cell<bool>,
    /// The pid whose exit is watched, and the source that watches it. The
    /// source owns the pidfd: removing it closes the descriptor.
    exit: RefCell<Option<(u32, glib::SourceId)>>,
}

thread_local! {
    static WATCH: Rc<Watch> = Rc::new(Watch::default());
}

/// Start watching. Idempotent; call from the main thread.
pub fn start() {
    WATCH.with(|watch| {
        if watch.started.replace(true) {
            return;
        }
        glib::spawn_future_local(async {
            let mut status = bigame_core::status::follow();
            while status.changed().await.is_ok() {
                check();
            }
        });
        glib::idle_add_local_once(check);
    });
}

/// Look again after [`POLL`], or [`POLL_PLAYING`] while a game is known.
fn schedule(watch: &Watch) {
    let wait = if watch.current.borrow().is_some() {
        POLL_PLAYING
    } else {
        POLL
    };
    let source = glib::timeout_add_local_once(wait, || {
        WATCH.with(|w| w.next.borrow_mut().take());
        check();
    });
    if let Some(earlier) = watch.next.replace(Some(source)) {
        earlier.remove();
    }
}

/// Look now.
pub fn check() {
    WATCH.with(|watch| {
        if watch.checking.replace(true) {
            watch.stale.set(true);
            return;
        }
        let watch = Rc::clone(watch);
        glib::spawn_future_local(async move {
            let found = loop {
                watch.stale.set(false);
                let found = gio::spawn_blocking(bigame_core::running::detect)
                    .await
                    .ok()
                    .flatten();
                if !watch.stale.get() {
                    break found;
                }
            };
            watch.checking.set(false);
            let previous = watch.current.borrow().clone();
            let (found, changed) = merge(previous.as_ref(), found);
            if !changed {
                schedule(&watch);
                return;
            }
            match (&found, &previous) {
                (Some(g), Some(p)) if p.pid == g.pid => {
                    tracing::debug!(pid = g.pid, graphics = ?g.graphics, card = ?g.render_card, "game updated");
                }
                (Some(g), _) => {
                    tracing::info!(game = %g.display_name, process = %g.process_name, pid = g.pid, "game detected");
                }
                (None, _) => tracing::info!("game no longer running"),
            }
            watch_exit(&watch, found.as_ref().map(|g| g.pid));
            *watch.current.borrow_mut() = found;
            schedule(&watch);
            let current = watch.current.borrow();
            watch
                .listeners
                .borrow_mut()
                .retain(|listener| listener(current.as_ref()).is_continue());
        });
    });
}

/// Watch process `pid` exit (none: stop watching): when it does, look again
/// at once.
fn watch_exit(watch: &Watch, pid: Option<u32>) {
    let mut exit = watch.exit.borrow_mut();
    if exit.as_ref().map(|(p, _)| *p) == pid {
        return;
    }
    if let Some((_, source)) = exit.take() {
        source.remove();
    }
    let Some(pid) = pid else {
        return;
    };
    let Some(fd) = bigame_core::processes::exit_watch(pid) else {
        return;
    };
    let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
    let source = glib::unix_fd_add_local(raw, glib::IOCondition::IN, move |_, _| {
        // Owned here: dropped, and closed, with the source.
        let _ = &fd;
        WATCH.with(|w| *w.exit.borrow_mut() = None);
        check();
        glib::ControlFlow::Break
    });
    *exit = Some((pid, source));
}

/// What the watch holds after a check found `found`, and whether that is a
/// change to pass on.
///
/// A game caught the moment it starts has not mapped its graphics DLLs nor
/// submitted GPU work yet; learning either later is a change. The card it
/// renders on, once learned, is kept when a later check of the same process
/// cannot tell.
fn merge(
    current: Option<&GameIdentity>,
    mut found: Option<GameIdentity>,
) -> (Option<GameIdentity>, bool) {
    if let (Some(cur), Some(new)) = (current, found.as_mut())
        && cur.pid == new.pid
        && new.render_card.is_none()
    {
        new.render_card.clone_from(&cur.render_card);
    }
    let key = |g: Option<&GameIdentity>| g.map(|g| (g.pid, g.graphics, g.render_card.clone()));
    let changed = key(current) != key(found.as_ref());
    (found, changed)
}

/// The game running now, if any.
#[must_use]
pub fn current() -> Option<GameIdentity> {
    WATCH.with(|w| w.current.borrow().clone())
}

/// Be told whenever the running game changes, starting with the current one,
/// until the listener returns [`glib::ControlFlow::Break`].
pub fn subscribe(listener: impl Fn(Option<&GameIdentity>) -> glib::ControlFlow + 'static) {
    WATCH.with(|watch| {
        if listener(watch.current.borrow().as_ref()).is_continue() {
            watch.listeners.borrow_mut().push(Box::new(listener));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bigame_core::running::{Graphics, Runtime};

    fn game(pid: u32, graphics: Graphics, card: Option<&str>) -> GameIdentity {
        GameIdentity {
            display_name: "Shadow of the Tomb Raider".into(),
            steam_app_id: Some("750920".into()),
            install_path: None,
            compatdata_path: None,
            pid,
            process_name: "SOTTR.exe".into(),
            executable: "SOTTR.exe".into(),
            runtime: Runtime::Proton("proton_10".into()),
            graphics,
            render_card: card.map(Into::into),
            tree: Vec::new(),
        }
    }

    #[test]
    fn the_render_card_learned_after_the_game_is_passed_on_and_kept() {
        // Caught at falcond's event: no DLLs mapped, no GPU work yet.
        let (first, changed) = merge(None, Some(game(7, Graphics::Unknown, None)));
        assert!(changed);
        let (graphics, changed) = merge(first.as_ref(), Some(game(7, Graphics::Dxvk, None)));
        assert!(changed);
        // The GPU work shows which card it renders on.
        let (card, changed) = merge(
            graphics.as_ref(),
            Some(game(7, Graphics::Dxvk, Some("card1"))),
        );
        assert!(changed, "a render card learned later is a change");
        assert_eq!(card.as_ref().unwrap().render_card.as_deref(), Some("card1"));
        // A later check that cannot tell keeps it, and is no change.
        let (kept, changed) = merge(card.as_ref(), Some(game(7, Graphics::Dxvk, None)));
        assert!(!changed);
        assert_eq!(kept.unwrap().render_card.as_deref(), Some("card1"));
        // Another process starts with nothing known.
        let (next, changed) = merge(card.as_ref(), Some(game(8, Graphics::Dxvk, None)));
        assert!(changed);
        assert_eq!(next.unwrap().render_card, None);
        assert!(merge(card.as_ref(), None).1);
    }
}
