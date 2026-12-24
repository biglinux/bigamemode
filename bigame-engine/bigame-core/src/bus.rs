//! The D-Bus connections this process keeps.
//!
//! One connection per bus, opened on first use and shared: a new connection
//! is a new authentication, and some readings are taken every few seconds. A
//! connection that broke is opened again on the next call, so an application
//! that started before the bus, or outlived a restart of it, recovers alone.

use std::sync::{Mutex, PoisonError};

use zbus::blocking::Connection;

/// A shared connection to one bus.
pub struct SharedBus {
    open: fn() -> zbus::Result<Connection>,
    /// Held only to copy or replace the handle, never across a call.
    current: Mutex<Option<Connection>>,
}

/// The system bus.
pub static SYSTEM: SharedBus = SharedBus::new(Connection::system);

/// The session bus.
pub static SESSION: SharedBus = SharedBus::new(Connection::session);

impl SharedBus {
    pub(crate) const fn new(open: fn() -> zbus::Result<Connection>) -> Self {
        Self {
            open,
            current: Mutex::new(None),
        }
    }

    /// Run `call` on the shared connection, once more on a new one if the
    /// connection turns out to be broken.
    ///
    /// `call` may therefore run twice: it only reads, or sets a value that
    /// setting again does not change. It may be called from inside a Tokio
    /// runtime, where zbus's blocking API would panic: the call then runs on
    /// a thread of its own.
    ///
    /// # Errors
    /// Returns the error of `call`, or of opening the connection.
    pub fn with<T: Send>(
        &self,
        call: impl Fn(&Connection) -> zbus::Result<T> + Send,
    ) -> zbus::Result<T> {
        if tokio::runtime::Handle::try_current().is_err() {
            return self.with_blocking(call);
        }
        std::thread::scope(|scope| {
            scope
                .spawn(|| self.with_blocking(call))
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }

    fn with_blocking<T>(&self, call: impl Fn(&Connection) -> zbus::Result<T>) -> zbus::Result<T> {
        let connection = self.connection()?;
        match call(&connection) {
            Err(e) if is_broken(&e) => {
                tracing::info!(error = %e, "a D-Bus connection broke; opening it again");
                *self.lock() = None;
                call(&self.connection()?)
            }
            result => result,
        }
    }

    fn connection(&self) -> zbus::Result<Connection> {
        if let Some(connection) = &*self.lock() {
            return Ok(connection.clone());
        }
        let opened = (self.open)()?;
        Ok(self.lock().get_or_insert(opened).clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Connection>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether `error` says the connection itself is gone, rather than what was
/// asked over it.
fn is_broken(error: &zbus::Error) -> bool {
    match error {
        zbus::Error::InputOutput(_) => true,
        zbus::Error::FDO(inner) => {
            matches!(&**inner, zbus::fdo::Error::ZBus(cause) if is_broken(cause))
        }
        _ => false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::OnceLock;

    static SOCKET: OnceLock<PathBuf> = OnceLock::new();

    fn open_private() -> zbus::Result<Connection> {
        let socket = SOCKET.get().expect("the test names its socket first");
        zbus::blocking::connection::Builder::address(
            format!("unix:path={}", socket.display()).as_str(),
        )?
        .build()
    }

    /// A `dbus-daemon` of the test's own, ended with it.
    pub(crate) struct PrivateBus {
        socket: PathBuf,
        daemon: Child,
    }

    impl PrivateBus {
        pub(crate) fn start(socket: &Path) -> Self {
            let _ = std::fs::remove_file(socket);
            let daemon = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--nopidfile"])
                .arg(format!("--address=unix:path={}", socket.display()))
                .stderr(Stdio::null())
                .spawn()
                .expect("dbus-daemon is part of the dbus package");
            for _ in 0..200 {
                if std::os::unix::net::UnixStream::connect(socket).is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Self {
                socket: socket.to_owned(),
                daemon,
            }
        }

        pub(crate) fn address(&self) -> String {
            format!("unix:path={}", self.socket.display())
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    fn bus_id(connection: &Connection) -> zbus::Result<String> {
        let reply = connection.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetId",
            &(),
        )?;
        reply.body().deserialize()
    }

    #[test]
    fn a_bus_that_comes_late_or_restarts_is_reached() {
        let dir = tempfile::tempdir().unwrap();
        SOCKET.set(dir.path().join("bus")).unwrap();
        let socket = SOCKET.get().unwrap();
        let shared = SharedBus::new(open_private);

        assert!(shared.with(bus_id).is_err(), "no bus yet");
        let first = PrivateBus::start(socket);
        let id = shared.with(bus_id).expect("the bus is there now");

        drop(first);
        assert!(shared.with(bus_id).is_err(), "the bus is gone");
        let second = PrivateBus::start(socket);
        let after = shared.with(bus_id).expect("the restarted bus is reached");
        assert_ne!(id, after);

        let runtime = tokio::runtime::Runtime::new().unwrap();
        let inside = runtime.block_on(async { shared.with(bus_id) });
        assert_eq!(inside.unwrap(), after);
        drop(second);
    }
}
