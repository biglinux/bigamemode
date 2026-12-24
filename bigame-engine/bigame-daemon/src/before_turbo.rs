//! What falcond changes system-wide and does not always put back.
//!
//! falcond (2.0.14) restores what a game's profile changed as the game exits
//! or falcond stops. Two things are left behind:
//!
//! * The scheduler its general configuration names, loaded as it starts, stays
//!   loaded when it stops.
//! * One killed during a game leaves that game's power profile and scheduler
//!   in force, and the falcond systemd starts in its place records them as the
//!   state to restore. A machine that loses power under a game is the same
//!   case: power-profiles-daemon keeps the profile across the boot.
//!
//! What was there is recorded before falcond is started, and put back once it
//! has stopped. Each part of the record goes when that part is back, so an
//! attempt that failed, or a helper killed half-way, is finished by the next.

use std::path::Path;
use std::time::Duration;

use anyhow::Context;
use bigame_core::systemd::{JobEnd, ManagerProxy, UnitState};
use bigame_core::turbo::{
    BEFORE_RECORD, BeforeTurbo, PowerBefore, SchedulerBefore, SchedulerSetup,
};
use tracing::{info, warn};
use zbus::zvariant::OwnedObjectPath;

/// The unit that loads sched-ext schedulers.
const SCX_LOADER: &str = "scx_loader.service";

/// How long `scx_loader` gets to restart, and its scheduler to come or go.
const LOADER_LIMIT: Duration = Duration::from_secs(10);

/// How long a scheduler the loader was told to stop gets to go. One that
/// stays was started by another program.
const UNLOAD_LIMIT: Duration = Duration::from_secs(3);

/// How long a daemon gets to answer: the helper's one lock is held meanwhile.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);

#[zbus::proxy(
    interface = "org.scx.Loader",
    default_service = "org.scx.Loader",
    default_path = "/org/scx/Loader"
)]
trait Loader {
    /// `mode` 0 is the scheduler's own default (`Auto`).
    #[zbus(name = "StartScheduler")]
    fn start_scheduler(&self, scheduler: &str, mode: u32) -> zbus::Result<()>;

    #[zbus(name = "StartSchedulerWithArgs")]
    fn start_scheduler_with_args(&self, scheduler: &str, args: &[String]) -> zbus::Result<()>;

    #[zbus(name = "StopScheduler")]
    fn stop_scheduler(&self) -> zbus::Result<()>;
}

/// When the running kernel started, as systemd says it: the unit's
/// `ProcSubset=pid` hides the kernel's boot id.
async fn kernel_started(connection: &zbus::Connection) -> Option<u64> {
    let read = async {
        ManagerProxy::new(connection)
            .await?
            .kernel_timestamp()
            .await
    };
    read.await
        .inspect_err(|e| warn!(error = %e, "systemd did not say when the kernel started"))
        .ok()
}

/// Whether something is still to be put back.
pub fn is_pending() -> bool {
    Path::new(BEFORE_RECORD).exists()
}

/// The record, brought to this boot when the machine restarted since: no
/// scheduler outlives one, and power-profiles-daemon keeps its profile, so
/// one that lost power under a game still has that game's.
///
/// A damaged record is set aside and counts as none: kept in its place, it
/// would refuse Turbo for good.
///
/// # Errors
/// Returns an error when there is a record that cannot be read or set aside.
#[expect(clippy::disallowed_methods, reason = "kept: sets a damaged file aside")]
async fn pending(connection: &zbus::Connection) -> anyhow::Result<Option<BeforeTurbo>> {
    let read = match BeforeTurbo::load() {
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            let kept = Path::new(BEFORE_RECORD).with_extension("unusable.json");
            std::fs::rename(BEFORE_RECORD, &kept)
                .context("the damaged record of what ran before Turbo could not be set aside")?;
            warn!(error = %e, kept = %kept.display(), "the record of what ran before Turbo is damaged; it was set aside");
            None
        }
        read => read.context("the record of what ran before Turbo could not be read")?,
    };
    let Some(mut record) = read else {
        return Ok(None);
    };
    let this_boot = kernel_started(connection).await;
    if record.is_from_another_boot(this_boot) {
        record.kernel_started = this_boot;
        if let Some(power) = &mut record.power {
            power.in_doubt = true;
        }
        if let Some(before) = &mut record.scheduler {
            *before = SchedulerBefore {
                falconds: std::mem::take(&mut before.falconds),
                ..scheduler_at_boot(connection).await
            };
        }
    }
    Ok(Some(record))
}

/// [`pending`] where nothing can be reported but the journal.
async fn pending_or_none(connection: &zbus::Connection) -> Option<BeforeTurbo> {
    pending(connection)
        .await
        .inspect_err(|e| warn!("{e:#}"))
        .ok()
        .flatten()
}

/// Whether falcond may have left what a game changed, so that one started
/// now would take it as the state to restore.
pub async fn is_in_doubt(connection: &zbus::Connection) -> bool {
    match pending(connection).await {
        Ok(record) => record.is_some_and(|record| {
            record.power.is_some_and(|power| power.in_doubt)
                || record.scheduler.is_some_and(|before| before.in_doubt)
        }),
        Err(e) => {
            warn!("{e:#}");
            true
        }
    }
}

/// Record what is in force before a stopped falcond is started, after putting
/// back what an earlier one left. A part that cannot be put back stays as
/// recorded: what is in force is falcond's.
///
/// # Errors
/// Returns an error when the last one cannot be read or this one written:
/// falcond is not to be started then, or what it changes would have no way
/// back.
pub async fn remember(connection: &zbus::Connection, crashed: bool) -> anyhow::Result<()> {
    if is_pending() {
        put_back(connection, crashed).await;
    }
    let mut record = pending(connection).await?.unwrap_or_default();
    record.kernel_started = kernel_started(connection).await;
    if record.power.is_none() {
        record.power = power_in_force().await;
    }
    if record.scheduler.is_none() {
        record.scheduler = Some(scheduler_in_force(connection).await);
    }
    if let (Some(before), Some(general)) = (&mut record.scheduler, general_scheduler()) {
        note_general(before, general);
    }
    save(&record)?;
    // It is there for a machine that loses power under a game, so it and its
    // name reach the disk; Turbo does not wait for one that is busy.
    tokio::task::spawn_blocking(|| {
        let record = Path::new(BEFORE_RECORD);
        for written in [Some(record), record.parent()].into_iter().flatten() {
            if let Err(e) = std::fs::File::open(written).and_then(|f| f.sync_all()) {
                warn!(error = %e, "the record of what ran before Turbo may not survive a power loss");
            }
        }
    });
    Ok(())
}

/// Record what a running falcond is taken to have found, when Big Game Mode
/// did not start it, and the scheduler its configuration names, which may be
/// about to name another. `holds_no_game`: the power profile in force is not
/// a game's.
///
/// # Errors
/// Returns an error when it cannot be read or written.
pub async fn adopt(connection: &zbus::Connection, holds_no_game: bool) -> anyhow::Result<()> {
    let Some(mut record) = pending(connection).await? else {
        let mut record = adopted(connection).await;
        if holds_no_game {
            record.power = power_in_force().await;
        }
        return save(&record);
    };
    let (Some(before), Some(general)) = (&mut record.scheduler, general_scheduler()) else {
        return Ok(());
    };
    if note_general(before, general) {
        save(&record)?;
    }
    Ok(())
}

/// Add the scheduler falcond's configuration names to those it named before,
/// once each: [`before_restart`] reads a second name as a change. Returns
/// whether it was added.
fn note_general(before: &mut SchedulerBefore, general: String) -> bool {
    let is_new = !before.falconds.contains(&general);
    if is_new {
        before.falconds.push(general);
    }
    is_new
}

/// Keep that falcond crashed before systemd is made to forget it.
pub async fn note_crash(connection: &zbus::Connection) {
    if let Some(mut record) = pending_or_none(connection).await {
        put_in_doubt(&mut record);
        save_progress(&record);
    }
}

async fn power_in_force() -> Option<PowerBefore> {
    let profile = blocking(bigame_core::dbus::power_profile_get).await??;
    Some(PowerBefore {
        profile,
        in_doubt: false,
    })
}

/// What a falcond Big Game Mode did not start is taken to have found: the
/// boot's own scheduler. The power profile it found is not known.
async fn adopted(connection: &zbus::Connection) -> BeforeTurbo {
    BeforeTurbo {
        kernel_started: kernel_started(connection).await,
        power: None,
        scheduler: Some(SchedulerBefore {
            falconds: general_scheduler().into_iter().collect(),
            ..scheduler_at_boot(connection).await
        }),
    }
}

async fn scheduler_in_force(connection: &zbus::Connection) -> SchedulerBefore {
    let name = bigame_core::running::loaded_scheduler();
    let setup = match &name {
        Some(name) => loaders_setup(connection, name).await,
        None => None,
    };
    SchedulerBefore {
        name,
        setup,
        loader_was_off: loader(connection)
            .await
            .is_some_and(|unit| !unit.is_active()),
        ..SchedulerBefore::default()
    }
}

/// What a boot leaves in force, as far as can be told.
async fn scheduler_at_boot(connection: &zbus::Connection) -> SchedulerBefore {
    let loader_was_off = loader(connection)
        .await
        .is_some_and(|unit| !unit.is_installed() || unit.is_masked() || unit.is_disabled());
    SchedulerBefore {
        name: if loader_was_off {
            None
        } else {
            loaders_default(connection).await
        },
        loader_was_off,
        ..SchedulerBefore::default()
    }
}

async fn loader(connection: &zbus::Connection) -> Option<UnitState> {
    bigame_core::systemd::unit_state(connection, SCX_LOADER)
        .await
        .inspect_err(|e| warn!(error = %e, "systemd did not say whether scx_loader runs"))
        .ok()
}

fn save(record: &BeforeTurbo) -> anyhow::Result<()> {
    let json = serde_json::to_vec_pretty(record)?;
    crate::write_atomic(Path::new(BEFORE_RECORD), &json, 0o644)
        .context("what runs before Turbo could not be recorded")
}

/// [`save`] once falcond has changed things: putting them back matters more
/// than the note of how far it went.
fn save_progress(record: &BeforeTurbo) {
    if let Err(e) = save(record) {
        warn!(error = %format!("{e:#}"), "the restoration goes on");
    }
}

/// Forget what ran before Turbo, once it is back or falcond is no longer Big
/// Game Mode's. Returns whether it is: a record that stays would have a later
/// choice undone.
pub fn forget() -> bool {
    match std::fs::remove_file(BEFORE_RECORD) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            warn!(error = %e, "the record of what ran before Turbo could not be removed");
            false
        }
        _ => true,
    }
}

/// Put back what a stopped falcond left. `crashed` says it did not stop on
/// request, so a game's settings may be in force and not only its general
/// scheduler. Returns whether everything is back; what is not stays recorded
/// for the next attempt.
pub async fn put_back(connection: &zbus::Connection, crashed: bool) -> bool {
    let mut record = match pending(connection).await {
        Ok(Some(record)) => record,
        Ok(None) => adopted(connection).await,
        Err(e) => {
            warn!("{e:#}");
            return false;
        }
    };
    if crashed {
        put_in_doubt(&mut record);
    }
    // What is back is the person's to change until falcond runs again.
    if put_scheduler_back(connection, &mut record).await {
        record.scheduler = None;
    }
    if put_power_back(record.power.as_ref()).await {
        record.power = None;
    }
    if record.scheduler.is_some() || record.power.is_some() {
        save_progress(&record);
        warn!("not everything falcond changed was put back; the next Turbo off tries again");
        return false;
    }
    forget()
}

fn put_in_doubt(record: &mut BeforeTurbo) {
    if let Some(power) = &mut record.power {
        power.in_doubt = true;
    }
    if let Some(before) = &mut record.scheduler {
        before.in_doubt = true;
    }
}

async fn put_power_back(before: Option<&PowerBefore>) -> bool {
    let Some(before) = before.filter(|before| before.in_doubt) else {
        return true;
    };
    let Some(current) = blocking(bigame_core::dbus::power_profile_get)
        .await
        .flatten()
    else {
        // Unread, it may still be the game's, unless what keeps it is gone.
        return before.to_put_back(Some("performance")).is_none()
            || blocking(bigame_core::dbus::power_profiles_gone)
                .await
                .unwrap_or(false);
    };
    let Some(profile) = before.to_put_back(Some(&current)) else {
        return true;
    };
    let profile = profile.to_owned();
    info!(
        profile,
        "falcond stopped without putting the power profile back; doing it"
    );
    blocking(move || bigame_core::dbus::power_profile_set(&profile))
        .await
        .unwrap_or(false)
}

async fn put_scheduler_back(connection: &zbus::Connection, record: &mut BeforeTurbo) -> bool {
    let Some(before) = record.scheduler.clone() else {
        return true;
    };
    let default = loaders_default(connection).await;
    let general = general_scheduler();
    let loaders = loaders_scheduler(connection).await;
    let loaded = loaded_scheduler(loaders.as_ref(), before.name.as_deref()).await;
    let known = bigame_core::status::last_written().map_or_else(Vec::new, |s| s.available_scx);
    if loaded == before.name && before.loader_was_off {
        return loaders.is_none() || stop_loader().await;
    }
    // falcond loads one only through the loader.
    if loaded.is_some() && loaders.as_ref() != Some(&loaded) {
        return true;
    }
    if loaded == before.name {
        let falconds = loaded.as_ref().is_some_and(|loaded| {
            before.falconds.contains(loaded) || general.as_ref() == Some(loaded)
        });
        if !is_set_up_anew(connection, &before, falconds).await {
            return true;
        }
    } else if loaded.is_none() && is_unknown_to_falcond(before.name.as_deref(), &known) {
        info!(
            before = ?before.name,
            "falcond cannot name the scheduler it unloaded for a game; putting it back"
        );
    } else if !is_to_undo(
        loaded.as_deref(),
        default.as_deref(),
        general.as_deref(),
        &before,
    ) {
        return true;
    }
    info!(
        ?loaded,
        before = ?before.name,
        "falcond left its scheduler loaded; putting back what ran before"
    );
    // Kept before the first change, which is what the next attempt would
    // otherwise take for somebody's choice.
    if let Some(before) = &mut record.scheduler {
        before.unloaded = true;
    }
    save_progress(record);
    // Restarted, the loader ends the scheduler it runs and starts its default,
    // by the settings it reads then.
    let runs = if before.loader_was_off {
        if !stop_loader().await {
            return false;
        }
        None
    } else {
        if !restart_loader().await {
            return false;
        }
        loaders_default(connection).await
    };
    if !wait_for_scheduler(runs.as_deref()).await {
        return false;
    }
    if runs == before.name && is_set_up(connection, &before).await {
        return true;
    }
    // The loader says yes to starting one while another runs, and does not.
    if runs.is_some() {
        let stopped =
            answered(async { LoaderProxy::new(connection).await?.stop_scheduler().await });
        if let Err(e) = stopped.await {
            warn!(error = %e, "scx_loader did not stop the scheduler it starts at boot");
            return false;
        }
        if !wait_for_scheduler(None).await {
            return false;
        }
    }
    let Some(name) = before.name else {
        return true;
    };
    let SchedulerSetup { mode, args } = before.setup.unwrap_or_default();
    let started = answered(async {
        let proxy = LoaderProxy::new(connection).await?;
        let scheduler = format!("scx_{name}");
        if args.is_empty() {
            proxy.start_scheduler(&scheduler, mode).await
        } else {
            proxy.start_scheduler_with_args(&scheduler, &args).await
        }
    });
    if let Err(e) = started.await {
        warn!(scheduler = name, error = %e, "the scheduler that ran before Turbo could not be started");
        return false;
    }
    wait_for_scheduler(Some(&name)).await
}

/// The scheduler in force, or about to be. `loaders`: what a running loader
/// says. It names the one it was asked for at once, and still does if that
/// one fails or another program's holds the kernel; the kernel names it a
/// second or two later, attached. One it was told to stop goes later too.
async fn loaded_scheduler(
    loaders: Option<&Option<String>>,
    before: Option<&str>,
) -> Option<String> {
    let kernels = bigame_core::running::loaded_scheduler();
    match loaders {
        Some(Some(name)) if kernels.is_none() && Some(name.as_str()) != before => {
            return Some(name.clone());
        }
        Some(Some(name)) if wait_for_scheduler(Some(name)).await => return Some(name.clone()),
        Some(None) if kernels.is_some() => {
            comes_into_force(None, UNLOAD_LIMIT).await;
        }
        _ => {}
    }
    bigame_core::running::loaded_scheduler()
}

/// Whether `scx_loader` runs the scheduler as it did before, when that is
/// known.
async fn is_set_up(connection: &zbus::Connection, before: &SchedulerBefore) -> bool {
    match (&before.name, &before.setup) {
        (Some(name), Some(setup)) => loaders_setup(connection, name)
            .await
            .is_none_or(|now| now == *setup),
        _ => true,
    }
}

/// Whether the scheduler that ran before runs in another way because of
/// falcond: as its configuration does, when it is one of `falconds`, or
/// without the arguments it had. falcond puts one back after a game by name
/// and mode.
async fn is_set_up_anew(
    connection: &zbus::Connection,
    before: &SchedulerBefore,
    falconds: bool,
) -> bool {
    let (Some(name), Some(setup)) = (&before.name, &before.setup) else {
        return false;
    };
    loaders_setup(connection, name)
        .await
        .is_some_and(|now| now != *setup && (falconds || now.args.is_empty()))
}

/// Whether falcond said which schedulers it knows and `scheduler` is not one:
/// it takes that one for none, and unloads it as a game ends.
fn is_unknown_to_falcond(scheduler: Option<&str>, known: &[String]) -> bool {
    scheduler.is_some_and(|name| {
        !known.is_empty() && !known.iter().any(|k| plain_name(k).as_deref() == Some(name))
    })
}

/// Whether `loaded`, which is not the scheduler that ran `before`, is there
/// because of falcond: one its `general` configuration names, or did; after a
/// crash, any; the loader's `default`, when falcond started the loader; or,
/// once Big Game Mode unloaded falcond's, that default or none. Another one
/// was chosen by someone else while Turbo was on, and stays.
fn is_to_undo(
    loaded: Option<&str>,
    default: Option<&str>,
    general: Option<&str>,
    before: &SchedulerBefore,
) -> bool {
    let Some(name) = loaded else {
        return before.unloaded;
    };
    before.in_doubt
        || loaded == general
        || before.falconds.iter().any(|falconds| falconds == name)
        || (loaded == default && (before.unloaded || before.loader_was_off))
}

/// Before a running falcond is restarted for a configuration it reads only as
/// it starts. When that names another scheduler, what ran before the one it
/// loaded is put back, or it would take that one as the one to put back after
/// every game. That it `crashed` is kept: systemd forgets it at the restart.
pub async fn before_restart(connection: &zbus::Connection, crashed: bool) {
    let Some(mut record) = pending_or_none(connection).await else {
        return;
    };
    if crashed {
        put_in_doubt(&mut record);
    }
    let general = Vec::from_iter(general_scheduler());
    let renamed = record
        .scheduler
        .as_ref()
        .is_some_and(|before| before.falconds != general);
    if renamed {
        let back = put_scheduler_back(connection, &mut record).await;
        if let Some(before) = &mut record.scheduler {
            if back {
                before.unloaded = false;
                before.in_doubt = false;
                before.falconds = general;
            } else {
                for name in general {
                    note_general(before, name);
                }
            }
        }
    }
    if renamed || crashed {
        save_progress(&record);
    }
}

/// The scheduler falcond's general configuration names.
fn general_scheduler() -> Option<String> {
    plain_name(&bigame_core::config::read().ok()?.scx_sched)
}

/// The scheduler `scx_loader` starts by itself: what it says, since it can
/// also keep a default of its own, or its files while it does not run.
async fn loaders_default(connection: &zbus::Connection) -> Option<String> {
    if let Some(name) = ask_loader::<String>(connection, "DefaultScheduler").await {
        return plain_name(&name);
    }
    let files = bigame_core::health::SCX_LOADER_CONFIGS.map(Path::new);
    plain_name(&bigame_core::health::scx_loader_default(&files)?.0)
}

/// The scheduler a running `scx_loader` says it runs (`Some(None)`: none).
async fn loaders_scheduler(connection: &zbus::Connection) -> Option<Option<String>> {
    ask_loader::<String>(connection, "CurrentScheduler")
        .await
        .map(|name| plain_name(&name))
}

/// How `scx_loader` runs `scheduler`, if it is what runs it.
async fn loaders_setup(connection: &zbus::Connection, scheduler: &str) -> Option<SchedulerSetup> {
    if loaders_scheduler(connection).await??.as_str() != scheduler {
        return None;
    }
    Some(SchedulerSetup {
        mode: ask_loader(connection, "SchedulerMode").await?,
        args: ask_loader(connection, "CurrentSchedulerArgs").await?,
    })
}

/// `property` of a running `scx_loader`. `None` when it does not run, since
/// asking would start it, or does not say.
async fn ask_loader<T>(connection: &zbus::Connection, property: &'static str) -> Option<T>
where
    T: TryFrom<zbus::zvariant::OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    let read = answered(async {
        let bus = zbus::fdo::DBusProxy::new(connection).await?;
        if !bus
            .name_has_owner(zbus::names::WellKnownName::try_from("org.scx.Loader")?.into())
            .await?
        {
            return Ok(None);
        }
        let loader = LoaderProxy::builder(connection)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await?;
        loader.inner().get_property::<T>(property).await.map(Some)
    });
    read.await
        .inspect_err(|e| warn!(error = %e, "scx_loader did not say what it runs"))
        .ok()
        .flatten()
}

/// `scx_lavd` and `lavd` as the kernel names it; `none`, nothing and the
/// loader's `unknown` as `None`.
fn plain_name(name: &str) -> Option<String> {
    let name = name.trim();
    let name = name.strip_prefix("scx_").unwrap_or(name);
    (!matches!(name, "" | "none" | "unknown")).then(|| name.to_owned())
}

/// Restart `scx_loader`, which ends the scheduler it runs. Its own
/// `StopScheduler` does not return it to what it starts at boot.
async fn restart_loader() -> bool {
    loader_job(async |manager| manager.restart_unit(SCX_LOADER, "replace").await).await
}

async fn stop_loader() -> bool {
    loader_job(async |manager| manager.stop_unit(SCX_LOADER, "replace").await).await
}

async fn loader_job(
    submit: impl AsyncFnOnce(&ManagerProxy<'_>) -> zbus::Result<OwnedObjectPath>,
) -> bool {
    match crate::backend::run_job(submit, LOADER_LIMIT).await {
        Ok(JobEnd::Done) => true,
        other => {
            warn!(?other, "scx_loader could not be restarted or stopped");
            false
        }
    }
}

/// Wait for the kernel to run `name` (`None`: its own scheduler).
async fn wait_for_scheduler(name: Option<&str>) -> bool {
    let came = comes_into_force(name, LOADER_LIMIT).await;
    if !came {
        warn!(?name, "the scheduler asked for did not come into force");
    }
    came
}

async fn comes_into_force(name: Option<&str>, limit: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while bigame_core::running::loaded_scheduler().as_deref() != name {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::time::timeout(ANSWER_LIMIT, tokio::task::spawn_blocking(f))
        .await
        .ok()?
        .ok()
}

async fn answered<T>(call: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    tokio::time::timeout(ANSWER_LIMIT, call)
        .await
        .unwrap_or_else(|_| Err(zbus::Error::Failure("no answer in time".into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scheduler_named_again_is_no_change() {
        let mut before = SchedulerBefore::default();
        assert!(note_general(&mut before, "lavd".into()));
        assert!(!note_general(&mut before, "lavd".into()));
        assert!(note_general(&mut before, "bpfland".into()));
        assert_eq!(before.falconds, ["lavd", "bpfland"]);
    }

    #[test]
    fn only_falconds_own_scheduler_is_undone() {
        let (lavd, bpfland, cosmos) = (Some("lavd"), Some("bpfland"), Some("cosmos"));
        let before = |falconds: &[&str]| SchedulerBefore {
            name: Some("rusty".into()),
            falconds: falconds.iter().map(|name| (*name).to_owned()).collect(),
            ..SchedulerBefore::default()
        };
        let undo =
            |loaded, general, before: &SchedulerBefore| is_to_undo(loaded, cosmos, general, before);
        let healthy = before(&["lavd"]);
        assert!(undo(lavd, lavd, &healthy), "its own");
        assert!(undo(lavd, None, &healthy), "as it started");
        assert!(
            undo(lavd, bpfland, &before(&["lavd", "bpfland"])),
            "of an earlier start"
        );
        assert!(!undo(None, lavd, &healthy), "unloaded since");
        assert!(!undo(bpfland, lavd, &healthy), "chosen since");
        assert!(!undo(cosmos, lavd, &healthy), "chosen since");

        let crashed = SchedulerBefore {
            in_doubt: true,
            ..before(&[])
        };
        assert!(undo(lavd, None, &crashed), "a game's");

        let half_done = SchedulerBefore {
            unloaded: true,
            ..before(&["lavd"])
        };
        assert!(undo(None, lavd, &half_done), "not started yet");
        assert!(
            undo(cosmos, lavd, &half_done),
            "not started over the boot's"
        );
        assert!(!undo(bpfland, lavd, &half_done), "chosen since");

        let loader_was_off = SchedulerBefore {
            loader_was_off: true,
            ..before(&[])
        };
        assert!(undo(cosmos, None, &loader_was_off), "came with the loader");
        assert!(!undo(bpfland, None, &loader_was_off), "chosen since");
    }

    #[test]
    fn a_scheduler_falcond_cannot_name_is_known_by_its_list() {
        let known = ["scx_bpfland".to_owned(), "scx_lavd".to_owned()];
        assert!(is_unknown_to_falcond(Some("eevdf"), &known));
        assert!(!is_unknown_to_falcond(Some("lavd"), &known));
        assert!(!is_unknown_to_falcond(None, &known), "none ran");
        assert!(
            !is_unknown_to_falcond(Some("eevdf"), &[]),
            "falcond did not say"
        );
    }

    #[test]
    fn scheduler_names_compare_as_the_kernel_says_them() {
        assert_eq!(plain_name(" scx_lavd\n").as_deref(), Some("lavd"));
        assert_eq!(plain_name("lavd").as_deref(), Some("lavd"));
        assert_eq!(plain_name("none"), None);
        assert_eq!(plain_name("unknown"), None);
        assert_eq!(plain_name(""), None);
    }
}
