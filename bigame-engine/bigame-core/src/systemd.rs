//! systemd's D-Bus API, as far as Big Game Mode needs it.
//!
//! Shared by the unprivileged UI, which only reads unit state (systemd allows
//! any local user to), and the root helper, which also starts, stops, enables
//! and disables the one unit it controls. Talking D-Bus rather than running
//! `systemctl` means no process is spawned and no argument reaches a shell.

use std::time::{Duration, SystemTime};

use zbus::zvariant::OwnedObjectPath;

/// What changed on disk: the kind of change, the file and its target.
type UnitFileChanges = Vec<(String, String, String)>;

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
pub trait Manager {
    #[zbus(name = "StartUnit")]
    fn start_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(name = "StopUnit")]
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(name = "RestartUnit")]
    fn restart_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    /// Restart the unit in one job, or do nothing if it is not running.
    #[zbus(name = "TryRestartUnit")]
    fn try_restart_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(name = "EnableUnitFiles")]
    fn enable_unit_files(
        &self,
        files: &[&str],
        runtime: bool,
        force: bool,
    ) -> zbus::Result<(bool, UnitFileChanges)>;
    #[zbus(name = "DisableUnitFiles")]
    fn disable_unit_files(&self, files: &[&str], runtime: bool) -> zbus::Result<UnitFileChanges>;
    #[zbus(name = "Reload")]
    fn reload(&self) -> zbus::Result<()>;
    #[zbus(name = "GetUnitFileState")]
    fn get_unit_file_state(&self, file: &str) -> zbus::Result<String>;
    /// The unit, if systemd has it loaded.
    #[zbus(name = "GetUnit")]
    fn get_unit(&self, name: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(name = "LoadUnit")]
    fn load_unit(&self, name: &str) -> zbus::Result<OwnedObjectPath>;
    #[zbus(name = "KillUnit")]
    fn kill_unit(&self, name: &str, whom: &str, signal: i32) -> zbus::Result<()>;
    /// Clear a unit's `failed` state and its start-rate counter, as
    /// `systemctl reset-failed` does.
    #[zbus(name = "ResetFailedUnit")]
    fn reset_failed_unit(&self, name: &str) -> zbus::Result<()>;
    /// Ask for signals: systemd sends them only while some client does.
    #[zbus(name = "Subscribe")]
    fn subscribe(&self) -> zbus::Result<()>;
    /// When the running kernel started, in microseconds of Unix time; set
    /// once per boot.
    #[zbus(property, name = "KernelTimestamp")]
    fn kernel_timestamp(&self) -> zbus::Result<u64>;
    /// A job left the queue: `done`, `failed`, `canceled`, `timeout`,
    /// `dependency` or `skipped`.
    #[zbus(signal, name = "JobRemoved")]
    fn job_removed(
        &self,
        id: u32,
        job: OwnedObjectPath,
        unit: String,
        result: String,
    ) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Unit",
    default_service = "org.freedesktop.systemd1"
)]
pub trait Unit {
    #[zbus(property, name = "ActiveState")]
    fn active_state(&self) -> zbus::Result<String>;
    #[zbus(property, name = "SubState")]
    fn sub_state(&self) -> zbus::Result<String>;
    /// Identifies one run of the unit: a new one at every start, automatic
    /// restarts included; empty when it never ran.
    #[zbus(property, name = "InvocationID")]
    fn invocation_id(&self) -> zbus::Result<Vec<u8>>;
}

#[zbus::proxy(
    interface = "org.freedesktop.systemd1.Service",
    default_service = "org.freedesktop.systemd1"
)]
pub trait Service {
    /// Automatic restarts since the service was last started on request.
    #[zbus(property, name = "NRestarts")]
    fn n_restarts(&self) -> zbus::Result<u32>;
    /// How the service last ended: `success`, `exit-code`, `signal`,
    /// `core-dump`, `start-limit-hit`, `timeout`, …
    #[zbus(property, name = "Result")]
    fn result(&self) -> zbus::Result<String>;
    /// How the main process last ended: a `waitid()` code, `CLD_*`.
    #[zbus(property, name = "ExecMainCode")]
    fn exec_main_code(&self) -> zbus::Result<i32>;
    /// The main process's exit status, or the signal that ended it.
    #[zbus(property, name = "ExecMainStatus")]
    fn exec_main_status(&self) -> zbus::Result<i32>;
    #[zbus(property, name = "MainPID")]
    fn main_pid(&self) -> zbus::Result<u32>;
    /// When the main process started, in microseconds of `CLOCK_REALTIME`.
    #[zbus(property, name = "ExecMainStartTimestamp")]
    fn exec_main_start_timestamp(&self) -> zbus::Result<u64>;
    /// The same moment in microseconds of `CLOCK_MONOTONIC`.
    #[zbus(property, name = "ExecMainStartTimestampMonotonic")]
    fn exec_main_start_timestamp_monotonic(&self) -> zbus::Result<u64>;
}

/// `waitid()` codes systemd reports in `ExecMainCode`.
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
const CLD_DUMPED: i32 = 3;

/// How a service's main process last ended, as systemd reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRun {
    /// `Result`: `success`, `exit-code`, `signal`, `core-dump`,
    /// `start-limit-hit`, …
    pub result: String,
    /// `ExecMainCode`: `CLD_EXITED` (1), `CLD_KILLED` (2), `CLD_DUMPED` (3),
    /// or 0 when no process has run.
    pub main_code: i32,
    /// `ExecMainStatus`: the exit status, or the signal for 2 and 3.
    pub main_status: i32,
    /// `NRestarts`: automatic restarts since the last start on request.
    pub restarts: u32,
    /// `MainPID`: the main process, or 0 when none runs.
    pub main_pid: u32,
    /// When the main process last started; `None` when it never did.
    pub started_at: Option<SystemTime>,
}

/// Why a service last failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Ended by `SIGILL`: the processor met an instruction it does not have
    /// (a binary built for a newer CPU), or, rarely, corrupt code.
    IllegalInstruction,
    /// Ended by another signal (`SIGSEGV`, `SIGABRT`, …).
    Signal(i32),
    /// Exited with a non-zero status.
    ExitCode(i32),
    /// Something else systemd names in `Result` (`timeout`, `resources`, …).
    Other(String),
}

impl ServiceRun {
    /// Why the service last failed, or `None` if its last run did not fail.
    ///
    /// `ExecMainCode` and `ExecMainStatus` outlive the failure they describe:
    /// `systemctl reset-failed` sets `Result` back to `success` and leaves
    /// them. Only a `Result` other than `success` makes them current.
    #[must_use]
    pub fn failure(&self) -> Option<Failure> {
        if self.result.is_empty() || self.result == "success" {
            return None;
        }
        Some(match self.main_code {
            CLD_KILLED | CLD_DUMPED if self.main_status == libc::SIGILL => {
                Failure::IllegalInstruction
            }
            CLD_KILLED | CLD_DUMPED => Failure::Signal(self.main_status),
            CLD_EXITED if self.main_status != 0 => Failure::ExitCode(self.main_status),
            _ => Failure::Other(self.result.clone()),
        })
    }

    /// Whether systemd gave up restarting it: started too often too quickly.
    #[must_use]
    pub fn start_limit_hit(&self) -> bool {
        self.result == "start-limit-hit"
    }
}

impl Failure {
    /// The failure in systemd's own terms, for reports and logs:
    /// `SIGILL (illegal instruction)`, `SIGSEGV`, `exit status 1`, `timeout`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::IllegalInstruction => "SIGILL (illegal instruction)".to_owned(),
            Self::Signal(n) => signal_name(*n),
            Self::ExitCode(n) => format!("exit status {n}"),
            Self::Other(result) => result.clone(),
        }
    }
}

/// A signal's name, as systemd's journal prints it.
fn signal_name(signal: i32) -> String {
    match signal {
        libc::SIGILL => "SIGILL".into(),
        libc::SIGABRT => "SIGABRT".into(),
        libc::SIGBUS => "SIGBUS".into(),
        libc::SIGFPE => "SIGFPE".into(),
        libc::SIGKILL => "SIGKILL".into(),
        libc::SIGSEGV => "SIGSEGV".into(),
        libc::SIGTERM => "SIGTERM".into(),
        libc::SIGSYS => "SIGSYS".into(),
        n => format!("signal {n}"),
    }
}

/// The `unit_file_state` of a unit systemd finds no file for.
const NOT_FOUND: &str = "not-found";

/// A unit's state, as systemd reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitState {
    /// `enabled`, `disabled`, `masked`, `static`, … or `not-found`.
    pub unit_file_state: String,
    /// `active`, `inactive`, `failed`, `activating`, …
    pub active_state: String,
    /// The unit type's own state: `running`, `dead`, `auto-restart`, …
    pub sub_state: String,
    /// Which run of the unit this is, in hexadecimal; empty when it never
    /// ran. A different one means the unit was started again.
    pub invocation: String,
    /// How its main process last ended, for a service whose state could be
    /// read; `None` otherwise.
    pub service: Option<ServiceRun>,
}

impl UnitState {
    /// Whether the unit is running.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active_state == "active"
    }

    /// Whether the unit exists at all.
    #[must_use]
    pub fn is_installed(&self) -> bool {
        self.unit_file_state != NOT_FOUND
    }

    /// Whether nothing starts the unit at boot, as far as its files say.
    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.unit_file_state == "disabled"
    }

    /// Whether an administrator masked the unit: it cannot be started, and
    /// its links are not changed.
    #[must_use]
    pub fn is_masked(&self) -> bool {
        self.unit_file_state.starts_with("masked")
    }

    /// Whether the unit is in systemd's `failed` state.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        self.active_state == "failed"
    }

    /// Why the service last failed, if its last run failed.
    #[must_use]
    pub fn failure(&self) -> Option<Failure> {
        self.service.as_ref().and_then(ServiceRun::failure)
    }

    /// A state for a unit systemd does not know.
    fn not_found() -> Self {
        Self {
            unit_file_state: NOT_FOUND.into(),
            active_state: "inactive".into(),
            sub_state: "dead".into(),
            invocation: String::new(),
            service: None,
        }
    }
}

/// How the unit and service proxies read their properties: each one asked
/// for, when read. zbus's default cache subscribes to the object's
/// `PropertiesChanged` and fetches every property of the interface on the
/// first read — hundreds for a service — for proxies that read five between
/// them and are dropped, every ten seconds.
const UNCACHED: zbus::proxy::CacheProperties = zbus::proxy::CacheProperties::No;

/// Read a unit's state. One whose package was removed as it ran is
/// `not-found` and still active.
///
/// # Errors
/// Returns an error if systemd cannot be reached.
pub async fn unit_state(connection: &zbus::Connection, unit: &str) -> zbus::Result<UnitState> {
    let manager = ManagerProxy::new(connection).await?;
    let (unit_file_state, path) = match manager.get_unit_file_state(unit).await {
        Ok(state) => (state, manager.load_unit(unit).await?),
        Err(e) if is_missing_unit(&e) => match manager.get_unit(unit).await {
            Ok(path) => (NOT_FOUND.to_owned(), path),
            Err(e) if is_missing_unit(&e) => return Ok(UnitState::not_found()),
            Err(e) => return Err(e),
        },
        Err(e) => return Err(e),
    };
    let proxy = UnitProxy::builder(connection)
        .path(path.clone())?
        .cache_properties(UNCACHED)
        .build()
        .await?;
    let run = ServiceProxy::builder(connection)
        .path(path)?
        .cache_properties(UNCACHED)
        .build()
        .await?;
    // Asked together: one at a time, each answer wakes this process again,
    // and the window reads the state every ten seconds.
    let service = async {
        tokio::try_join!(
            run.result(),
            run.exec_main_code(),
            run.exec_main_status(),
            run.n_restarts(),
            run.main_pid(),
            run.exec_main_start_timestamp(),
            run.exec_main_start_timestamp_monotonic(),
        )
    };
    let (active_state, sub_state, invocation, service) = tokio::join!(
        proxy.active_state(),
        proxy.sub_state(),
        proxy.invocation_id(),
        service,
    );
    Ok(UnitState {
        unit_file_state,
        active_state: active_state?,
        sub_state: sub_state?,
        invocation: hexadecimal(&invocation?),
        // Not every unit is a service, and the exit details only add to the
        // state: one that cannot be read leaves them out.
        service: service.ok().map(
            |(result, main_code, main_status, restarts, main_pid, started, monotonic)| ServiceRun {
                result,
                main_code,
                main_status,
                restarts,
                main_pid,
                started_at: started_at(started, monotonic, SystemTime::now(), monotonic_now()),
            },
        ),
    })
}

/// Whether systemd answered that it has no such unit file, rather than not
/// answering.
fn is_missing_unit(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::MethodError(name, ..)
            if matches!(
                name.as_str(),
                "org.freedesktop.DBus.Error.FileNotFound"
                    | "org.freedesktop.systemd1.NoSuchUnit"
            )
    )
}

/// When a process started, by the wall clock as it reads now, from systemd's
/// two timestamps of that moment.
///
/// The recorded wall-clock time is wrong once the clock has been set (a
/// machine that boots on local time, then reaches a time server); the
/// monotonic one leaves out time spent suspended. Both errors only make the
/// start look later than it was, except a clock set forward, so the earlier
/// of the two is the start.
fn started_at(
    realtime_us: u64,
    monotonic_us: u64,
    now: SystemTime,
    monotonic_now: Duration,
) -> Option<SystemTime> {
    if realtime_us == 0 {
        return None;
    }
    let recorded = SystemTime::UNIX_EPOCH + Duration::from_micros(realtime_us);
    let running = monotonic_now.saturating_sub(Duration::from_micros(monotonic_us));
    Some(
        now.checked_sub(running)
            .map_or(recorded, |t| t.min(recorded)),
    )
}

fn monotonic_now() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec to write, and CLOCK_MONOTONIC always
    // exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    Duration::new(
        u64::try_from(now.tv_sec).unwrap_or(0),
        u32::try_from(now.tv_nsec).unwrap_or(0),
    )
}

fn hexadecimal(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// systemd's notices that one unit changed state, or that some unit was
/// enabled, disabled or masked.
///
/// A notice says only that there is something to read again.
pub struct UnitChanges {
    state: zbus::MessageStream,
    files: zbus::MessageStream,
}

impl UnitChanges {
    /// Follow `unit`. For callers without a Tokio reactor; it blocks for a
    /// few round trips.
    ///
    /// # Errors
    /// Returns an error if systemd cannot be reached or has no such unit.
    pub fn follow(unit: &str) -> zbus::Result<Self> {
        crate::bus::SYSTEM.with(|connection| {
            tokio::runtime::Builder::new_current_thread()
                .build()?
                .block_on(Self::subscribe(connection.inner(), unit))
        })
    }

    async fn subscribe(connection: &zbus::Connection, unit: &str) -> zbus::Result<Self> {
        let manager = ManagerProxy::new(connection).await?;
        let unit = manager.load_unit(unit).await?;
        let state = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.systemd1")?
            .path(unit)?
            .interface("org.freedesktop.DBus.Properties")?
            .member("PropertiesChanged")?
            .build();
        let files = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.freedesktop.systemd1")?
            .path("/org/freedesktop/systemd1")?
            .interface("org.freedesktop.systemd1.Manager")?
            .member("UnitFilesChanged")?
            .build();
        let changes = Self {
            state: zbus::MessageStream::for_match_rule(state, connection, None).await?,
            files: zbus::MessageStream::for_match_rule(files, connection, None).await?,
        };
        match manager.subscribe().await {
            Err(zbus::Error::MethodError(name, ..))
                if name == "org.freedesktop.systemd1.AlreadySubscribed" => {}
            other => other?,
        }
        Ok(changes)
    }

    /// Wait for the next notice; `false` once the bus connection is gone and
    /// none will come.
    pub async fn next(&mut self) -> bool {
        use std::task::Poll;
        use zbus::export::futures_core::Stream;

        std::future::poll_fn(|cx| {
            for signals in [&mut self.state, &mut self.files] {
                if let Poll::Ready(notice) = std::pin::Pin::new(signals).poll_next(cx) {
                    return Poll::Ready(matches!(notice, Some(Ok(_))));
                }
            }
            Poll::Pending
        })
        .await
    }
}

/// How a systemd job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEnd {
    /// The unit reached what the job asked for.
    Done,
    /// systemd ended the job another way: `failed`, `canceled`, `timeout`,
    /// `dependency` or `skipped`.
    Not(String),
    /// The job was still running when the wait ended; it goes on.
    StillRunning,
}

/// Submit a job and wait for systemd to say how it ended.
///
/// The signal is subscribed to before the job is submitted, and matched to
/// it by the path the submission returns, so a job that ends at once is not
/// missed and another client's is not taken for it. A job that is done says
/// what systemd did, not that a `Type=simple` process stayed up.
///
/// # Errors
/// Returns an error if systemd cannot be reached or refuses the job.
pub async fn run_job(
    connection: &zbus::Connection,
    submit: impl AsyncFnOnce(&ManagerProxy<'_>) -> zbus::Result<OwnedObjectPath>,
    limit: Duration,
) -> zbus::Result<JobEnd> {
    use zbus::export::futures_core::Stream;

    let manager = ManagerProxy::new(connection).await?;
    let mut ended = manager.receive_job_removed().await?;
    let job = submit(&manager).await?;
    let wait = async {
        loop {
            let next =
                std::future::poll_fn(|cx| std::pin::Pin::new(&mut ended).poll_next(cx)).await;
            let Some(signal) = next else {
                return Err(zbus::Error::Failure(
                    "the system bus closed while a systemd job ran".into(),
                ));
            };
            let args = signal.args()?;
            if args.job == job {
                return Ok(if args.result == "done" {
                    JobEnd::Done
                } else {
                    JobEnd::Not(args.result)
                });
            }
        }
    };
    tokio::time::timeout(limit, wait)
        .await
        .unwrap_or(Ok(JobEnd::StillRunning))
}

/// A unit's state, or `None` if systemd could not be asked. For callers
/// without a Tokio reactor (the GTK side); it blocks for a few round trips.
#[must_use]
pub fn read_unit(unit: &str) -> Option<UnitState> {
    let read = crate::bus::SYSTEM.with(|connection| {
        // The connection's own tasks run on zbus's runtime; this one only
        // drives the calls.
        tokio::runtime::Builder::new_current_thread()
            .build()?
            .block_on(unit_state(connection.inner(), unit))
    });
    read.inspect_err(|e| tracing::debug!(unit, error = %e, "systemd could not be asked"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FALCOND: &str = "/org/freedesktop/systemd1/unit/falcond_2eservice";

    /// Stands in for systemd's manager: each submission ends another
    /// client's job first, then the submitted one with the unit's name as
    /// its result ("hangs" never ends).
    struct Manager;

    #[expect(clippy::unused_self, reason = "zbus calls every method on the object")]
    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl Manager {
        async fn start_unit(
            &self,
            name: String,
            mode: String,
            #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
        ) -> OwnedObjectPath {
            assert_eq!(mode, "replace");
            let job = |id: u32| {
                OwnedObjectPath::try_from(format!("/org/freedesktop/systemd1/job/{id}")).unwrap()
            };
            Self::job_removed(&emitter, 1, job(1), "other.service", "failed")
                .await
                .unwrap();
            if name != "hangs" {
                // Before the reply, as a job that ends at once can be.
                Self::job_removed(&emitter, 2, job(2), &name, &name)
                    .await
                    .unwrap();
            }
            job(2)
        }

        fn load_unit(&self, name: &str) -> OwnedObjectPath {
            assert_eq!(name, "falcond.service");
            OwnedObjectPath::try_from(FALCOND).unwrap()
        }

        fn subscribe(&self) {}

        #[zbus(signal)]
        async fn unit_files_changed(
            emitter: &zbus::object_server::SignalEmitter<'_>,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn job_removed(
            emitter: &zbus::object_server::SignalEmitter<'_>,
            id: u32,
            job: OwnedObjectPath,
            unit: &str,
            result: &str,
        ) -> zbus::Result<()>;
    }

    #[tokio::test]
    async fn a_job_ends_as_its_own_signal_says() {
        let dir = tempfile::tempdir().unwrap();
        let bus = crate::bus::tests::PrivateBus::start(&dir.path().join("bus"));
        let _systemd = zbus::connection::Builder::address(bus.address().as_str())
            .unwrap()
            .name("org.freedesktop.systemd1")
            .unwrap()
            .serve_at("/org/freedesktop/systemd1", Manager)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(bus.address().as_str())
            .unwrap()
            .build()
            .await
            .unwrap();

        for (unit, expected) in [
            ("done", JobEnd::Done),
            ("failed", JobEnd::Not("failed".into())),
            ("canceled", JobEnd::Not("canceled".into())),
            ("hangs", JobEnd::StillRunning),
        ] {
            let end = run_job(
                &client,
                async |m| m.start_unit(unit, "replace").await,
                Duration::from_millis(500),
            )
            .await
            .unwrap();
            assert_eq!(end, expected, "{unit}");
        }
    }

    #[tokio::test]
    async fn a_followed_unit_reports_its_own_changes() {
        let dir = tempfile::tempdir().unwrap();
        let bus = crate::bus::tests::PrivateBus::start(&dir.path().join("bus"));
        let systemd = zbus::connection::Builder::address(bus.address().as_str())
            .unwrap()
            .name("org.freedesktop.systemd1")
            .unwrap()
            .serve_at("/org/freedesktop/systemd1", Manager)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = zbus::connection::Builder::address(bus.address().as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let mut changes = UnitChanges::subscribe(&client, "falcond.service")
            .await
            .unwrap();
        let unit_changed = async |path: &str| {
            let body = (
                "org.freedesktop.systemd1.Unit",
                std::collections::HashMap::from([(
                    "ActiveState",
                    zbus::zvariant::Value::from("active"),
                )]),
                Vec::<&str>::new(),
            );
            systemd
                .emit_signal(
                    None::<&str>,
                    path,
                    "org.freedesktop.DBus.Properties",
                    "PropertiesChanged",
                    &body,
                )
                .await
                .unwrap();
        };
        let soon = Duration::from_millis(300);

        unit_changed("/org/freedesktop/systemd1/unit/cups_2eservice").await;
        assert!(tokio::time::timeout(soon, changes.next()).await.is_err());
        unit_changed(FALCOND).await;
        assert_eq!(tokio::time::timeout(soon, changes.next()).await, Ok(true));
        // Masked or enabled, which changes no property of the unit.
        let emitter =
            zbus::object_server::SignalEmitter::new(&systemd, "/org/freedesktop/systemd1").unwrap();
        Manager::unit_files_changed(&emitter).await.unwrap();
        assert_eq!(tokio::time::timeout(soon, changes.next()).await, Ok(true));

        drop(bus);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), changes.next()).await,
            Ok(false)
        );
    }

    fn run(result: &str, main_code: i32, main_status: i32) -> ServiceRun {
        ServiceRun {
            result: result.into(),
            main_code,
            main_status,
            restarts: 0,
            main_pid: 0,
            started_at: None,
        }
    }

    #[test]
    fn a_crash_loop_on_an_illegal_instruction_is_named() {
        // falcond 2.0.14 built for x86-64-v3 on a Sandy Bridge, as systemd
        // 261 reports it once it gives up: start-limit-hit, the last run
        // dumped core on signal 4.
        let r = ServiceRun {
            restarts: 5,
            ..run("start-limit-hit", CLD_DUMPED, libc::SIGILL)
        };
        assert_eq!(r.failure(), Some(Failure::IllegalInstruction));
        assert!(r.start_limit_hit());
        // And between two restarts of that loop.
        assert_eq!(
            run("core-dump", CLD_DUMPED, libc::SIGILL).failure(),
            Some(Failure::IllegalInstruction)
        );
        // Without a core dump (core dumps off) systemd says "killed".
        assert_eq!(
            run("signal", CLD_KILLED, libc::SIGILL).failure(),
            Some(Failure::IllegalInstruction)
        );
    }

    #[test]
    fn other_failures_keep_their_own_cause() {
        assert_eq!(
            run("core-dump", CLD_DUMPED, libc::SIGSEGV).failure(),
            Some(Failure::Signal(libc::SIGSEGV))
        );
        assert_eq!(
            run("exit-code", CLD_EXITED, 1).failure(),
            Some(Failure::ExitCode(1))
        );
        assert_eq!(
            run("timeout", 0, 0).failure(),
            Some(Failure::Other("timeout".into()))
        );
        assert!(!run("core-dump", CLD_DUMPED, libc::SIGSEGV).start_limit_hit());
    }

    #[test]
    fn a_reset_or_a_clean_stop_is_not_a_failure() {
        // After reset-failed, systemd 261 reports Result=success and keeps
        // the old ExecMainCode=3, ExecMainStatus=4: not a current failure.
        assert_eq!(run("success", CLD_DUMPED, libc::SIGILL).failure(), None);
        // A stop on request ends the process with SIGTERM.
        assert_eq!(run("success", CLD_KILLED, libc::SIGTERM).failure(), None);
        // A service that never ran.
        assert_eq!(run("success", 0, 0).failure(), None);
        assert_eq!(run("", 0, 0).failure(), None);
    }

    #[test]
    fn failures_read_as_systemd_prints_them() {
        assert_eq!(
            Failure::IllegalInstruction.describe(),
            "SIGILL (illegal instruction)"
        );
        assert_eq!(Failure::Signal(libc::SIGSEGV).describe(), "SIGSEGV");
        assert_eq!(Failure::Signal(64).describe(), "signal 64");
        assert_eq!(Failure::ExitCode(3).describe(), "exit status 3");
        assert_eq!(Failure::Other("timeout".into()).describe(), "timeout");
    }

    #[test]
    fn a_unit_state_answers_from_its_service() {
        let failed = UnitState {
            unit_file_state: "enabled".into(),
            active_state: "failed".into(),
            sub_state: "failed".into(),
            invocation: String::new(),
            service: Some(run("start-limit-hit", CLD_DUMPED, libc::SIGILL)),
        };
        assert!(failed.is_failed() && !failed.is_active());
        assert_eq!(failed.failure(), Some(Failure::IllegalInstruction));
        let missing = UnitState::not_found();
        assert!(!missing.is_installed());
        assert_eq!(missing.failure(), None);
    }

    #[test]
    fn the_start_time_survives_a_clock_change_and_a_suspend() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        let us = |secs: u64| secs * 1_000_000;
        // Up 100 s when it started, and up 160 s now.
        let up = Duration::from_secs(160);
        assert_eq!(started_at(us(1000), us(100), at(1060), up), Some(at(1000)));
        // The clock was set back 3 h after the start.
        let back = started_at(us(20_800), us(100), at(10_060), up);
        assert_eq!(back, Some(at(10_000)));
        // Suspended for an hour, which the monotonic clock leaves out.
        let slept = started_at(us(1000), us(100), at(1060 + 3600), up);
        assert_eq!(slept, Some(at(1000)));
        assert_eq!(started_at(0, 0, at(1060), up), None);
    }

    #[test]
    fn a_silent_systemd_is_not_a_missing_unit() {
        let answer = |name: &'static str| {
            zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from(name).unwrap(),
                None,
                zbus::Message::method_call("/", "GetUnitFileState")
                    .unwrap()
                    .build(&())
                    .unwrap(),
            )
        };
        assert!(is_missing_unit(&answer(
            "org.freedesktop.DBus.Error.FileNotFound"
        )));
        assert!(!is_missing_unit(&answer(
            "org.freedesktop.DBus.Error.NoReply"
        )));
        assert!(!is_missing_unit(&answer(
            "org.freedesktop.DBus.Error.AccessDenied"
        )));
    }
}
