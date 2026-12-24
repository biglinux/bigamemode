//! D-Bus integration with `PowerProfiles` and falcond status daemons.

use crate::bus::{SYSTEM, SharedBus};

// ── PowerProfiles ───────────────────────────────────────────────────────────

/// Proxy for power-profiles-daemon, or `tuned-ppd` in its place.
#[zbus::proxy(
    interface = "org.freedesktop.UPower.PowerProfiles",
    default_service = "org.freedesktop.UPower.PowerProfiles",
    default_path = "/org/freedesktop/UPower/PowerProfiles"
)]
trait PowerProfiles {
    /// Current active power profile.
    #[zbus(property)]
    fn active_profile(&self) -> zbus::Result<String>;

    /// Set the active power profile.
    #[zbus(property)]
    fn set_active_profile(&self, profile: &str) -> zbus::Result<()>;

    /// All profiles the daemon offers, as a list of property dictionaries.
    #[zbus(property)]
    fn profiles(
        &self,
    ) -> zbus::Result<Vec<std::collections::HashMap<String, zbus::zvariant::OwnedValue>>>;
}

/// Get current power profile (blocking).
///
/// Returns "balanced", "performance", or "power-saver".
/// Returns `None` if daemon is unavailable.
#[must_use]
pub fn power_profile_get() -> Option<String> {
    SYSTEM
        .with(|c| PowerProfilesProxyBlocking::new(c)?.active_profile())
        .ok()
}

/// Set power profile (blocking).
///
/// Valid values are whatever [`power_profiles_available`] reports — typically
/// "balanced", "performance", "power-saver". Returns `false` when the write did
/// not happen, which callers must treat as a failure rather than ignoring.
#[must_use]
pub fn power_profile_set(profile: &str) -> bool {
    SYSTEM
        .with(|c| PowerProfilesProxyBlocking::new(c)?.set_active_profile(profile))
        .is_ok()
}

/// Whether no service keeps a power profile on this machine: none runs, and
/// the bus can start none. A bus that does not answer says neither.
#[must_use]
pub fn power_profiles_gone() -> bool {
    power_profiles_gone_from(&SYSTEM)
}

fn power_profiles_gone_from(bus: &SharedBus) -> bool {
    const NAME: &str = "org.freedesktop.UPower.PowerProfiles";
    bus.with(|c| {
        let bus = zbus::blocking::fdo::DBusProxy::new(c)?;
        let is_running = bus.name_has_owner(zbus::names::BusName::try_from(NAME)?)?;
        let can_start = bus.list_activatable_names()?;
        Ok(!is_running && !can_start.iter().any(|name| name.as_str() == NAME))
    })
    .unwrap_or(false)
}

/// Profile names power-profiles-daemon offers on this machine.
///
/// Returns an empty list when the daemon is unreachable. Never assume the usual
/// three exist: on some platforms `performance` is absent entirely.
#[must_use]
pub fn power_profiles_available() -> Vec<String> {
    let profiles = SYSTEM
        .with(|c| PowerProfilesProxyBlocking::new(c)?.profiles())
        .unwrap_or_default();
    profiles
        .iter()
        .filter_map(|dict| {
            let v = dict.get("Profile")?;
            <&str>::try_from(v).ok().map(str::to_owned)
        })
        .collect()
}

/// Whether a well-known name currently has an owner on the system bus.
///
/// Used to tell "the service is installed but not running" apart from "the
/// feature does not exist here": the two have different fixes.
#[must_use]
pub fn system_service_running(name: &str) -> bool {
    let Ok(name) = zbus::names::BusName::try_from(name) else {
        return false;
    };
    SYSTEM
        .with(|c| Ok(zbus::blocking::fdo::DBusProxy::new(c)?.name_has_owner(name.clone())?))
        .unwrap_or(false)
}

/// Whether the system bus can start service `name` on demand (a D-Bus
/// activation file names it). Asking does not start it.
#[must_use]
pub fn system_service_activatable(name: &str) -> bool {
    SYSTEM
        .with(|c| Ok(zbus::blocking::fdo::DBusProxy::new(c)?.list_activatable_names()?))
        .is_ok_and(|names| names.iter().any(|n| n.as_str() == name))
}

// ── Falcond status D-Bus service ────────────────────────────────────────────

/// D-Bus service that broadcasts `falcond` status changes on the session bus.
///
/// Bus name   : `com.biglinux.BiGameMode1` (session)
/// Object path: `/com/biglinux/BiGameMode/Falcond`
/// Interface  : `com.biglinux.BiGameMode.Falcond`
///
/// External tools (scripts, shell widgets, monitors) can subscribe to the
/// `StatusChanged` signal instead of polling falcond's status file.
pub mod service {
    use zbus::object_server::SignalEmitter;

    const BUS_NAME: &str = "com.biglinux.BiGameMode1";
    const OBJECT_PATH: &str = "/com/biglinux/BiGameMode/Falcond";

    struct FalcondIface;

    #[zbus::interface(name = "com.biglinux.BiGameMode.Falcond")]
    impl FalcondIface {
        /// Return current falcond status (raw key-value text).
        #[expect(clippy::unused_self, reason = "zbus interface methods take &self")]
        fn get_status(&self) -> String {
            crate::status::Published::newest()
                .map(|p| p.text)
                .unwrap_or_default()
        }

        /// Emitted when falcond's status changes.
        #[zbus(signal)]
        async fn status_changed(ctx: &SignalEmitter<'_>, content: &str) -> zbus::Result<()>;
    }

    /// Async service loop: register on the session bus, follow falcond's status, emit signals.
    async fn run() -> zbus::Result<()> {
        let conn = zbus::connection::Builder::session()?
            .name(BUS_NAME)?
            .serve_at(OBJECT_PATH, FalcondIface)?
            .build()
            .await?;

        tracing::info!("falcond D-Bus status service registered as {BUS_NAME}");

        let mut status = crate::status::follow();
        loop {
            if status.changed().await.is_err() {
                return Ok(());
            }
            let content = status.borrow_and_update().clone();

            let iface_ref = conn
                .object_server()
                .interface::<_, FalcondIface>(OBJECT_PATH)
                .await;
            let Ok(iface) = iface_ref else {
                continue;
            };
            if let Err(e) = FalcondIface::status_changed(iface.signal_emitter(), &content).await {
                tracing::debug!("falcond status not announced on the session bus: {e}");
            }
        }
    }

    /// Spawn the falcond D-Bus status service in a background thread.
    ///
    /// Non-blocking: returns immediately. The service runs for the process lifetime.
    /// Silently exits if the session bus is unavailable (headless/tty environments).
    pub fn start() {
        let service = std::thread::Builder::new()
            .name("bigame-dbus-service".into())
            .spawn(|| {
                // One status-file rebroadcast needs no worker pool: a
                // multi-thread runtime would start one worker per CPU.
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(r) => r,
                    Err(e) => {
                        tracing::error!("D-Bus service: failed to create tokio runtime: {e}");
                        return;
                    }
                };
                rt.block_on(async {
                    if let Err(e) = run().await {
                        // Not an error in headless/tty environments where no session bus exists.
                        tracing::debug!("falcond D-Bus status service exited: {e}");
                    }
                });
            });
        if let Err(e) = service {
            tracing::error!("D-Bus service: failed to start its thread: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::tests::PrivateBus;
    use zbus::blocking::{Connection, connection::Builder};

    #[test]
    fn a_bus_that_does_not_answer_is_no_missing_service() {
        static ADDRESS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        fn open() -> zbus::Result<Connection> {
            Builder::address(ADDRESS.get().expect("set below").as_str())?.build()
        }
        let dir = tempfile::tempdir().unwrap();
        let without_it = PrivateBus::start(&dir.path().join("bus"));
        ADDRESS.set(without_it.address()).unwrap();
        assert!(power_profiles_gone_from(&SharedBus::new(open)));
        drop(without_it);
        assert!(!power_profiles_gone_from(&SharedBus::new(open)));
    }
}
