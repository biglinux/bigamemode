//! Waiting that a signal ends, so a session returns to its caller and every
//! guard puts back what it changed.

use std::io::{PipeReader, PipeWriter};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

/// Written once per signal and never read: readable from the first one on.
static SIGNALS: OnceLock<(PipeReader, PipeWriter)> = OnceLock::new();

extern "C" fn note(_signal: libc::c_int) {
    if let Some((_, writer)) = SIGNALS.get() {
        // SAFETY: write is async-signal-safe; the byte is static and the pipe
        // stays open for the life of the process.
        unsafe { libc::write(writer.as_raw_fd(), b"!".as_ptr().cast(), 1) };
    }
}

/// Makes SIGINT, SIGTERM and SIGHUP end [`wait`] instead of the process.
/// Programs started later get the default actions back from `exec`.
pub fn catch_signals() -> Result<()> {
    let pipe = std::io::pipe()?;
    SIGNALS.get_or_init(|| pipe);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: `note` has the signature of a handler and calls only
        // async-signal-safe functions.
        unsafe { libc::signal(signal, note as *const () as libc::sighandler_t) };
    }
    Ok(())
}

/// Whether a signal asked the session to end.
pub fn pending() -> bool {
    wait(None, Some(Duration::ZERO)).is_err()
}

/// Waits until `fd` is readable (`true`) or `timeout` passes (`false`).
///
/// # Errors
/// A signal asked the session to end.
pub fn wait(fd: Option<BorrowedFd<'_>>, timeout: Option<Duration>) -> Result<bool> {
    let deadline = timeout.map(|t| Instant::now() + t);
    let watch = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // poll ignores a negative descriptor.
    let mut watched = [
        watch(SIGNALS.get().map_or(-1, |(reader, _)| reader.as_raw_fd())),
        watch(fd.map_or(-1, |fd| fd.as_raw_fd())),
    ];
    loop {
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let milliseconds = left.map_or(-1, |left| {
            i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
        });
        // SAFETY: `watched` is a valid array of two entries.
        let ready = unsafe { libc::poll(watched.as_mut_ptr(), 2, milliseconds) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        if watched[0].revents != 0 {
            bail!("interrupted");
        }
        if watched[1].revents != 0 {
            return Ok(true);
        }
        if left.is_some_and(|left| left.is_zero()) {
            return Ok(false);
        }
    }
}

pub fn pause(duration: Duration) -> Result<()> {
    wait(None, Some(duration)).map(drop)
}

/// Asks `done` once per `interval` until it is, or `timeout` passes (`false`).
pub fn until(
    timeout: Duration,
    interval: Duration,
    mut done: impl FnMut() -> bool,
) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    while !done() {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        pause(interval)?;
    }
    Ok(true)
}
