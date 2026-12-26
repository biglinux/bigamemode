//! Turbo Mode: the master switch.
//!
//! ```text
//! Turbo OFF = Big Game Mode does not intervene in games.
//! Turbo ON  = Big Game Mode may detect games and apply optimizations.
//! ```
//!
//! falcond is a separate service that applies a profile to every game it
//! matches, whatever else is set, so Turbo switches falcond itself, not only
//! the Booster plan. It owns the whole flow, in a fixed order:
//!
//! ```text
//! ON:  conflicts noted → falcond profile set corrected → falcond enabled and
//!      started (verified by systemd and falcond's own status) → Booster's
//!      global plan (evidence-gated, owner-aware) → report
//! OFF: falcond stopped and disabled (it restores any game profile it holds)
//!      → Booster's journal restored → report
//! ```
//!
//! A falcond that does not start leaves Turbo off, and then neither the
//! Booster nor the preset is applied: what a failed start left behind is
//! taken away instead, so an "off" never hides a frame cap.
//!
//! OFF undoes in reverse order on purpose. falcond's snapshot of a running
//! game is taken *after* Booster's changes, so it must be put back first;
//! restoring Booster first and then stopping falcond would write Booster's
//! values back as falcond's "baseline".
//!
//! **Turbo's state is falcond's state as systemd reports it**, not a flag of
//! ours. There is one source of truth, and it cannot say "off" while falcond
//! is running. On a machine without falcond, the Booster journal decides.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::booster::BoosterEngine;
use crate::booster::knob::Knob;
use crate::booster::plan::Skipped;
use crate::booster::report::Report as BoosterReport;
use crate::capabilities::Capabilities;
use crate::text::{Arg, N_, Text};

/// The unit Turbo switches.
pub const BACKEND_UNIT: &str = "falcond.service";

/// Where the pre-ownership record is published by the helper.
pub const OWNERSHIP_RECORD: &str = "/var/lib/bigame-mode/game-backend.json";

/// Where the helper notes a hand-back, until Big Game Mode takes charge again.
pub const RELEASE_RECORD: &str = "/var/lib/bigame-mode/game-backend.released.json";

/// What ran before falcond was started, kept by the helper until it has been
/// put back: there while Turbo is off, something is still to be restored.
pub const BEFORE_RECORD: &str = "/var/lib/bigame-mode/before-turbo.json";

/// How `scx_loader` runs a scheduler: in a mode, or with arguments of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerSetup {
    /// The loader's number for the mode; 0 is the scheduler's own default.
    pub mode: u32,
    /// The arguments given in place of a mode.
    pub args: Vec<String>,
}

/// What [`BEFORE_RECORD`] holds: what was in force before falcond ran, each
/// part until it is back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeTurbo {
    /// When that kernel started: no scheduler outlives a boot.
    pub kernel_started: Option<u64>,
    pub power: Option<PowerBefore>,
    pub scheduler: Option<SchedulerBefore>,
}

/// The power profile in force before falcond ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerBefore {
    pub profile: String,
    /// falcond ended without putting back what a game changed.
    pub in_doubt: bool,
}

/// The sched-ext scheduler in force before falcond ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerBefore {
    /// As the kernel names it (`lavd`); `None` when none was loaded.
    pub name: Option<String>,
    /// How it ran, when `scx_loader` is what ran it.
    pub setup: Option<SchedulerSetup>,
    /// `scx_loader` did not run: falcond starts it by asking for a scheduler,
    /// and it then loads its own default too.
    pub loader_was_off: bool,
    /// What falcond's general configuration named each time it started since.
    pub falconds: Vec<String>,
    /// falcond ended without putting back what a game changed.
    pub in_doubt: bool,
    /// Big Game Mode unloaded the scheduler: none loaded, or the boot's own,
    /// is its doing and not anyone's choice.
    pub unloaded: bool,
}

/// The power profile a game's falcond profile asks for.
const BOOSTED: &str = "performance";

/// Held for a whole switch, or a whole clean-up after one: a clean-up that
/// found Turbo off must not undo a Turbo switched on since. Taken before any
/// other lock, and held across the calls to the helper.
static SWITCHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl BeforeTurbo {
    /// The record, when there is one.
    ///
    /// # Errors
    /// `InvalidData` when it is damaged, or the error that kept it from being
    /// read.
    pub fn load() -> std::io::Result<Option<Self>> {
        Self::load_from(std::path::Path::new(BEFORE_RECORD))
    }

    fn load_from(path: &std::path::Path) -> std::io::Result<Option<Self>> {
        let bytes = match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            read => read?,
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Whether the machine restarted since the record was taken.
    #[must_use]
    pub fn is_from_another_boot(&self, kernel_started: Option<u64>) -> bool {
        self.kernel_started
            .zip(kernel_started)
            .is_some_and(|(then, now)| then != now)
    }

    /// The power profile falcond may have left changed, if it is `current`.
    #[must_use]
    pub fn power_due(&self, current: Option<&str>) -> Option<&str> {
        self.power.as_ref()?.to_put_back(current)
    }

    /// What, with falcond stopped, is still not as recorded. Asks
    /// power-profiles-daemon, so not for an async context.
    #[must_use]
    pub fn still_left(&self) -> Vec<Text> {
        let mut left = Vec::new();
        if self
            .power_due(crate::dbus::power_profile_get().as_deref())
            .is_some()
        {
            left.push(Knob::PowerProfile.title_text());
        }
        let loaded = crate::running::loaded_scheduler();
        if self
            .scheduler
            .as_ref()
            .is_some_and(|before| before.is_left(loaded.as_deref()))
        {
            left.push(Text::plain(N_("Scheduler")));
        }
        left
    }
}

impl PowerBefore {
    /// The profile to return to after a falcond that may not have put it
    /// back, unless something else than falcond's was chosen since.
    #[must_use]
    pub fn to_put_back(&self, current: Option<&str>) -> Option<&str> {
        (self.profile != BOOSTED && current == Some(BOOSTED)).then_some(self.profile.as_str())
    }
}

impl SchedulerBefore {
    /// Whether, with falcond stopped, `loaded` is not the scheduler recorded.
    #[must_use]
    pub fn is_left(&self, loaded: Option<&str>) -> bool {
        loaded != self.name.as_deref() && (loaded.is_some() || self.unloaded)
    }
}

/// Whether Turbo is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Nothing intervenes in games.
    Off,
    /// falcond runs (or, without falcond, Booster changes are in force).
    On,
}

/// Read Turbo's state from the systems that hold it.
///
/// # Errors
/// Returns an error if systemd cannot be reached.
pub async fn state() -> Result<State> {
    let connection = zbus::Connection::system().await?;
    let unit = crate::systemd::unit_state(&connection, BACKEND_UNIT).await?;
    Ok(if is_on(&unit) { State::On } else { State::Off })
}

/// Whether Turbo is on, for falcond's unit as read: its state when it governs
/// Turbo, otherwise the Booster's.
#[must_use]
pub fn is_on(unit: &crate::systemd::UnitState) -> bool {
    if backend_governs(unit) {
        unit.is_active()
    } else {
        general_settings_on(BoosterEngine::is_active(), Report::load_last().as_ref())
    }
}

/// Changes in force after a Turbo off are what it could not put back, not a
/// Turbo that is on.
fn general_settings_on(in_force: bool, last: Option<&Report>) -> bool {
    in_force && last.is_none_or(|report| report.turned_on)
}

/// Why Turbo works without falcond, and so without per-game profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WithoutFalcond {
    /// It is not installed.
    NotInstalled,
    /// An administrator masked its service, which is respected.
    Masked,
    /// The installed build crashed on this processor.
    CannotRun,
}

/// Why `unit`, falcond's, cannot be Turbo's, if it cannot. One masked while
/// it runs still is, until it is stopped.
#[must_use]
pub fn without_falcond(unit: &crate::systemd::UnitState) -> Option<WithoutFalcond> {
    if !unit.is_installed() {
        Some(WithoutFalcond::NotInstalled)
    } else if crate::falcond_compat::crashes_here() {
        Some(WithoutFalcond::CannotRun)
    } else {
        (unit.is_masked() && !unit.is_active()).then_some(WithoutFalcond::Masked)
    }
}

/// Whether Turbo's state is falcond's ([`without_falcond`]). Otherwise Turbo is the Booster's, as without
/// falcond. Every surface that reads Turbo from falcond's unit asks this
/// first: an inactive falcond that does not govern is not a Turbo off.
#[must_use]
pub fn backend_governs(unit: &crate::systemd::UnitState) -> bool {
    without_falcond(unit).is_none()
}

/// falcond's unit as systemd reports it now, or `None` if systemd could not
/// be asked. For the UI's worker threads.
#[must_use]
pub fn read_backend() -> Option<crate::systemd::UnitState> {
    crate::systemd::read_unit(BACKEND_UNIT)
}

/// Put back Booster changes left in force while Turbo is off.
///
/// With falcond installed, Turbo's state is falcond's unit, and Booster's
/// changes are undone by Turbo off. When that did not happen — falcond was
/// stopped from outside, Turbo off failed half-way, the application was
/// killed between the two — every surface says Off while the changes stay.
/// Called when the application starts. Returns how many knobs were restored.
///
/// # Errors
/// Returns an error if systemd or the journal cannot be read.
pub async fn reconcile() -> Result<usize> {
    let _turn = SWITCHING.lock().await;
    put_leftovers_back().await
}

/// [`reconcile`] for a caller that holds [`SWITCHING`].
async fn put_leftovers_back() -> Result<usize> {
    let connection = zbus::Connection::system().await?;
    let unit = crate::systemd::unit_state(&connection, BACKEND_UNIT).await?;
    if !is_settled_off(&unit) || !BoosterEngine::is_active() {
        return Ok(0);
    }
    tracing::info!(target: "turbo", "Turbo is off but Booster changes are in force; restoring them");
    let outcomes = BoosterEngine::deactivate().await?;
    Ok(outcomes.iter().filter(|o| o.status.is_ok()).count())
}

/// Whether Turbo is off and stays so: a unit that is `activating` is a falcond
/// systemd restarts after a crash.
fn is_settled_off(unit: &crate::systemd::UnitState) -> bool {
    !is_on(unit)
        && (!backend_governs(unit) || matches!(unit.active_state.as_str(), "inactive" | "failed"))
}

/// Blocking variant of [`reconcile`], for the application's startup thread.
///
/// # Errors
/// As [`reconcile`].
pub fn reconcile_blocking() -> Result<usize> {
    block_on(reconcile())
}

/// Run `work` to its end on this thread.
fn block_on(work: impl Future<Output = Result<usize>>) -> Result<usize> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(work)
}

/// Whether Big Game Mode has taken charge of falcond, and since when.
#[must_use]
pub fn owned_since() -> Option<u64> {
    let text = std::fs::read_to_string(OWNERSHIP_RECORD).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("taken_at")?.as_u64()
}

/// Who is in charge of falcond's service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// falcond is not installed: there is nothing to manage.
    NotInstalled,
    /// Big Game Mode switches it with Turbo, since this Unix time; handing it
    /// back restores the state recorded then.
    Managed {
        /// When the state before Big Game Mode was recorded.
        since: u64,
    },
    /// It was handed back at this Unix time, and has been left alone since.
    HandedBack {
        /// When it was handed back.
        at: u64,
    },
    /// Big Game Mode has never changed it.
    NeverManaged,
}

impl Control {
    /// Whether taking control makes sense: falcond is there and Big Game Mode
    /// is not managing it.
    #[must_use]
    pub fn can_take(self) -> bool {
        matches!(self, Self::HandedBack { .. } | Self::NeverManaged)
    }
}

/// Who is in charge, from whether falcond is installed and the two records
/// the helper keeps. The ownership record wins: the helper removes the
/// release note whenever it records ownership again, and a note left over by
/// a failed removal must not hide that Big Game Mode manages falcond.
#[must_use]
pub fn control_from(installed: bool, owned: Option<u64>, released: Option<u64>) -> Control {
    match (installed, owned, released) {
        (false, _, _) => Control::NotInstalled,
        (true, Some(since), _) => Control::Managed { since },
        (true, None, Some(at)) => Control::HandedBack { at },
        (true, None, None) => Control::NeverManaged,
    }
}

/// When falcond was handed back, while Big Game Mode has not taken it again.
#[must_use]
pub fn released_at() -> Option<u64> {
    let text = std::fs::read_to_string(RELEASE_RECORD).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("released_at")?.as_u64()
}

/// Who is in charge of falcond now, for the UI's worker threads.
///
/// # Errors
/// Returns an error if systemd cannot be reached.
pub fn control_blocking() -> Result<Control> {
    let unit = read_backend()
        .ok_or_else(|| anyhow::anyhow!("systemd could not be asked about {BACKEND_UNIT}"))?;
    Ok(control_from(
        unit.is_installed(),
        owned_since(),
        released_at(),
    ))
}

/// Take charge of falcond again after it was handed back (or before
/// Big Game Mode ever changed it).
///
/// Exactly what the first Turbo switch did: the helper records falcond's
/// state as it is now — so a later hand-back restores *this* — and the
/// service follows Turbo from then on. Turbo's state is falcond's state, so
/// the switch is asked for the state falcond is already in: a running falcond
/// stays running and is enabled; a stopped one stays stopped and is disabled,
/// which is what Turbo off means. Nothing is restarted, so a game's profile
/// is not torn down. Returns the control read back afterwards.
///
/// No method of its own on the helper: `SetGameBackend` already records
/// ownership before its first change, under the same Polkit action.
///
/// # Errors
/// Returns an error if falcond is not installed, the helper refuses or fails,
/// or no ownership record is there afterwards.
pub async fn take_back() -> Result<Control> {
    let connection = zbus::Connection::system().await?;
    let unit = crate::systemd::unit_state(&connection, BACKEND_UNIT).await?;
    if !unit.is_installed() {
        anyhow::bail!(crate::error::UserError::plain(N_(
            "falcond is not installed"
        )));
    }
    let want = if unit.is_active() {
        "active"
    } else {
        "inactive"
    };
    let proxy = crate::dbus_client::daemon_proxy().await?;
    let reached = proxy.set_game_backend(unit.is_active()).await?;
    if reached != want {
        anyhow::bail!(crate::error::UserError::with(
            N_("falcond is %s, not %s as it was"),
            [reached.as_str(), want]
        ));
    }
    let now = control_from(true, owned_since(), released_at());
    if !matches!(now, Control::Managed { .. }) {
        anyhow::bail!(crate::error::UserError::plain(N_(
            "The helper did not record falcond's state"
        )));
    }
    tracing::info!(target: "turbo", reached, "took control of falcond again");
    Ok(now)
}

/// Blocking variant of [`take_back`], for the UI's worker threads.
///
/// # Errors
/// As [`take_back`].
pub fn take_back_blocking() -> Result<Control> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(take_back())
}

// ── Report ───────────────────────────────────────────────────────────────────

/// Which part of the report an item belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    /// Changed, and read back to confirm.
    Verified,
    /// Put back to what it was.
    Restored,
    /// Managed per game by another component, which this one leaves alone.
    ManagedPerGame,
    /// Considered and deliberately not applied.
    Skipped,
    /// Not possible on this machine.
    Unavailable,
    /// A second controller of the same state, deliberately not used.
    ConflictAvoided,
    /// Attempted and did not take effect.
    Failed,
}

/// What an item is about, so the UI can title it in the user's language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "name")]
pub enum Kind {
    /// falcond's per-game optimization as a whole.
    GameBackend,
    /// Feral `GameMode`.
    GameMode,
    /// The sched-ext scheduler.
    Scheduler,
    /// A Booster knob, by its title in English; [`Item::title`] carries it
    /// translatable.
    Knob(String),
}

/// One line of the report.
///
/// `kind` and `detail` stay in English next to the translatable `title` and
/// `text`, so a report written by this build still reads in an older one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// What it is about.
    pub kind: Kind,
    /// Where it goes.
    pub section: Section,
    /// The component that owns this state.
    pub owner: String,
    /// What happened, and why — in English.
    pub detail: String,
    /// `detail` as a translatable sentence; absent in reports written before
    /// the report was translatable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<Text>,
    /// A knob's title, translatable, for [`Kind::Knob`]; for a falcond that
    /// did not start, what is wrong ("falcond is not compatible with this
    /// processor") when systemd says why. Absent in older reports and
    /// otherwise, where the UI titles the kind itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Text>,
}

/// What a Turbo transition did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    /// Whether this report is of turning Turbo on.
    pub turned_on: bool,
    /// Unix time.
    pub at: u64,
    /// Everything that was considered, in order.
    #[serde(deserialize_with = "known_items")]
    pub items: Vec<Item>,
}

/// The items this build knows: a report another version kept can hold others.
fn known_items<'de, D: serde::Deserializer<'de>>(items: D) -> Result<Vec<Item>, D::Error> {
    let items = Vec::<serde_json::Value>::deserialize(items)?;
    let known = items.into_iter().map(serde_json::from_value);
    Ok(known.filter_map(Result::ok).collect())
}

impl Report {
    /// How many items are in `section`.
    #[must_use]
    pub fn count(&self, section: Section) -> usize {
        self.items.iter().filter(|i| i.section == section).count()
    }

    /// Where the last report is kept for the report view.
    fn path() -> PathBuf {
        crate::paths::state_home().join("bigame-mode/turbo-report.json")
    }

    /// The last report written.
    #[must_use]
    pub fn load_last() -> Option<Self> {
        let text = std::fs::read_to_string(Self::path()).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn save(&self) {
        self.save_to(&Self::path());
    }

    /// Keep the report at `path`. When it cannot be kept, the one before it
    /// goes: it would say what the transition before this one did ([`is_on`]).
    fn save_to(&self, path: &std::path::Path) {
        let written = serde_json::to_string_pretty(self)
            .map_err(anyhow::Error::from)
            .and_then(|json| crate::whole_file::save(path, &json));
        if let Err(e) = written {
            tracing::warn!(target: "turbo", error = %format!("{e:#}"), "could not keep the Turbo report");
            if let Err(e) = std::fs::remove_file(path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(target: "turbo", error = %e, "could not remove the last Turbo report");
            }
        }
    }

    fn push(&mut self, kind: Kind, section: Section, owner: &str, text: Text) {
        self.items.push(Item {
            kind,
            section,
            owner: owner.to_owned(),
            detail: text.english(),
            text: Some(text),
            title: None,
        });
    }

    fn push_knob(&mut self, title: Text, section: Section, owner: &str, text: Text) {
        self.items.push(Item {
            kind: Kind::Knob(title.english()),
            section,
            owner: owner.to_owned(),
            detail: text.english(),
            text: Some(text),
            title: Some(title),
        });
    }
}

/// The row for a Booster that could not run at all.
fn booster_failed(report: &mut Report, error: &anyhow::Error) {
    report.push_knob(
        Text::plain(N_("Booster")),
        Section::Failed,
        "Booster",
        crate::error::describe(error),
    );
}

// ── Progress ─────────────────────────────────────────────────────────────────

/// A stage of a transition, for the UI to show while it happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Reading hardware and tools.
    Detecting,
    /// Starting or stopping per-game optimization.
    SwitchingBackend,
    /// Running the Booster's global plan.
    Booster(crate::booster::Progress),
    /// Putting Booster's changes back.
    Restoring,
}

// ── Transitions ──────────────────────────────────────────────────────────────

/// Turn Turbo on. What fails is an item of the report, so the user sees what
/// did take effect.
pub async fn turn_on<F: FnMut(Step)>(mut progress: F) -> Report {
    // The preset chosen when Turbo was asked for, whatever changes meanwhile.
    let preset = crate::turbo_preset::chosen();
    let _turn = SWITCHING.lock().await;
    progress(Step::Detecting);
    let caps = Capabilities::detect();
    let mut report = Report {
        turned_on: true,
        at: crate::unix_now(),
        items: Vec::new(),
    };

    // Without falcond there is no second controller to avoid, and the report
    // already says falcond is not installed.
    if caps.gamemode && caps.falcond_installed {
        report.push(
            Kind::GameMode,
            Section::ConflictAvoided,
            "falcond",
            Text::plain(N_(
                "installed but not used: falcond already owns per-game performance \
                 state, and two controllers would each snapshot and restore the same \
                 power profile",
            )),
        );
    }

    let mut running = true;
    let mut backend = caps.falcond_usable;
    if caps.falcond_usable {
        // The helper sets a damaged record aside as it starts falcond.
        let read = tokio::task::spawn_blocking(BeforeTurbo::load).await;
        if let Ok(Err(e)) = read
            && e.kind() == std::io::ErrorKind::InvalidData
        {
            push_unread(&mut report, &e);
        }
        running = enable_backend(&mut report, &mut progress).await;
        if !running && crate::falcond_compat::crashes_here() {
            // It crashed on this processor just now, and the helper
            // recorded it: Turbo goes on without it, as without falcond.
            tracing::warn!(target: "turbo", "falcond cannot run on this processor; Turbo goes on without it");
            push_cannot_run(&mut report);
            running = true;
            backend = false;
        }
    } else {
        push_without_falcond(&caps, &mut report);
    }

    let why = caps.sched_ext.switchable().describe();
    if let Some(why) = why {
        report.push(
            Kind::Scheduler,
            Section::Unavailable,
            "falcond",
            Text::with(
                N_("%s, so game profiles that ask for a scheduler cannot set one"),
                [Text::raw(why)],
            ),
        );
    }

    if !running {
        // Turbo's state is falcond's: it did not start, so Turbo is off, and
        // nothing of Turbo may be left in force behind an "off".
        hold_back(preset, true, &mut report);
        remove_preset(&mut report).await;
        restore_booster(&mut report).await;
        report.save();
        tracing::warn!(target: "turbo", "falcond did not start; Booster and the preset were not applied");
        return report;
    }

    let engine = BoosterEngine::detect();
    match engine.activate(|p| progress(Step::Booster(p))).await {
        Ok(booster) => absorb_booster(&booster, &mut report),
        Err(e) => booster_failed(&mut report, &e),
    }

    // Without falcond Turbo is on while the Booster's record is there; a
    // preset with no Turbo to take it away would stay for the session.
    if backend || BoosterEngine::is_active() {
        apply_preset(preset, &mut report).await;
    } else {
        hold_back(preset, false, &mut report);
        remove_preset(&mut report).await;
    }

    report.save();
    tracing::info!(
        target: "turbo",
        verified = report.count(Section::Verified),
        per_game = report.count(Section::ManagedPerGame),
        skipped = report.count(Section::Skipped),
        failed = report.count(Section::Failed),
        "turbo on"
    );
    report
}

/// Say why Turbo goes on without falcond.
fn push_without_falcond(caps: &Capabilities, report: &mut Report) {
    let why = if caps.falcond_masked {
        N_(
            "an administrator blocked falcond's service (masked), so it is not started; \
             Turbo applies the general settings without per-game profiles",
        )
    } else if caps.falcond_installed {
        push_cannot_run(report);
        return;
    } else {
        N_(
            "falcond is not installed, so there are no per-game profiles; only \
             global settings can be applied",
        )
    };
    report.push(
        Kind::GameBackend,
        Section::Unavailable,
        "falcond",
        Text::plain(why),
    );
}

/// A falcond build that crashed on this processor, in the report: Turbo goes
/// on without it.
fn push_cannot_run(report: &mut Report) {
    report.push(
        Kind::GameBackend,
        Section::Unavailable,
        "falcond",
        Text::plain(N_(
            "this falcond build crashed on this processor (illegal instruction), so it is \
             not started again until the package changes; Turbo applies the general \
             settings without per-game profiles",
        )),
    );
}

/// Turbo's parts that were not applied because Turbo did not come on: the
/// Booster when `booster`, and the preset.
fn hold_back(preset: crate::turbo_preset::Preset, booster: bool, report: &mut Report) {
    let why = || Text::plain(N_("not applied: Turbo did not come on"));
    if booster {
        report.push_knob(
            Text::plain(N_("Booster")),
            Section::Skipped,
            "Booster",
            why(),
        );
    }
    if !preset.adds_nothing() {
        report.push_knob(
            Text::plain(N_("Turbo preset")),
            Section::Skipped,
            "Big Game Mode",
            why(),
        );
    }
}

/// Why falcond's service failed, explained, if systemd says it did.
async fn backend_failure() -> Option<BackendFailure> {
    let connection = zbus::Connection::system().await.ok()?;
    let unit = crate::systemd::unit_state(&connection, BACKEND_UNIT)
        .await
        .ok()?;
    let failure = unit.failure()?;
    Some(explain_backend_failure(
        &failure,
        &crate::isa::CpuIsa::detect(),
    ))
}

/// A falcond that did not start, in the report: why, when systemd says so.
async fn push_backend_failed(report: &mut Report, otherwise: Text) {
    match backend_failure().await {
        Some(f) => {
            tracing::warn!(target: "turbo", failure = %f.summary.english(), "falcond did not start");
            let detail = Text::with(N_("%s %s"), [Arg::Text(f.summary), Arg::Text(f.advice)]);
            report.items.push(Item {
                kind: Kind::GameBackend,
                section: Section::Failed,
                owner: "falcond".to_owned(),
                detail: detail.english(),
                text: Some(detail),
                title: Some(f.title),
            });
        }
        None => report.push(Kind::GameBackend, Section::Failed, "falcond", otherwise),
    }
}

/// Whether falcond runs, as systemd reports it now. A unit that cannot be
/// read is taken as not running: nothing of Turbo is applied on a guess.
async fn backend_active() -> bool {
    let read = async {
        let connection = zbus::Connection::system().await?;
        anyhow::Ok(crate::systemd::unit_state(&connection, BACKEND_UNIT).await?)
    }
    .await;
    match read {
        Ok(unit) => unit.is_active(),
        Err(e) => {
            tracing::warn!(target: "turbo", error = %format!("{e:#}"), "falcond's state could not be read");
            false
        }
    }
}

/// Enable and start falcond, and say so in the report. Returns whether it
/// runs afterwards: a start that reported an error may still have brought it
/// up, and one that did not leaves Turbo off.
async fn enable_backend<F: FnMut(Step)>(report: &mut Report, progress: &mut F) -> bool {
    progress(Step::SwitchingBackend);
    let result = async {
        let proxy = crate::dbus_client::daemon_proxy().await?;
        anyhow::Ok(proxy.set_game_backend(true).await?)
    }
    .await;
    match result {
        Ok(reached) if reached == "active" => {
            // systemd says it runs; falcond's own status says it has loaded.
            let status = first_status().await;
            let detail = match status {
                Some(s) => Text::with(
                    N_(
                        "running, %s profiles loaded (%s set); applies a profile to each game as it starts",
                    ),
                    [
                        Arg::Raw(s.loaded_profiles.to_string()),
                        // falcond's own name for its sets, except the one it
                        // calls `none`, which is the desktop set.
                        if s.profile_mode == "none" {
                            Arg::Text(desktop_set())
                        } else {
                            Arg::Raw(s.profile_mode)
                        },
                    ],
                ),
                None => Text::plain(N_(
                    "running (systemd reports it active; falcond has not published its status yet)",
                )),
            };
            // Still running after the wait for its status: the helper has
            // seen it stay up, and a crash since leaves Turbo off all the
            // same, before the Booster or a preset is applied.
            if !backend_active().await {
                push_backend_failed(report, systemd_reports("failed".into())).await;
                return false;
            }
            report.push(Kind::GameBackend, Section::Verified, "falcond", detail);
            true
        }
        Ok(other) => {
            push_backend_failed(report, systemd_reports(other)).await;
            backend_active().await
        }
        Err(e) => {
            push_backend_failed(report, crate::error::describe(&e)).await;
            backend_active().await
        }
    }
}

/// Put the chosen Turbo preset in force and say so in the report.
///
/// The session's environment is set through zbus's blocking API, which
/// must not run on the runtime's own thread ("Cannot start a runtime from
/// within a runtime", seen on the first real run): it goes to the blocking
/// pool.
async fn apply_preset(preset: crate::turbo_preset::Preset, report: &mut Report) {
    let title = Text::plain(N_("Turbo preset"));
    if preset.adds_nothing() {
        // Nothing to lay over Tuning; a preset left from before goes.
        let cleared = tokio::task::spawn_blocking(crate::turbo_preset::deactivate)
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
        if let Err(e) = cleared {
            report.push_knob(
                title,
                Section::Failed,
                "Big Game Mode",
                crate::error::describe(&e),
            );
        }
        return;
    }
    let name = Text::plain(preset.label());
    let applied = tokio::task::spawn_blocking(move || crate::turbo_preset::activate(preset))
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match applied {
        Ok(_) if crate::steam::is_running() => report.push_knob(
            title,
            Section::Verified,
            "Big Game Mode",
            Text::with(
                N_(
                    "%s: in the session's environment. Steam was already open and keeps the environment it started with: close and reopen it for its games to get the preset",
                ),
                [Arg::Text(name)],
            ),
        ),
        // Not "every game from now on": a launcher opened from the
        // application menu gets the login's environment from the desktop
        // shell, not the session manager's. Home's launcher notice finds
        // one that does not have the preset.
        Ok(_) => report.push_knob(
            title,
            Section::Verified,
            "Big Game Mode",
            Text::with(
                N_(
                    "%s: in the session's environment. Games get it through a launcher that has it; Home offers to reopen one that does not",
                ),
                [Arg::Text(name)],
            ),
        ),
        Err(e) => report.push_knob(title, Section::Failed, "Big Game Mode", crate::error::describe(&e)),
    }
}

/// Take the Turbo preset away and say so in the report (on the blocking
/// pool, as [`apply_preset`]).
async fn remove_preset(report: &mut Report) {
    // A record that cannot be read reads as Fastest, yet its variables may
    // still be in the session.
    if !crate::turbo_preset::has_record() {
        // A launcher open when the last preset went may be closed now.
        let _ = tokio::task::spawn_blocking(crate::turbo_preset::follow_owed).await;
        return;
    }
    let preset = crate::turbo_preset::active();
    let title = Text::plain(N_("Turbo preset"));
    let removed = tokio::task::spawn_blocking(crate::turbo_preset::deactivate)
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match removed {
        // Unreadable, so no preset to name: the log says what was cleared.
        Ok(_) if preset.adds_nothing() => {}
        // Steam keeps the environment it was opened with: the preset stays
        // in its games until it is reopened, and saying "taken away" would
        // not be true for them.
        Ok(_) if crate::steam::is_running() => report.push_knob(
            title,
            Section::Restored,
            "Big Game Mode",
            Text::with(
                N_(
                    "%s taken away. Steam was open and still has it: close and reopen Steam so its games get Tuning's settings again",
                ),
                [Arg::Text(Text::plain(preset.label()))],
            ),
        ),
        Ok(_) => report.push_knob(
            title,
            Section::Restored,
            "Big Game Mode",
            Text::with(
                N_("%s taken away: games get Tuning's settings again"),
                [Arg::Text(Text::plain(preset.label()))],
            ),
        ),
        Err(e) => report.push_knob(
            title,
            Section::Failed,
            "Big Game Mode",
            crate::error::describe(&e),
        ),
    }
}

/// falcond's profile set for desktops, which its configuration calls `none`.
fn desktop_set() -> Text {
    Text::plain(N_("desktop"))
}

fn systemd_reports(state: String) -> Text {
    Text::with(N_("systemd reports it %s"), [state])
}

/// A failed falcond, said for the person in front of it: a title, what
/// happened, and what to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendFailure {
    /// A short title: what is wrong.
    pub title: Text,
    /// What happened, in one sentence.
    pub summary: Text,
    /// What to do.
    pub advice: Text,
    /// Whether turning Turbo off and on again can help. Not for an illegal
    /// instruction: the same binary stops on the same instruction again.
    pub retry_helps: bool,
}

/// Explain why falcond's service failed.
///
/// `SIGILL` is named a CPU incompatibility only with evidence: a processor
/// below x86-64-v3 (no AVX2/BMI2…), the level falcond 2.0.14 was built for
/// when it crashed this way on a Sandy Bridge. On a processor that has all of
/// v3 the same signal means something else (newer extensions, or a damaged
/// binary), and is said so.
#[must_use]
pub fn explain_backend_failure(
    failure: &crate::systemd::Failure,
    isa: &crate::isa::CpuIsa,
) -> BackendFailure {
    use crate::systemd::Failure;
    match failure {
        Failure::IllegalInstruction if isa.below_v3() => BackendFailure {
            title: Text::plain(N_("falcond is not compatible with this processor")),
            summary: Text::with(
                N_(
                    "falcond crashed on a CPU instruction this processor does not have \
                     (illegal instruction). The installed falcond package appears to be built \
                     for a newer x86-64 level: this processor is x86-64-v%s, without %s.",
                ),
                [
                    isa.level().unwrap_or(1).to_string(),
                    isa.missing_for_v3().join(", "),
                ],
            ),
            advice: Text::plain(N_(
                "Update or reinstall falcond with a build for this processor. Turning Turbo \
                 off and on again does not help: the same package crashes the same way.",
            )),
            retry_helps: false,
        },
        Failure::IllegalInstruction => BackendFailure {
            title: Text::plain(N_("falcond crashed on an illegal CPU instruction")),
            summary: Text::plain(N_(
                "falcond stopped on an instruction this processor rejected: a CPU \
                 instruction-set incompatibility, or a damaged falcond binary.",
            )),
            advice: Text::plain(N_(
                "Reinstall falcond. If it keeps happening, report it and include the Support report.",
            )),
            retry_helps: false,
        },
        Failure::Signal(_) => BackendFailure {
            title: Text::plain(N_("falcond crashed")),
            summary: Text::with(N_("falcond's service ended on %s."), [failure.describe()]),
            advice: Text::plain(N_(
                "Logs show why. Turning Turbo off and on again starts it again.",
            )),
            retry_helps: true,
        },
        Failure::ExitCode(_) | Failure::Other(_) => BackendFailure {
            title: Text::plain(N_("falcond failed")),
            summary: Text::with(N_("falcond's service failed (%s)."), [failure.describe()]),
            advice: Text::plain(N_(
                "Logs show why. Turning Turbo off and on again starts it again.",
            )),
            retry_helps: true,
        },
    }
}

/// How long a started falcond gets to publish its first status: it asks
/// power-profiles-daemon and `scx_loader` first, which can be starting too.
const FIRST_STATUS: std::time::Duration = std::time::Duration::from_secs(10);

/// The status of the falcond running now, waited for up to [`FIRST_STATUS`].
/// `None` when it has published none, or stopped meanwhile.
async fn first_status() -> Option<crate::status::FalcondStatus> {
    let connection = zbus::Connection::system().await.ok()?;
    let deadline = tokio::time::Instant::now() + FIRST_STATUS;
    loop {
        let unit = crate::systemd::unit_state(&connection, BACKEND_UNIT)
            .await
            .ok()?;
        let status = crate::status::current(&unit);
        if status.is_some() || !unit.is_active() || tokio::time::Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

fn absorb_booster(booster: &BoosterReport, report: &mut Report) {
    for change in &booster.applied {
        let section = if change.succeeded() {
            Section::Verified
        } else {
            Section::Failed
        };
        report.push_knob(
            change.knob.title_text(),
            section,
            "Booster",
            change.summary_text(),
        );
    }
    // The scheduler already has its own item from falcond's side.
    let scheduler = crate::booster::plan::scheduler_title();
    for skipped in &booster.skipped {
        let (knob, section, owner, detail) = match skipped {
            Skipped::OwnedBy {
                knob,
                owner,
                detail,
            } => (
                knob,
                Section::ManagedPerGame,
                owner.as_str(),
                detail.clone(),
            ),
            Skipped::Unsupported { knob, .. } | Skipped::NotBeneficial { knob, .. }
                if *knob == scheduler =>
            {
                continue;
            }
            Skipped::Unsupported { knob, detail } => {
                (knob, Section::Unavailable, "Booster", detail.clone())
            }
            Skipped::AlreadyOptimal { knob, value } => {
                (knob, Section::Skipped, "Booster", already(value))
            }
            Skipped::NotBeneficial { knob, detail } => {
                (knob, Section::Skipped, "Booster", detail.clone())
            }
            Skipped::NotRestorable { knob } => (
                knob,
                Section::Skipped,
                "Booster",
                Text::plain(N_(
                    "its current value could not be read, so it could not be restored",
                )),
            ),
        };
        report.push_knob(knob.clone(), section, owner, detail);
    }
}

fn already(value: &str) -> Text {
    Text::with(N_("already %s"), [value])
}

/// Turn Turbo off. What fails is an item of the report.
pub async fn turn_off<F: FnMut(Step)>(mut progress: F) -> Report {
    let _turn = SWITCHING.lock().await;
    let caps = Capabilities::detect();
    let mut still_runs = false;
    let mut report = Report {
        turned_on: false,
        at: crate::unix_now(),
        items: Vec::new(),
    };

    // falcond first: its snapshot of a running game sits on top of Booster's.
    // Uninstalled since, what it left changed is still the helper's to undo.
    if caps.falcond_installed || std::path::Path::new(BEFORE_RECORD).exists() {
        progress(Step::SwitchingBackend);
        // Without falcond, Turbo has nothing of it to report as put back.
        let governed = read_backend().is_none_or(|unit| backend_governs(&unit));
        let power_due = tokio::task::spawn_blocking(|| {
            let current = crate::dbus::power_profile_get();
            let before = BeforeTurbo::load()?;
            std::io::Result::Ok(before.and_then(|before| {
                let due = before.power_due(current.as_deref());
                due.map(str::to_owned)
            }))
        })
        .await
        .unwrap_or_else(|e| Err(e.into()));
        let power_due = power_due.unwrap_or_else(|e| {
            push_unread(&mut report, &e);
            None
        });
        let result = async {
            let proxy = crate::dbus_client::daemon_proxy().await?;
            anyhow::Ok(proxy.set_game_backend(false).await?)
        }
        .await;
        still_runs =
            !result.as_ref().is_ok_and(|reached| reached == "inactive") && backend_active().await;
        match result {
            Ok(reached) if reached == "inactive" && !governed => {}
            Ok(reached) if reached == "inactive" => report.push(
                Kind::GameBackend,
                Section::Restored,
                "falcond",
                Text::plain(N_(
                    "stopped and disabled; any game profile it held was put back as it stopped",
                )),
            ),
            Ok(other) => report.push(
                Kind::GameBackend,
                Section::Failed,
                "falcond",
                systemd_reports(other),
            ),
            Err(e) => report.push(
                Kind::GameBackend,
                Section::Failed,
                "falcond",
                crate::error::describe(&e),
            ),
        }
        note_put_back(&mut report, power_due).await;
    }

    if still_runs {
        // Turbo is still on. What falcond puts back when it does stop is on
        // top of the Booster's values, whose journal stays for that Off.
        report.push_knob(
            Text::plain(N_("Booster")),
            Section::Skipped,
            "Booster",
            Text::plain(N_("left as it is: falcond is still running")),
        );
    } else {
        progress(Step::Restoring);
        remove_preset(&mut report).await;
        restore_booster(&mut report).await;
    }

    report.save();
    tracing::info!(
        target: "turbo",
        restored = report.count(Section::Restored),
        failed = report.count(Section::Failed),
        "turbo off"
    );
    report
}

/// Put the Booster's journalled changes back and say so in the report.
async fn restore_booster(report: &mut Report) {
    match BoosterEngine::deactivate().await {
        Ok(outcomes) => {
            for outcome in outcomes {
                let ok = outcome.status.is_ok();
                report.push_knob(
                    outcome.knob.title_text(),
                    if ok {
                        Section::Restored
                    } else {
                        Section::Failed
                    },
                    "Booster",
                    match &outcome.status {
                        crate::booster::snapshot::RestoreStatus::Restored => {
                            Text::with(N_("restored to %s"), [&outcome.target])
                        }
                        crate::booster::snapshot::RestoreStatus::AlreadyCorrect => {
                            already(&outcome.target)
                        }
                        crate::booster::snapshot::RestoreStatus::Kept { current } => {
                            Text::with(N_("changed to %s after Turbo went on; kept"), [current])
                        }
                        crate::booster::snapshot::RestoreStatus::Failed { error } => Text::with(
                            N_("could not restore %s: %s"),
                            [Arg::from(&outcome.target), Arg::Text(error.clone())],
                        ),
                    },
                );
            }
        }
        Err(e) => booster_failed(report, &e),
    }
}

// ── What falcond leaves behind ──────────────────────────────────────────────

/// Say that what falcond left cannot be told.
fn push_unread(report: &mut Report, error: &std::io::Error) {
    report.push_knob(
        Knob::PowerProfile.title_text(),
        Section::Failed,
        "falcond",
        record_unread(error),
    );
}

/// Why it cannot. The helper keeps a damaged record in the same folder.
fn record_unread(error: &std::io::Error) -> Text {
    if error.kind() != std::io::ErrorKind::InvalidData {
        return Text::raw(format!("{BEFORE_RECORD}: {error}"));
    }
    let folder = std::path::Path::new(BEFORE_RECORD).parent();
    Text::with(
        N_(
            "the record of what was in force before Turbo is damaged, so whether it is back is not known; the record is kept in %s",
        ),
        [folder
            .unwrap_or(std::path::Path::new("/"))
            .display()
            .to_string()],
    )
}

/// Say what of falcond's was put back, and what is not back yet. `power_due`
/// is the power profile that had to come back.
async fn note_put_back(report: &mut Report, power_due: Option<String>) {
    let read = tokio::task::spawn_blocking(|| {
        // One that cannot be read was reported before falcond was stopped.
        let before = BeforeTurbo::load().ok().flatten();
        let left = before.map_or_else(Vec::new, |before| before.still_left());
        (crate::dbus::power_profile_get(), left)
    });
    let Ok((power, left)) = read.await else {
        tracing::warn!(target: "turbo", "what falcond left behind could not be read");
        return;
    };
    if let Some(profile) = power_due.filter(|due| power.as_ref() == Some(due)) {
        report.push_knob(
            Knob::PowerProfile.title_text(),
            Section::Restored,
            "falcond",
            Text::with(N_("restored to %s"), [profile]),
        );
    }
    for name in left {
        report.push_knob(
            name.clone(),
            Section::Failed,
            "falcond",
            Text::with(N_("Still to be restored: %s"), [name]),
        );
    }
}

// ── Turbo switched off from outside ─────────────────────────────────────────

/// Whether anything of Turbo may still be in force: falcond enabled or
/// running, a preset's record, or Booster changes. An error after a failed
/// Turbo on is then something to turn off, not only to retry.
#[must_use]
pub fn something_left(
    unit: Option<&crate::systemd::UnitState>,
    preset: bool,
    booster: bool,
) -> bool {
    let unit = unit.is_some_and(|u| {
        u.is_installed() && (u.is_active() || u.unit_file_state.starts_with("enabled"))
    });
    unit || preset || booster
}

/// [`something_left`] on this machine, for the UI's worker threads.
#[must_use]
pub fn something_left_blocking() -> bool {
    let unit = read_backend();
    something_left(
        unit.as_ref(),
        crate::turbo_preset::has_record(),
        BoosterEngine::is_active(),
    )
}

/// Bring the session's preset in line with Turbo as it is now
/// ([`crate::turbo_preset::resync`]). Between two states, or with systemd not
/// answering, nothing is done, and `false` is returned: it is then still to be
/// asked for. For the UI's worker threads.
///
/// # Errors
/// Returns an error if the session's environment cannot be set.
pub fn resync_preset_blocking() -> Result<bool> {
    let _turn = SWITCHING.blocking_lock();
    let Some(unit) = read_backend() else {
        return Ok(false);
    };
    let on = is_on(&unit);
    if !on && !is_settled_off(&unit) {
        return Ok(false);
    }
    crate::turbo_preset::resync(on)?;
    Ok(true)
}

/// Take away what Turbo left in force after falcond stopped without Big
/// Game Mode asking: Settings → Hand back, `systemctl stop`, a crash. The
/// preset's variables and the Booster's changes stay otherwise, behind a
/// Turbo that every surface shows off. Nothing is done while falcond runs:
/// Turbo is on then. For the UI's worker threads.
///
/// # Errors
/// Returns an error if systemd cannot be asked about falcond, or the preset
/// or the Booster's changes could not be put back; both are attempted
/// either way.
pub fn tidy_up_blocking() -> Result<()> {
    let _turn = SWITCHING.blocking_lock();
    let unit = read_backend()
        .ok_or_else(|| anyhow::anyhow!("systemd could not be asked about {BACKEND_UNIT}"))?;
    if !is_settled_off(&unit) {
        return Ok(());
    }
    let preset = crate::turbo_preset::resync(false);
    let booster = block_on(put_leftovers_back());
    if let Ok(n) = &booster
        && *n > 0
    {
        tracing::info!(target: "turbo", restored = n, "Booster changes put back after falcond stopped");
    }
    preset.context("take the Turbo preset away")?;
    booster.context("put the Booster's changes back")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_restore_is_not_a_turbo_on() {
        let report = |turned_on| Report {
            turned_on,
            at: 0,
            items: Vec::new(),
        };
        assert!(general_settings_on(true, Some(&report(true))));
        assert!(general_settings_on(true, None));
        assert!(!general_settings_on(true, Some(&report(false))));
        assert!(!general_settings_on(false, Some(&report(true))));
    }

    #[test]
    fn only_falconds_own_power_profile_is_undone() {
        // Killed during a game: the profile the game asked for is in force.
        let undone = |recorded: Option<&str>, current| {
            BeforeTurbo {
                power: recorded.map(|profile| PowerBefore {
                    profile: profile.to_owned(),
                    in_doubt: true,
                }),
                ..BeforeTurbo::default()
            }
            .power_due(current)
            .map(str::to_owned)
        };
        assert_eq!(
            undone(Some("balanced"), Some("performance")).as_deref(),
            Some("balanced")
        );
        for (recorded, current, why) in [
            (Some("performance"), Some("performance"), "it was so before"),
            (Some("balanced"), Some("power-saver"), "chosen since"),
            (Some("balanced"), Some("balanced"), "already back"),
            (Some("balanced"), None, "the daemon does not answer"),
            (None, Some("performance"), "nothing recorded"),
        ] {
            assert_eq!(undone(recorded, current), None, "{why}");
        }
    }

    #[test]
    fn a_damaged_record_is_not_a_missing_one() {
        let dir = std::env::temp_dir().join(format!("bigame_before_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("before-turbo.json");
        let kind = |read: std::io::Result<Option<BeforeTurbo>>| read.map_err(|e| e.kind());

        assert_eq!(kind(BeforeTurbo::load_from(&path)), Ok(None));
        for damaged in [b"{\"power\": ".as_slice(), b"", b"\xff"] {
            std::fs::write(&path, damaged).unwrap();
            assert_eq!(
                kind(BeforeTurbo::load_from(&path)),
                Err(std::io::ErrorKind::InvalidData)
            );
        }
        let record = BeforeTurbo {
            kernel_started: Some(7),
            ..BeforeTurbo::default()
        };
        std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert_eq!(kind(BeforeTurbo::load_from(&path)), Ok(Some(record)));
        // Read as a file, a folder fails otherwise than by its content.
        let unread = kind(BeforeTurbo::load_from(&dir)).unwrap_err();
        assert_ne!(unread, std::io::ErrorKind::InvalidData);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_record_knows_a_restart_since() {
        let record = |kernel_started| BeforeTurbo {
            kernel_started,
            ..BeforeTurbo::default()
        };
        assert!(record(Some(1)).is_from_another_boot(Some(2)));
        assert!(!record(Some(1)).is_from_another_boot(Some(1)));
        assert!(!record(Some(1)).is_from_another_boot(None), "unread");
        assert!(!record(None).is_from_another_boot(Some(1)), "unrecorded");
    }

    #[test]
    fn who_controls_falcond_is_read_from_both_records() {
        assert_eq!(control_from(false, Some(1), None), Control::NotInstalled);
        assert_eq!(
            control_from(true, Some(10), None),
            Control::Managed { since: 10 }
        );
        // A release note left behind must not hide a newer ownership record.
        assert_eq!(
            control_from(true, Some(20), Some(15)),
            Control::Managed { since: 20 }
        );
        assert_eq!(
            control_from(true, None, Some(15)),
            Control::HandedBack { at: 15 }
        );
        assert_eq!(control_from(true, None, None), Control::NeverManaged);
        // Taking control is offered only where it means something.
        assert!(Control::HandedBack { at: 1 }.can_take());
        assert!(Control::NeverManaged.can_take());
        assert!(!Control::Managed { since: 1 }.can_take());
        assert!(!Control::NotInstalled.can_take());
    }

    #[test]
    fn a_scheduler_that_is_not_back_is_said() {
        let left = |recorded: Option<&str>, loaded, unloaded| {
            SchedulerBefore {
                name: recorded.map(str::to_owned),
                unloaded,
                ..SchedulerBefore::default()
            }
            .is_left(loaded)
        };
        assert!(left(None, Some("lavd"), false), "falcond's stays");
        assert!(left(Some("bpfland"), Some("lavd"), false), "over another");
        assert!(left(Some("bpfland"), None, true), "unloaded, not started");
        assert!(!left(Some("bpfland"), None, false), "unloaded by someone");
        assert!(!left(Some("lavd"), Some("lavd"), false), "ran before");
        assert!(!left(None, None, true), "none, as before");
    }

    fn sandy_bridge() -> crate::isa::CpuIsa {
        crate::isa::CpuIsa {
            sse2: true,
            sse3: true,
            ssse3: true,
            sse4_1: true,
            sse4_2: true,
            popcnt: true,
            cmpxchg16b: true,
            avx: true,
            ..crate::isa::CpuIsa::default()
        }
    }

    #[test]
    fn an_illegal_instruction_on_an_older_cpu_is_called_an_incompatible_build() {
        use crate::systemd::Failure;
        let why = explain_backend_failure(&Failure::IllegalInstruction, &sandy_bridge());
        assert_eq!(
            why.title.english(),
            "falcond is not compatible with this processor"
        );
        let summary = why.summary.english();
        assert!(summary.contains("illegal instruction"), "{summary}");
        assert!(summary.contains("x86-64-v2"), "{summary}");
        assert!(
            summary.contains("BMI2") && summary.contains("AVX2"),
            "{summary}"
        );
        // Not "turn it off and on again": the same package fails the same way.
        assert!(!why.retry_helps);
        assert!(why.advice.english().contains("does not help"));
    }

    #[test]
    fn an_illegal_instruction_on_a_v3_cpu_blames_no_extension() {
        use crate::systemd::Failure;
        let modern = crate::isa::CpuIsa {
            avx2: true,
            bmi1: true,
            bmi2: true,
            fma: true,
            f16c: true,
            lzcnt: true,
            movbe: true,
            ..sandy_bridge()
        };
        let why = explain_backend_failure(&Failure::IllegalInstruction, &modern);
        assert!(why.title.english().contains("illegal CPU instruction"));
        assert!(!why.summary.english().contains("BMI2"));
        assert!(
            why.summary
                .english()
                .contains("instruction-set incompatibility")
        );
        assert!(!why.retry_helps);
    }

    #[test]
    fn other_falcond_failures_keep_the_restart_advice() {
        use crate::systemd::Failure;
        let crash = explain_backend_failure(&Failure::Signal(libc::SIGSEGV), &sandy_bridge());
        assert_eq!(crash.title.english(), "falcond crashed");
        assert!(crash.summary.english().contains("SIGSEGV"));
        assert!(crash.retry_helps);
        let exit = explain_backend_failure(&Failure::ExitCode(1), &sandy_bridge());
        assert!(exit.summary.english().contains("exit status 1"));
        assert!(exit.retry_helps);
    }

    #[test]
    fn an_error_with_something_left_offers_turning_it_off() {
        let unit = |file: &str, active: &str| crate::systemd::UnitState {
            unit_file_state: file.into(),
            active_state: active.into(),
            sub_state: String::new(),
            invocation: String::new(),
            service: None,
        };
        // A failed start left falcond enabled: Turbo off disables it.
        assert!(something_left(
            Some(&unit("enabled", "failed")),
            false,
            false
        ));
        assert!(something_left(
            Some(&unit("disabled", "active")),
            false,
            false
        ));
        // A preset or Booster changes left in force.
        assert!(something_left(
            Some(&unit("disabled", "inactive")),
            true,
            false
        ));
        assert!(something_left(None, false, true));
        // Nothing at all: the error is only a Turbo that did not start.
        assert!(!something_left(
            Some(&unit("disabled", "failed")),
            false,
            false
        ));
        assert!(!something_left(
            Some(&unit("not-found", "inactive")),
            false,
            false
        ));
    }

    #[test]
    fn a_report_that_cannot_be_kept_takes_the_last_one_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("turbo-report.json");
        // No file can be made beside the one it points to.
        std::os::unix::fs::symlink("/proc/self/status", &path).unwrap();
        Report::default().save_to(&path);
        assert!(std::fs::symlink_metadata(&path).is_err());
    }

    #[test]
    fn another_versions_report_still_reads() {
        // As 3.1.0 kept one after changing falcond's profile set.
        let kept = r#"{"turned_on": true, "at": 7, "items": [
            {"kind": {"kind": "profile_set"}, "section": "verified",
             "owner": "Big Game Mode", "detail": "handheld to desktop"},
            {"kind": {"kind": "game_backend"}, "section": "verified",
             "owner": "falcond", "detail": "running"}]}"#;
        let report: Report = serde_json::from_str(kept).unwrap();
        assert!(report.turned_on);
        let kinds: Vec<Kind> = report.items.into_iter().map(|item| item.kind).collect();
        assert_eq!(kinds, [Kind::GameBackend]);
    }

    #[test]
    fn owned_knobs_are_reported_as_managed_per_game() {
        let booster = BoosterReport {
            skipped: vec![
                Skipped::OwnedBy {
                    knob: crate::booster::knob::Knob::PowerProfile.title_text(),
                    owner: "falcond".into(),
                    detail: Text::raw("per game"),
                },
                Skipped::NotBeneficial {
                    knob: crate::booster::knob::Knob::GpuDpmLevel {
                        card: "card1".into(),
                    }
                    .title_text(),
                    detail: Text::raw("left to the driver"),
                },
                Skipped::Unsupported {
                    knob: crate::booster::plan::scheduler_title(),
                    detail: Text::raw("scx_loader service is not running"),
                },
            ],
            ..BoosterReport::default()
        };
        let mut report = Report::default();
        absorb_booster(&booster, &mut report);
        assert_eq!(report.count(Section::ManagedPerGame), 1);
        assert_eq!(report.count(Section::Skipped), 1);
        // The scheduler is reported once, from falcond's side, not twice.
        assert_eq!(report.items.len(), 2);
        let dpm = &report.items[1];
        assert_eq!(dpm.detail, "left to the driver");
        // Older builds read the English kind; this one titles it translated.
        assert_eq!(dpm.kind, Kind::Knob("GPU power level (card1)".into()));
        let title = dpm.title.as_ref().unwrap();
        assert_eq!(title.template, "GPU power level (%s)");
        assert_eq!(title.args, ["card1"]);
    }

    #[test]
    fn the_report_round_trips_for_the_report_view() {
        let mut report = Report {
            turned_on: true,
            at: 1,
            items: Vec::new(),
        };
        report.push(
            Kind::GameBackend,
            Section::Verified,
            "falcond",
            Text::raw("running"),
        );
        report.push_knob(
            crate::booster::knob::Knob::PowerProfile.title_text(),
            Section::ManagedPerGame,
            "falcond",
            already("performance"),
        );
        let json = serde_json::to_string(&report).unwrap();
        let back: Report = serde_json::from_str(&json).unwrap();
        assert_eq!(back.items, report.items);
        assert_eq!(back.items[1].detail, "already performance");
        assert_eq!(back.items[1].kind, Kind::Knob("Power profile".into()));
    }

    #[test]
    fn a_report_saved_before_translation_still_loads() {
        // The format every earlier build wrote: English kind and detail only.
        // A parse failure would hide the last report without a word.
        let old = r#"{"turned_on":true,"at":1,"items":[
            {"kind":{"kind":"game_backend"},"section":"verified","owner":"falcond",
             "detail":"running"},
            {"kind":{"kind":"knob","name":"GPU power level (card1)"},"section":"skipped",
             "owner":"Booster","detail":"left to the driver"}]}"#;
        let report: Report = serde_json::from_str(old).unwrap();
        assert_eq!(report.items.len(), 2);
        assert_eq!(
            report.items[1].kind,
            Kind::Knob("GPU power level (card1)".into())
        );
        assert_eq!(report.items[1].detail, "left to the driver");
        assert!(
            report
                .items
                .iter()
                .all(|i| i.text.is_none() && i.title.is_none())
        );
    }

    #[test]
    fn a_report_in_the_translatable_format_loads() {
        let new = r#"{"turned_on":false,"at":2,"items":[
            {"kind":{"kind":"knob","name":"Power profile"},"section":"failed","owner":"Booster",
             "detail":"could not restore balanced: value could not be read back",
             "text":{"template":"could not restore %s: %s",
                     "args":["balanced",{"template":"value could not be read back"}]},
             "title":{"template":"Power profile"}}]}"#;
        let report: Report = serde_json::from_str(new).unwrap();
        let item = &report.items[0];
        assert_eq!(item.text.as_ref().unwrap().english(), item.detail);
        assert_eq!(item.title.as_ref().unwrap().english(), "Power profile");
        assert_eq!(item.kind, Kind::Knob("Power profile".into()));
    }
}
