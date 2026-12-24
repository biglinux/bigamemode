//! Control of the game performance backend (falcond) through systemd.
//!
//! Turbo is the master switch: off means falcond does not run, so nothing
//! intervenes in a game; on means it runs and applies profiles. The service
//! is the switch because it is the only one that works (falcond 2.0.2):
//!
//! * `systemctl stop` with a profile active restores that profile's snapshot
//!   before exiting (falcond's `deinit` deactivates first). Off is a clean
//!   restore.
//! * `enable_performance_mode = false` in its config is honored only at
//!   start-up; a reload leaves the power-profiles connection it already has,
//!   so that flag cannot be a live switch.
//!
//! systemd, not this process, holds the state. A crash here leaves falcond in
//! whatever state was last set, and enablement persists across reboots, so a
//! Turbo left off stays off.
//!
//! **Ownership.** falcond may have been set up by someone else before
//! Big Game Mode ever touched it. The first time this service changes it, the
//! state it found is recorded in [`OWNERSHIP_RECORD`], and
//! [`release`] puts exactly that back. A release leaves [`RELEASE_RECORD`]
//! behind, so the UI can tell "handed back" from "never taken"; the next
//! change — Turbo, or taking control back — records the state afresh, exactly
//! as the first one did, and removes it.
//!
//! Everything goes through systemd's D-Bus API rather than `systemctl`, so no
//! process is spawned and no argument ever reaches a shell.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

/// The unit this module controls. Fixed: nothing a caller sends selects it.
pub const UNIT: &str = "falcond.service";

/// Where the pre-ownership state is kept. Inside the service's systemd
/// `StateDirectory`, world-readable so the UI can say who owns falcond.
pub const OWNERSHIP_RECORD: &str = "/var/lib/bigame-mode/game-backend.json";

/// Written when falcond is handed back, removed when Big Game Mode takes charge
/// again. World-readable, like the ownership record.
pub const RELEASE_RECORD: &str = "/var/lib/bigame-mode/game-backend.released.json";

/// How long a start or stop job may take: longer than the 90 s systemd gives
/// a service to stop before it kills it, so the job's own end is seen.
const JOB_LIMIT: Duration = Duration::from_secs(100);

/// How long systemd gets to give up on a service that crashes as it starts.
const CRASH_LOOP_LIMIT: Duration = Duration::from_secs(10);

/// How long a started falcond has to stay up to count as running.
///
/// systemd calls a `Type=simple` service active as soon as its process
/// exists. falcond 2.0.14 built for x86-64-v3 was "active" on a Sandy Bridge
/// for the few milliseconds before its first BMI2 instruction killed it;
/// systemd restarted it every 100 ms and gave up after five tries, half a
/// second in. Two seconds sees that loop through.
const STARTUP_GRACE: Duration = Duration::from_secs(2);

use bigame_core::systemd::{JobEnd, ManagerProxy};
use zbus::zvariant::OwnedObjectPath;

use crate::before_turbo;

/// The state falcond was in before Big Game Mode first changed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ownership {
    /// Unix time the record was taken.
    pub taken_at: u64,
    /// systemd unit file state then: `enabled`, `disabled`, `masked`, …
    pub unit_file_state: String,
    /// Whether it was running then.
    pub was_active: bool,
}

impl Ownership {
    /// The record in `path`, or `None` when there is none.
    ///
    /// # Errors
    /// `InvalidData` when it is damaged, or the error that kept it from being
    /// read: a release that took either for "none" would restore nothing.
    fn load_from(path: &Path) -> std::io::Result<Option<Self>> {
        let bytes = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            read => read?,
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}

/// What a release put back, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    /// Unix time of the release.
    pub released_at: u64,
    /// The state that was restored.
    pub restored: Ownership,
}

pub use bigame_core::systemd::UnitState;

async fn manager(connection: &zbus::Connection) -> zbus::Result<ManagerProxy<'_>> {
    ManagerProxy::new(connection).await
}

/// Read the unit's current state.
///
/// # Errors
/// Returns an error if systemd cannot be reached.
pub async fn state(connection: &zbus::Connection) -> zbus::Result<UnitState> {
    bigame_core::systemd::unit_state(connection, UNIT).await
}

/// Whether the state the unit is in has to be recorded in `path` before Turbo
/// is switched on (`enabled`) or off. A damaged record is set aside; switching
/// off then records nothing, since what is in force is Turbo's own doing.
///
/// # Errors
/// Returns an error when the record cannot be read, or set aside, to switch
/// on. Switching off goes on without it.
fn is_record_due(path: &Path, enabled: bool) -> anyhow::Result<bool> {
    let error = match Ownership::load_from(path) {
        Ok(record) => return Ok(record.is_none()),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => match crate::set_aside(path) {
            Ok(kept) => {
                warn!(error = %e, kept = %kept.display(), "the record of falcond's state before Big Game Mode is damaged; it was set aside");
                return Ok(enabled);
            }
            Err(e) => e,
        },
        Err(e) => e,
    };
    let error = anyhow::Error::from(error).context(
        "the record of falcond's state before Big Game Mode could not be read or set aside",
    );
    if enabled {
        return Err(error);
    }
    warn!("{error:#}");
    Ok(false)
}

/// Record what the unit looks like, once, before the first change.
async fn take_ownership(connection: &zbus::Connection, enabled: bool) -> anyhow::Result<()> {
    if !is_record_due(Path::new(OWNERSHIP_RECORD), enabled)? {
        return Ok(());
    }
    let found = state(connection).await?;
    let record = Ownership {
        taken_at: bigame_core::unix_now(),
        unit_file_state: found.unit_file_state,
        was_active: found.active_state == "active",
    };
    let json = serde_json::to_vec_pretty(&record)?;
    // Written once, and the only way back to the state found: it has to
    // reach the disk before falcond's units change.
    crate::write_durable(Path::new(OWNERSHIP_RECORD), &json, 0o644)?;
    // Managed again: an earlier hand-back is history, not the current state.
    match std::fs::remove_file(RELEASE_RECORD) {
        Ok(()) => info!("taking charge of a game backend that had been handed back"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!(error = %e, "could not remove the release record"),
    }
    info!(
        ?record,
        "took ownership of the game backend; prior state recorded"
    );
    Ok(())
}

/// [`bigame_core::systemd::run_job`] on a connection of its own. The helper's
/// owns its name, and its bus policy lets no other service send to that
/// name's owner, broadcast signals included: systemd's never reach it.
pub async fn run_job(
    submit: impl AsyncFnOnce(&ManagerProxy<'_>) -> zbus::Result<OwnedObjectPath>,
    limit: Duration,
) -> zbus::Result<JobEnd> {
    let connection = zbus::Connection::system().await?;
    bigame_core::systemd::run_job(&connection, submit, limit).await
}

/// Start the unit and wait for the job to end.
async fn start() -> zbus::Result<JobEnd> {
    run_job(
        async |manager: &ManagerProxy<'_>| manager.start_unit(UNIT, "replace").await,
        JOB_LIMIT,
    )
    .await
}

/// Stop the unit and wait for the job to end: falcond restores the game's
/// profile it holds before it exits.
async fn stop() -> zbus::Result<JobEnd> {
    run_job(
        async |manager: &ManagerProxy<'_>| manager.stop_unit(UNIT, "replace").await,
        JOB_LIMIT,
    )
    .await
}

/// Let systemd finish restarting a unit that keeps crashing: one that crashes
/// at once reaches the start limit within a second and stays `failed` with
/// the cause (the signal) for the UI to explain. Stopped earlier, systemd
/// forgets it. One still restarting by then is stopped.
async fn settle_crash(connection: &zbus::Connection) -> anyhow::Result<UnitState> {
    let deadline = tokio::time::Instant::now() + CRASH_LOOP_LIMIT;
    loop {
        let now = state(connection).await?;
        if now.is_failed() {
            return Ok(now);
        }
        if tokio::time::Instant::now() >= deadline {
            stop().await?;
            return Ok(state(connection).await?);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether a just-started unit stays up: `None` once falcond has published its
/// status, which it does only when fully started, or after [`STARTUP_GRACE`]
/// active without a restart. Otherwise the state it was found in.
async fn stays_active(connection: &zbus::Connection) -> anyhow::Result<Option<String>> {
    let deadline = tokio::time::Instant::now() + STARTUP_GRACE;
    // NRestarts starts again from 0 at a start on request; read it anyway,
    // so the check holds whatever systemd counted before.
    let restarts = |s: &UnitState| s.service.as_ref().map_or(0, |r| r.restarts);
    let first = restarts(&state(connection).await?);
    loop {
        let now = state(connection).await?;
        if now.active_state != "active" || restarts(&now) > first {
            return Ok(Some(now.active_state));
        }
        if bigame_core::status::current(&now).is_some() || tokio::time::Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Whether systemd ended or restarted the unit without being asked to, so
/// what a running game changed may still be in force.
fn has_crashed(unit: &UnitState) -> bool {
    unit.is_failed() || unit.service.as_ref().is_some_and(|s| s.restarts > 0)
}

/// Whether the unit has stopped and nothing is about to start it again.
fn is_at_rest(unit: &UnitState) -> bool {
    matches!(unit.active_state.as_str(), "inactive" | "failed")
}

/// Whether the unit is already in the state `enabled` asks for, so the
/// request changes nothing: enabled and running, or disabled (or masked) and
/// stopped.
///
/// Running counts only if systemd has not had to restart it since it was
/// last started on request. A unit that crashes and comes back is `active`
/// between crashes; the full path watches it stay up, and turns it off if it
/// does not.
fn already_there(enabled: bool, now: &UnitState) -> bool {
    if enabled {
        now.unit_file_state == "enabled" && now.is_active() && !has_crashed(now)
    } else {
        (now.unit_file_state == "disabled" || now.is_masked()) && now.active_state == "inactive"
    }
}

/// Whether what `EnableUnitFiles`/`DisableUnitFiles` reported changed a link,
/// so systemd has to reload its unit files. An unchanged unit needs no
/// reload, and a reload is not free: it is PID 1 re-reading every unit.
fn changed(changes: &[(String, String, String)]) -> bool {
    !changes.is_empty()
}

/// Reload systemd's unit files if `changes` says a link changed.
async fn reload_if_changed(
    manager: &ManagerProxy<'_>,
    changes: &[(String, String, String)],
) -> zbus::Result<()> {
    if changed(changes) {
        manager.reload().await
    } else {
        Ok(())
    }
}

/// Turn the backend on or off, persistently.
///
/// On: start the unit, see that it stays up, then enable it: a falcond that
/// does not run is never left to crash at the next boot. Off: disable it,
/// then stop it, which restores any game profile it holds: a stop that is
/// slow, or a helper killed meanwhile, still leaves it off from the next boot
/// on. The state systemd reports afterwards is returned so the caller can
/// verify rather than assume. A unit already in the state asked for is left
/// alone, and systemd reloads its unit files only when a link actually
/// changed: the method needs no password in an active session, so calling it
/// in a loop must not keep PID 1 reloading.
///
/// A unit left `failed` by an earlier run is reset first, both ways. On, so a
/// fixed falcond starts at once instead of being refused for the earlier
/// crashes (systemd's start limit). Off, because stopping a failed unit
/// leaves it failed. Only ever on this request, never in a loop.
///
/// # Errors
/// Returns an error if systemd refuses the change or the unit does not reach
/// the requested state.
pub async fn set_enabled(
    connection: &zbus::Connection,
    enabled: bool,
) -> anyhow::Result<UnitState> {
    let before = state(connection).await?;
    if !before.is_installed() {
        // Its package was removed with Turbo on: it may still run, and the
        // link left behind would start it at boot once installed again.
        if !enabled && (before_turbo::is_pending() || !is_at_rest(&before)) {
            return turn_off(connection, &before).await;
        }
        anyhow::bail!("{UNIT} is not installed");
    }
    if enabled && before.is_masked() {
        anyhow::bail!("{UNIT} is masked by the administrator; it is not started");
    }
    // Also when nothing changes below: this is how control is taken back
    // after a hand-back, by asking for the state falcond is already in.
    take_ownership(connection, enabled).await?;

    // A build that crashed on this processor crashes again, the same way.
    if enabled && bigame_core::falcond_compat::crashes_here() {
        anyhow::bail!(
            "this falcond build crashed on this processor (illegal instruction); \
             it is not started again until the package changes"
        );
    }
    if enabled && before.is_active() {
        adopt(connection, &before).await?;
    }
    if already_there(enabled, &before) && (enabled || !before_turbo::is_pending()) {
        info!(enabled, "game backend already in the state asked for");
        return Ok(before);
    }
    let now = if enabled {
        turn_on(connection, &before).await?
    } else {
        turn_off(connection, &before).await?
    };
    info!(enabled, ?now, "game backend switched");
    Ok(now)
}

async fn turn_on(connection: &zbus::Connection, before: &UnitState) -> anyhow::Result<UnitState> {
    let manager = manager(connection).await?;
    if !before.is_active() {
        crate::user_profiles::settle();
        let mut crashed = has_crashed(before);
        // Between two states it may still hold a game's settings, or be
        // putting them back.
        if !is_at_rest(before) {
            if crashed {
                before_turbo::note_crash(connection).await;
            }
            stop().await?;
        }
        let now = state(connection).await?;
        crashed |= has_crashed(&now);
        if let Err(e) = before_turbo::remember(connection, crashed).await {
            // Enabled from before, it would start at the next boot instead.
            disable(connection, before).await?;
            return Err(e);
        }
        // Last, so a helper killed before this still finds that it failed.
        if now.is_failed() {
            info!(failure = ?now.failure(), "starting falcond again after a failure; clearing it first");
            manager.reset_failed_unit(UNIT).await?;
        }
    }
    let started = start_and_watch(connection).await;
    if matches!(&started, Ok(now) if now.is_active()) {
        bigame_core::falcond_compat::forget();
        let (_, changes) = manager.enable_unit_files(&[UNIT], false, false).await?;
        reload_if_changed(&manager, &changes).await?;
        return Ok(state(connection).await?);
    }
    // Enabled from before, it would crash again at every boot, or bring back
    // a Turbo the UI said did not come on.
    let changes = manager.disable_unit_files(&[UNIT], false).await?;
    reload_if_changed(&manager, &changes).await?;
    let now = started?;
    // It may have crashed under a game it had already changed things for.
    if !now.is_active() {
        before_turbo::put_back(connection, true).await;
    }
    anyhow::bail!("{UNIT} is {}, not active", now.active_state);
}

/// Start falcond and see that it stays up. Returns the state it was left in.
async fn start_and_watch(connection: &zbus::Connection) -> anyhow::Result<UnitState> {
    match start().await? {
        JobEnd::Done => {}
        end => warn!(?end, "falcond's start job did not complete"),
    }
    watch_start(connection).await
}

/// See that a falcond just started stays up, and let systemd settle one that
/// does not. Returns the state it was left in.
async fn watch_start(connection: &zbus::Connection) -> anyhow::Result<UnitState> {
    let Some(went) = stays_active(connection).await? else {
        return Ok(state(connection).await?);
    };
    let settled = settle_crash(connection).await?;
    let failure = settled.failure();
    warn!(state = went, ?failure, "falcond started, then stopped");
    if failure == Some(bigame_core::systemd::Failure::IllegalInstruction) {
        match bigame_core::falcond_compat::record() {
            Ok(()) => warn!(
                "falcond's build cannot run on this processor; not starting it again until it changes"
            ),
            Err(e) => {
                warn!(error = %format!("{e:#}"), "falcond's crash could not be recorded");
            }
        }
    }
    Ok(settled)
}

async fn turn_off(connection: &zbus::Connection, before: &UnitState) -> anyhow::Result<UnitState> {
    // Stopping matters more than the links: a refusal here is reported after.
    let disabled = disable(connection, before).await;
    let (now, _) = stop_and_put_back(connection, before).await?;
    if now.active_state != "inactive" {
        anyhow::bail!(
            "{UNIT} is still {}; it stays off from the next boot on",
            now.active_state
        );
    }
    disabled?;
    Ok(state(connection).await?)
}

/// Take away the links that start falcond at boot, a mask excepted.
async fn disable(connection: &zbus::Connection, before: &UnitState) -> zbus::Result<()> {
    if before.is_masked() {
        return Ok(());
    }
    let manager = manager(connection).await?;
    match manager.disable_unit_files(&[UNIT], false).await {
        Ok(changes) => reload_if_changed(&manager, &changes).await,
        // Without the file, systemd refuses when there is no link either.
        Err(e) if !before.is_installed() => {
            info!(error = %e, "no link of the uninstalled falcond to remove");
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Stop falcond, and once it has, put back what it left changed. Returns
/// whether everything is back.
async fn stop_and_put_back(
    connection: &zbus::Connection,
    before: &UnitState,
) -> anyhow::Result<(UnitState, bool)> {
    // Without a record, one already stopped left nothing that can be told
    // from somebody's own choice.
    let has_left = before_turbo::is_pending() || !is_at_rest(before);
    // Uninstalled and stopped, systemd knows nothing of it, how it ended
    // included.
    let is_gone = !before.is_installed() && is_at_rest(before);
    let mut crashed = is_gone || has_crashed(before);
    if crashed {
        before_turbo::note_crash(connection).await;
    }
    let end = if is_gone { JobEnd::Done } else { stop().await? };
    let now = state(connection).await?;
    if !is_at_rest(&now) {
        warn!(?end, state = now.active_state, "falcond did not stop");
        return Ok((now, false));
    }
    crashed |= now.is_failed();
    let back = !has_left || before_turbo::put_back(connection, crashed).await;
    // Last, so a helper killed before this still finds that it failed.
    if !now.is_failed() {
        return Ok((now, back));
    }
    info!(failure = ?now.failure(), "falcond had failed; clearing it to turn it off");
    manager(connection).await?.reset_failed_unit(UNIT).await?;
    Ok((state(connection).await?, back))
}

/// Put the unit back exactly as it was found, and forget the record.
///
/// # Errors
/// Returns an error if systemd refuses a change, or the unit does not come to
/// the state recorded. The record is kept in that case, so Big Game Mode is
/// still in charge and a later attempt can finish.
pub async fn release(
    connection: &zbus::Connection,
    held: &mut Coordination,
) -> anyhow::Result<Option<Ownership>> {
    // falcond is no longer Big Game Mode's to restart when the game ends.
    held.restart_awaits = None;
    let Some(record) = Ownership::load_from(Path::new(OWNERSHIP_RECORD))? else {
        return Ok(None);
    };
    let before = state(connection).await?;
    restore_unit(connection, &record, &before).await?;
    std::fs::remove_file(OWNERSHIP_RECORD)?;
    // Only a note for the UI: failing to leave it changes nothing restored.
    let note = Release {
        released_at: bigame_core::unix_now(),
        restored: record.clone(),
    };
    if let Err(e) = serde_json::to_vec_pretty(&note)
        .map_err(anyhow::Error::from)
        .and_then(|json| crate::write_atomic(Path::new(RELEASE_RECORD), &json, 0o644))
    {
        warn!(error = %e, "could not record the release");
    }
    info!(?record, "released the game backend to its prior state");
    Ok(Some(record))
}

/// Take the unit back to `record`: off first, then what falcond left changed,
/// and on last, so an attempt that fails turns nothing on that was off.
async fn restore_unit(
    connection: &zbus::Connection,
    record: &Ownership,
    before: &UnitState,
) -> anyhow::Result<()> {
    // Masked since, by the administrator, or uninstalled: that is the newer
    // decision, and only what falcond left is there to put back.
    let is_available = before.is_installed() && !before.is_masked();
    let runtime = record.unit_file_state == "enabled-runtime";
    let enabled = runtime || record.unit_file_state == "enabled";
    match record.unit_file_state.as_str() {
        "enabled" if is_available => {}
        // The mask found then is gone: the administrator lifted it, and what
        // Turbo enabled since is undone.
        "enabled" | "enabled-runtime" | "disabled" | "masked" | "masked-runtime" => {
            disable(connection, before).await?;
        }
        other => warn!(
            state = other,
            "prior unit file state not restorable; left as is"
        ),
    }
    let wanted = record.was_active && is_available;
    // One that crashed took what a game left as the state to restore after
    // every game: it is started again over what ran before.
    let is_sound =
        before.is_active() && !has_crashed(before) && !before_turbo::is_in_doubt(connection).await;
    let mut now = before.clone();
    if !(wanted && is_sound) {
        let (stopped, back) = stop_and_put_back(connection, before).await?;
        if !back {
            anyhow::bail!("not everything falcond changed could be put back; still managed");
        }
        now = stopped;
    }
    if enabled && is_available {
        let manager = manager(connection).await?;
        let (_, changes) = manager.enable_unit_files(&[UNIT], runtime, false).await?;
        reload_if_changed(&manager, &changes).await?;
    }
    if wanted && !is_sound {
        start().await?;
        stays_active(connection).await?;
        now = state(connection).await?;
    }
    if now.is_active() != wanted {
        anyhow::bail!(
            "{UNIT} is {}, not {} as it was found; still managed",
            now.active_state,
            if wanted { "active" } else { "inactive" }
        );
    }
    if !before_turbo::forget() {
        anyhow::bail!("the record of what ran before Turbo is still there; still managed");
    }
    Ok(())
}

/// Before a running falcond is given a configuration that names another
/// scheduler: what it found is recorded, if it is not, or the scheduler it
/// loaded could no longer be told from somebody's choice.
///
/// # Errors
/// Returns an error if systemd cannot be reached or the record not written.
pub async fn before_new_settings(connection: &zbus::Connection) -> anyhow::Result<()> {
    let unit = state(connection).await?;
    if unit.is_active() {
        adopt(connection, &unit).await?;
    }
    Ok(())
}

/// [`before_turbo::adopt`] for falcond running as `unit`.
async fn adopt(connection: &zbus::Connection, unit: &UnitState) -> anyhow::Result<()> {
    let holds_no_game = !before_turbo::is_pending()
        && !has_crashed(unit)
        && settled_game(connection).await?.1 == Game::None;
    before_turbo::adopt(connection, holds_no_game).await
}

/// Ask a running falcond to re-read its configuration and profiles.
///
/// SIGHUP, which falcond handles as a reload. Not `systemctl
/// reload-or-restart`: falcond's unit has no `ExecReload`, so that restarts it
/// and tears down the profile of a game that is running. A stopped falcond is
/// left stopped: Turbo decides that, not a profile save.
pub async fn reload(connection: &zbus::Connection) {
    let running = state(connection)
        .await
        .is_ok_and(|s| s.active_state == "active");
    if !running {
        info!("falcond is not running; its files are in place for the next start");
        return;
    }
    match manager(connection).await {
        Ok(m) => match m.kill_unit(UNIT, "main", libc::SIGHUP).await {
            Ok(()) => info!("falcond asked to reload"),
            Err(e) => warn!(error = %e, "could not signal falcond to reload"),
        },
        Err(e) => warn!(error = %e, "systemd unreachable; falcond not reloaded"),
    }
}

/// Whether falcond holds a game's profile, as far as it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Game {
    /// A profile is active, its generic Proton one included.
    Playing,
    /// falcond says none is.
    None,
    /// falcond runs and has not said: never to be taken for "no game".
    Unknown,
}

fn game_of(unit: &UnitState, status: Option<&bigame_core::status::FalcondStatus>) -> Game {
    match status {
        _ if !unit.is_active() => Game::None,
        None => Game::Unknown,
        Some(status) if status.active_profile.is_some() => Game::Playing,
        Some(_) => Game::None,
    }
}

/// The running game, asked twice when the answer is none: as falcond reloads
/// it drops the profile it holds, says so, and applies it again.
async fn settled_game(connection: &zbus::Connection) -> anyhow::Result<(UnitState, Game)> {
    let read = async || {
        let unit = state(connection).await?;
        let game = game_of(&unit, bigame_core::status::current(&unit).as_ref());
        anyhow::Ok((unit, game))
    };
    let first = read().await?;
    if first.1 != Game::None || !first.0.is_active() {
        return Ok(first);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    read().await
}

/// What the helper's one lock holds: every method that writes takes it, and
/// so does a restart that waited for a game to end.
#[derive(Debug, Default)]
pub struct Coordination {
    /// The run of falcond (its systemd invocation) a restart is waited for.
    /// Another run has read the settings already.
    restart_awaits: Option<String>,
}

/// How often to look again while a game keeps a restart waiting: falcond's
/// status says when the game ends, this is for a status that is not followed.
const RECHECK: Duration = Duration::from_secs(60);

/// How many looks in a row falcond may leave without an answer.
const MAX_UNKNOWN: u32 = 5;

/// Make a running falcond read the settings it reads only at start-up. A
/// restart puts the running game's profile back and applies it again, which
/// the game feels as a hitch, so it waits until no game runs.
pub async fn apply_startup_settings(
    connection: &zbus::Connection,
    coordination: &std::sync::Arc<tokio::sync::Mutex<Coordination>>,
    held: &mut Coordination,
) {
    let (unit, game) = match settled_game(connection).await {
        Ok(found) => found,
        Err(e) => {
            warn!(error = %format!("{e:#}"), "systemd did not answer; falcond reads the new settings when it next starts");
            return;
        }
    };
    if !unit.is_active() {
        info!("falcond is not running; it reads the new settings when it starts");
        return;
    }
    if game == Game::None {
        restart(connection, &unit).await;
        return;
    }
    info!(
        ?game,
        "falcond reads the new settings at start-up; restarting it once no game runs"
    );
    if held.restart_awaits.as_ref() != Some(&unit.invocation) {
        held.restart_awaits = Some(unit.invocation.clone());
        tokio::spawn(restart_after_game(
            connection.clone(),
            std::sync::Arc::clone(coordination),
            unit.invocation,
        ));
    }
}

async fn restart_after_game(
    connection: zbus::Connection,
    coordination: std::sync::Arc<tokio::sync::Mutex<Coordination>>,
    invocation: String,
) {
    let mut status = bigame_core::status::follow();
    let mut unknown = 0;
    loop {
        let _ = tokio::time::timeout(RECHECK, status.changed()).await;
        // Taken before looking, and held through the restart: Turbo switched
        // off, or falcond handed back, cannot slip in between.
        let mut held = coordination.lock().await;
        if held.restart_awaits.as_ref() != Some(&invocation) {
            return;
        }
        let Ok((unit, game)) = settled_game(&connection).await else {
            continue;
        };
        let next = after_a_look(&invocation, &unit, game, &mut unknown);
        if next == Next::Wait {
            continue;
        }
        held.restart_awaits = None;
        match next {
            Next::Restart => {
                info!("no game runs; restarting falcond for the settings it reads at start-up");
                restart(&connection, &unit).await;
            }
            Next::GiveUp => {
                warn!(
                    "falcond does not say whether a game runs; it reads the new settings when it next starts"
                );
            }
            Next::Wait | Next::NotNeeded => {}
        }
        return;
    }
}

/// What a waiting restart does after a look at falcond.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait,
    Restart,
    /// falcond stopped, or was started again, meanwhile.
    NotNeeded,
    GiveUp,
}

fn after_a_look(invocation: &str, unit: &UnitState, game: Game, unknown: &mut u32) -> Next {
    if !unit.is_active() || unit.invocation != invocation {
        return Next::NotNeeded;
    }
    match game {
        Game::None => Next::Restart,
        Game::Playing => {
            *unknown = 0;
            Next::Wait
        }
        Game::Unknown => {
            *unknown += 1;
            if *unknown < MAX_UNKNOWN {
                Next::Wait
            } else {
                Next::GiveUp
            }
        }
    }
}

/// Restart falcond in one systemd job, which does nothing to one stopped
/// meanwhile, and see that it stays up: its new settings may be ones it does
/// not start with. A scheduler its settings no longer name goes first, or
/// falcond would take it as the one to put back after every game.
async fn restart(connection: &zbus::Connection, unit: &UnitState) {
    before_turbo::before_restart(connection, has_crashed(unit)).await;
    let restarted = run_job(
        async |manager: &ManagerProxy<'_>| manager.try_restart_unit(UNIT, "replace").await,
        JOB_LIMIT,
    )
    .await;
    match restarted {
        Ok(JobEnd::Done) => {}
        other => warn!(?other, "falcond could not be restarted"),
    }
    match watch_start(connection).await {
        Ok(now) if now.is_active() => {}
        // Stopped by somebody else before the job, it was not started again.
        Ok(now) if now.invocation.is_empty() || now.invocation == unit.invocation => {}
        Ok(_) => {
            before_turbo::put_back(connection, true).await;
        }
        Err(e) => {
            warn!(error = %format!("{e:#}"), "whether falcond runs after its restart is not known");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ownership_record_round_trips() {
        let record = Ownership {
            taken_at: 1_790_000_000,
            unit_file_state: "enabled".into(),
            was_active: true,
        };
        let json = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<Ownership>(&json).unwrap(), record);
    }

    #[test]
    fn the_release_record_round_trips() {
        let note = Release {
            released_at: 1_790_000_100,
            restored: Ownership {
                taken_at: 1_790_000_000,
                unit_file_state: "disabled".into(),
                was_active: false,
            },
        };
        let json = serde_json::to_string(&note).unwrap();
        assert_eq!(serde_json::from_str::<Release>(&json).unwrap(), note);
    }

    fn unit(file: &str, active: &str, restarts: Option<u32>) -> UnitState {
        UnitState {
            unit_file_state: file.into(),
            active_state: active.into(),
            sub_state: String::new(),
            invocation: "a1".into(),
            service: restarts.map(|restarts| bigame_core::systemd::ServiceRun {
                result: "success".into(),
                main_code: 0,
                main_status: 0,
                restarts,
                main_pid: 0,
                started_at: None,
            }),
        }
    }

    #[test]
    fn a_unit_already_as_asked_is_left_alone() {
        assert!(already_there(true, &unit("enabled", "active", Some(0))));
        assert!(already_there(true, &unit("enabled", "active", None)));
        assert!(already_there(false, &unit("disabled", "inactive", Some(3))));
        assert!(already_there(false, &unit("disabled", "inactive", None)));
        // The administrator's mask already keeps it off.
        assert!(already_there(false, &unit("masked", "inactive", None)));
        assert!(already_there(
            false,
            &unit("masked-runtime", "inactive", None)
        ));
    }

    #[test]
    fn an_unknown_status_is_never_no_game() {
        use bigame_core::status::parse;
        let running = unit("enabled", "active", Some(0));
        let playing = parse("ACTIVE_PROFILE: Proton\n");
        let idle = parse("ACTIVE_PROFILE: None\n");
        assert_eq!(game_of(&running, None), Game::Unknown);
        assert_eq!(game_of(&running, Some(&playing)), Game::Playing);
        assert_eq!(game_of(&running, Some(&idle)), Game::None);
        let stopped = unit("disabled", "inactive", Some(0));
        assert_eq!(game_of(&stopped, None), Game::None);
    }

    #[test]
    fn a_waiting_restart_belongs_to_one_run_of_falcond() {
        let run = unit("enabled", "active", Some(0));
        let mut unknown = 0;
        let mut look = |unit: &UnitState, game| after_a_look("a1", unit, game, &mut unknown);
        assert_eq!(look(&run, Game::Playing), Next::Wait);
        assert_eq!(look(&run, Game::None), Next::Restart);
        // Turbo off, or off and on again, while it waited.
        let stopped = unit("disabled", "inactive", Some(0));
        assert_eq!(look(&stopped, Game::None), Next::NotNeeded);
        let another = UnitState {
            invocation: "b2".into(),
            ..run.clone()
        };
        assert_eq!(look(&another, Game::None), Next::NotNeeded);
        // Silence is waited out for a while, not for ever.
        for _ in 1..MAX_UNKNOWN {
            assert_eq!(look(&run, Game::Unknown), Next::Wait);
        }
        assert_eq!(look(&run, Game::Unknown), Next::GiveUp);
    }

    #[test]
    fn anything_short_of_the_state_asked_for_takes_the_full_path() {
        // On: not enabled, not running, failed, or restarted by systemd
        // since it was started (possibly crashing in a loop).
        for now in [
            unit("disabled", "active", Some(0)),
            unit("enabled-runtime", "active", Some(0)),
            unit("enabled", "inactive", Some(0)),
            unit("enabled", "activating", Some(0)),
            unit("enabled", "failed", Some(0)),
            unit("enabled", "active", Some(2)),
            unit("masked", "inactive", None),
        ] {
            assert!(!already_there(true, &now), "{now:?}");
        }
        // Off: still enabled, still running or stopping, or failed (which
        // has to be reset).
        for now in [
            unit("enabled", "inactive", Some(0)),
            unit("enabled-runtime", "inactive", Some(0)),
            unit("disabled", "active", Some(0)),
            unit("disabled", "deactivating", Some(0)),
            unit("disabled", "failed", Some(0)),
            unit("masked", "active", None),
            unit("static", "inactive", None),
        ] {
            assert!(!already_there(false, &now), "{now:?}");
        }
    }

    #[test]
    fn systemd_reloads_only_when_a_link_changed() {
        assert!(!changed(&[]));
        assert!(changed(&[(
            "symlink".into(),
            "/etc/systemd/system/multi-user.target.wants/falcond.service".into(),
            "/usr/lib/systemd/system/falcond.service".into(),
        )]));
        assert!(changed(&[(
            "unlink".into(),
            "/etc/systemd/system/multi-user.target.wants/falcond.service".into(),
            String::new(),
        )]));
    }

    #[test]
    fn a_damaged_record_blocks_neither_on_nor_off() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("game-backend.json");
        let kept = dir.path().join("game-backend.unusable.json");
        assert!(is_record_due(&record, true).unwrap());
        for damaged in ["", "{\"taken_at\": 1", "{}"] {
            for enabled in [true, false] {
                std::fs::write(&record, damaged).unwrap();
                assert_eq!(is_record_due(&record, enabled).unwrap(), enabled);
                assert!(!record.exists());
                assert_eq!(std::fs::read_to_string(&kept).unwrap(), damaged);
            }
        }
        let good = r#"{"taken_at": 1, "unit_file_state": "disabled", "was_active": false}"#;
        std::fs::write(&record, good).unwrap();
        assert!(!is_record_due(&record, true).unwrap());
        assert_eq!(std::fs::read_to_string(&record).unwrap(), good);
        // One that cannot be read stops the way in, not the way out.
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap();
        is_record_due(&record, true).unwrap_err();
        assert!(!is_record_due(&record, false).unwrap());
    }

    #[test]
    fn the_controlled_unit_is_fixed() {
        // Nothing a caller sends chooses the unit; it is a constant.
        assert_eq!(UNIT, "falcond.service");
        assert!(OWNERSHIP_RECORD.starts_with("/var/lib/bigame-mode/"));
        assert!(RELEASE_RECORD.starts_with("/var/lib/bigame-mode/"));
        // The UI reads both from the same places.
        assert_eq!(OWNERSHIP_RECORD, bigame_core::turbo::OWNERSHIP_RECORD);
        assert_eq!(RELEASE_RECORD, bigame_core::turbo::RELEASE_RECORD);
    }
}
