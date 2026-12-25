//! Booster Mode — the optimization orchestrator.
//!
//! The pipeline is fixed and every stage is mandatory:
//!
//! ```text
//! Detect → Snapshot → Plan → Apply → Verify → Report → (later) Restore
//! ```
//!
//! Two of those stages carry the design.
//! **Snapshot** runs before anything is written, so "off" returns the machine
//! to the state it was actually in rather than to a hardcoded guess. **Verify**
//! runs after every write, so the report describes what the system did rather
//! than what we asked it to do.
//!
//! The engine has no opinions of its own: [`plan::Plan`] decides what to change
//! and [`knob::Knob`] knows how. That separation is what makes the whole thing
//! testable without root.

pub mod journal;
pub mod knob;
pub mod plan;
pub mod report;
pub mod snapshot;

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use anyhow::Result;

use crate::capabilities::Capabilities;
use crate::error::UserError;
use crate::hardware::Hardware;
use crate::text::N_;

use journal::{Carried, Journal};
use knob::{Knob, Live, Machine};
use plan::Plan;
use report::{AppliedChange, Report};
use snapshot::{RestoreOutcome, Snapshot};

/// Progress stages, emitted as the engine works.
///
/// The UI shows these as they arrive. Every variant corresponds to work that is
/// genuinely happening — there is no synthetic progress and no fixed-duration
/// animation standing in for real work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Reading CPU, GPU, display and power state.
    DetectingHardware,
    /// Probing which tools and services are usable.
    DetectingCapabilities,
    /// Recording current values so they can be restored.
    CapturingBaseline,
    /// Deciding what is worth changing.
    Planning,
    /// Writing one change.
    Applying {
        /// Human label of the knob being written.
        knob: String,
        /// 1-based position.
        index: usize,
        /// Total changes in the plan.
        total: usize,
    },
    /// Reading one change back.
    Verifying {
        /// Human label of the knob being checked.
        knob: String,
    },
    /// Done.
    Finished,
}

/// The orchestrator.
pub struct BoosterEngine {
    hardware: Hardware,
    capabilities: Capabilities,
}

impl BoosterEngine {
    /// Probe the machine. Cheap enough to call on demand, but the result is
    /// worth holding for the length of a session.
    #[must_use]
    pub fn detect() -> Self {
        Self {
            hardware: Hardware::detect(),
            capabilities: Capabilities::detect(),
        }
    }

    /// The detected hardware.
    #[must_use]
    pub fn hardware(&self) -> &Hardware {
        &self.hardware
    }

    /// Every knob that exists on this machine and is therefore worth capturing.
    ///
    /// Capturing a knob is free and always safe; *writing* one is what the plan
    /// gates. Capturing generously means a later plan is never blocked by a
    /// missing baseline.
    #[must_use]
    pub fn relevant_knobs(&self) -> Vec<Knob> {
        let mut knobs = vec![Knob::PowerProfile, Knob::CpuGovernor, Knob::CpuEpp];
        // A GPU no DRM card stands for (NVIDIA without nvidia-drm) has no
        // DPM file to read: its knob would be "GPU power level ()" reading
        // `/sys/class/drm//device/...`.
        if let Some(gpu) = self.hardware.render_gpu().filter(|g| !g.card.is_empty()) {
            knobs.push(Knob::GpuDpmLevel {
                card: gpu.card.clone(),
            });
        }
        if self.hardware.cpu.vcache.is_some() {
            knobs.push(Knob::VCacheMode);
        }
        knobs
    }

    /// Whether Booster has changes in force, according to the journal. One
    /// that cannot be read counts: what it records may still be in force.
    #[must_use]
    pub fn is_active() -> bool {
        !matches!(current_journal(&Journal::path(), &Live), Ok(None))
    }

    /// How many changes are currently in force; `None` when Booster is not
    /// active.
    ///
    /// # Errors
    /// Returns an error if the journal, or a setting it holds from a previous
    /// boot, cannot be read.
    pub fn active_summary() -> Result<Option<usize>> {
        let record = current_journal(&Journal::path(), &Live)?;
        Ok(record.map(|record| record.applied.len()))
    }

    /// The settings Booster changed and has not put back.
    ///
    /// # Errors
    /// As [`Self::active_summary`].
    pub fn in_force() -> Result<Vec<Knob>> {
        let Some(record) = current_journal(&Journal::path(), &Live)? else {
            return Ok(Vec::new());
        };
        let changed = record.plan.changes.into_iter().map(|c| c.knob);
        Ok(changed
            .filter(|knob| record.applied.contains(&knob.id()))
            .collect())
    }

    fn build_plan(&self, snapshot: &Snapshot) -> Plan {
        Plan::build(&self.hardware, &self.capabilities, snapshot)
    }

    /// Capture a baseline and build a plan, **without changing anything**.
    ///
    /// Exposed separately so the UI can show the user what is about to happen
    /// before it happens.
    #[must_use]
    pub fn dry_run(&self) -> (Snapshot, Plan) {
        let snapshot = Snapshot::capture(&self.relevant_knobs());
        let plan = self.build_plan(&snapshot);
        (snapshot, plan)
    }

    /// Run the full pipeline.
    ///
    /// `progress` is called on the calling task as each stage begins.
    ///
    /// The journal is written **before** the first change and names each knob
    /// before it is written, so a crash at any point leaves enough on disk to
    /// undo the work that had been done.
    ///
    /// # Errors
    /// Returns an error if what an earlier activation left could not be put
    /// back, or the baseline could not be journalled. Nothing new has been
    /// changed then, because changing state we could not undo is the one
    /// thing this engine will not do.
    pub async fn activate<F: FnMut(Progress)>(&self, mut progress: F) -> Result<Report> {
        progress(Progress::DetectingHardware);
        progress(Progress::DetectingCapabilities);

        let path = Journal::path();
        release_earlier(&path, &Live).await?;

        progress(Progress::CapturingBaseline);
        let snapshot = Snapshot::capture(&self.relevant_knobs());

        progress(Progress::Planning);
        let plan = self.build_plan(&snapshot);

        let mut report = Report {
            machine: plan::describe_machine(&self.hardware),
            skipped: plan.skipped.clone(),
            ..Report::default()
        };

        if plan.is_empty() {
            tracing::info!(
                target: "booster",
                skipped = plan.skipped.len(),
                "nothing to change"
            );
            // Without falcond the journal is Turbo's state: a record with
            // nothing to put back keeps a Turbo switched on with nothing to
            // change on, rather than reading off at once while its preset
            // stays in force.
            if !self.capabilities.falcond_usable {
                Journal::new(snapshot, plan).save_to(&path)?;
            }
            progress(Progress::Finished);
            return Ok(report);
        }

        report.applied = apply(plan, snapshot, &path, &Live, &mut progress).await?;
        progress(Progress::Finished);
        Ok(report)
    }

    /// Turn Booster off: restore the journalled baseline exactly.
    ///
    /// Returns the per-knob outcomes. The journal is cleared only when every
    /// knob was put back — if something could not be restored the record stays
    /// on disk so a later attempt, or the next session, can finish the job.
    ///
    /// # Errors
    /// Returns an error if the journal could not be read, or not removed once
    /// everything is back.
    pub async fn deactivate() -> Result<Vec<RestoreOutcome>> {
        put_back(&Journal::path(), &Live).await
    }
}

/// Held while the record of a previous boot is replaced or removed. Nothing
/// else is locked under it.
static SETTLING: Mutex<()> = Mutex::new(());

/// The journal at `path`, if it describes this boot.
///
/// A journal written during a previous boot describes sysfs knobs that the
/// kernel has already reset, so replaying or reporting them would be
/// describing a state the machine is not in. The power profile is not one of
/// those: power-profiles-daemon keeps it across a reboot. A stale record whose
/// power profile still holds the value Booster wrote is carried into this boot
/// with that knob alone, so it is still put back. While the profile cannot be
/// read the record stays as it is; anything else of it is discarded.
fn current_journal(path: &Path, machine: &impl Machine) -> Result<Option<Journal>> {
    let Some(record) = Journal::load_from(path)? else {
        return Ok(None);
    };
    if record.is_current_boot() {
        return Ok(Some(record));
    }
    let carried = journal::carried_over(&record, &Journal::current_boot_id(), machine);
    let _alone = SETTLING.lock().unwrap_or_else(PoisonError::into_inner);
    // Reading the machine took time: Turbo may have been switched on since,
    // and its new record is not this one to replace.
    match Journal::load_from(path)? {
        None => return Ok(None),
        Some(there) if there.is_current_boot() => return Ok(Some(there)),
        Some(_) => {}
    }
    match carried {
        Carried::Record(carried) => {
            tracing::info!(
                target: "booster",
                "a journal from a previous boot still has its power profile in force; keeping that"
            );
            carried.save_to(path)?;
            Ok(Some(*carried))
        }
        Carried::Unreadable => Err(UserError::plain(N_(
            "the power profile in force could not be read, so whether it is still Turbo's is not known",
        ))
        .into()),
        Carried::Nothing => {
            tracing::info!(
                target: "booster",
                "discarding a journal from a previous boot; kernel state has already reset"
            );
            Journal::clear_at(path)?;
            Ok(None)
        }
    }
}

/// Put back what an earlier activation left in force (a Turbo off that failed
/// half-way, falcond stopped from outside, a UI killed between the two).
///
/// A snapshot taken over it would record the boosted values as the baseline
/// and overwrite the real one.
///
/// # Errors
/// Returns an error when any of it is still in force: its record must stay.
async fn release_earlier(path: &Path, machine: &impl Machine) -> Result<()> {
    let outcomes = put_back(path, machine).await?;
    if !outcomes.iter().all(|o| o.status.is_ok()) {
        anyhow::bail!(UserError::plain(N_(
            "what Turbo changed earlier could not all be put back, so nothing new was changed",
        )));
    }
    Ok(())
}

/// Restore what the journal at `path` records, and remove it once all is back.
/// Until then it records only what is not: a knob put back is no longer
/// Turbo's, and holds whatever it is given next.
async fn put_back(path: &Path, machine: &impl Machine) -> Result<Vec<RestoreOutcome>> {
    let Some(mut record) = current_journal(path, machine)? else {
        return Ok(Vec::new());
    };

    // Only the knobs this run actually applied are put back. Writing a
    // knob we never wrote would be a fresh change, not a restoration.
    let outcomes = record
        .snapshot
        .restore_applied(&record.plan, &record.applied, machine)
        .await;
    let left = |id: &String| {
        outcomes
            .iter()
            .any(|o| !o.status.is_ok() && o.knob.id() == *id)
    };
    record.applied.retain(left);
    if record.applied.is_empty() {
        Journal::clear_at(path)?;
        tracing::info!(target: "booster", restored = outcomes.len(), "baseline restored");
    } else {
        tracing::warn!(
            target: "booster",
            left = ?record.applied,
            "some knobs could not be restored; keeping them in the journal for retry"
        );
        // The fuller record on disk still serves the next attempt.
        if let Err(e) = record.save_to(path) {
            tracing::warn!(target: "booster", error = %format!("{e:#}"), "the journal could not be shortened");
        }
    }
    Ok(outcomes)
}

/// Write `plan`, each knob recorded in the journal at `path` before its write.
///
/// # Errors
/// Returns an error, with nothing changed, if the baseline cannot be saved.
async fn apply(
    plan: Plan,
    snapshot: Snapshot,
    path: &Path,
    machine: &impl Machine,
    progress: &mut impl FnMut(Progress),
) -> Result<Vec<AppliedChange>> {
    let mut record = Journal::new(snapshot, plan.clone());
    record.save_to(path)?;

    let total = plan.changes.len();
    let mut applied = Vec::with_capacity(total);
    for (i, change) in plan.changes.into_iter().enumerate() {
        progress(Progress::Applying {
            knob: change.knob.title(),
            index: i + 1,
            total,
        });

        // Recorded before the write: a write that fails half-way (the
        // governor set on some CPUs and not others), one the system does
        // not reflect, or a crash before the next save still leaves the
        // knob to be put back. Restoring a knob that did not change is a
        // no-op, since restore skips values already at their baseline.
        record.mark_applied(change.knob.id());
        if let Err(e) = record.save_to(path) {
            tracing::warn!(target: "booster", error = %e, "could not record {} before writing it; skipping it", change.knob.id());
            applied.push(report::failed(&change, format!("not recorded: {e:#}")));
            continue;
        }

        if let Err(e) = machine.write(&change.knob, &change.to).await {
            tracing::warn!(
                target: "booster",
                knob = %change.knob.id(),
                error = %format!("{e:#}"),
                "write failed"
            );
            applied.push(report::failed(&change, format!("{e:#}")));
            continue;
        }
        progress(Progress::Verifying {
            knob: change.knob.title(),
        });
        let verification = machine.verify(&change.knob, &change.to);
        if verification.is_confirmed() {
            tracing::info!(
                target: "booster",
                knob = %change.knob.id(),
                from = %change.from,
                to = %change.to,
                "applied and verified"
            );
        } else {
            tracing::warn!(
                target: "booster",
                knob = %change.knob.id(),
                ?verification,
                "write accepted but the system did not change"
            );
        }
        applied.push(AppliedChange {
            knob: change.knob,
            from: change.from,
            to: change.to,
            rationale: change.rationale,
            verification,
            error: None,
        });
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_real_machine_without_panicking() {
        let engine = BoosterEngine::detect();
        assert!(engine.hardware().cpu.logical_cpus >= 1);
    }

    #[test]
    fn relevant_knobs_track_the_hardware_that_exists() {
        let engine = BoosterEngine::detect();
        let knobs = engine.relevant_knobs();
        // These three are always worth capturing.
        assert!(knobs.contains(&Knob::PowerProfile));
        assert!(knobs.contains(&Knob::CpuGovernor));
        assert!(knobs.contains(&Knob::CpuEpp));

        // V-Cache is listed only when the CPU actually has it.
        assert_eq!(
            knobs.contains(&Knob::VCacheMode),
            engine.hardware().cpu.vcache.is_some()
        );

        // The GPU knob names the render GPU, never a hardcoded card0.
        if let Some(gpu) = engine.hardware().render_gpu() {
            assert!(knobs.contains(&Knob::GpuDpmLevel {
                card: gpu.card.clone()
            }));
        }
    }

    #[test]
    fn a_gpu_without_a_drm_card_has_no_dpm_knob() {
        let mut engine = BoosterEngine::detect();
        engine.hardware.gpus = vec![crate::hardware::Gpu {
            card: String::new(),
            device_path: std::path::PathBuf::new(),
            vendor: crate::hardware::GpuVendor::Nvidia,
            pci_id: "10de:1c82".into(),
            pci_slot: "0000:01:00.0".into(),
            driver: "nvidia".into(),
            hwmon: None,
            connected_outputs: Vec::new(),
            vram_total_bytes: None,
            discrete: true,
            dpm_level_path: None,
        }];
        engine.hardware.render_gpu = Some(0);
        let knobs = engine.relevant_knobs();
        assert!(
            !knobs.iter().any(|k| matches!(k, Knob::GpuDpmLevel { .. })),
            "{knobs:?}"
        );
        // A card that has a node still gets its knob.
        engine.hardware.gpus[0].card = "card1".into();
        assert!(engine.relevant_knobs().contains(&Knob::GpuDpmLevel {
            card: "card1".into()
        }));
    }

    #[test]
    fn knob_ids_stay_unique_for_this_machine() {
        let engine = BoosterEngine::detect();
        let mut ids: Vec<String> = engine.relevant_knobs().iter().map(Knob::id).collect();
        let before = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), before);
    }

    #[test]
    fn dry_run_changes_nothing() {
        let engine = BoosterEngine::detect();
        let before: Vec<Option<String>> = engine.relevant_knobs().iter().map(Knob::read).collect();
        let (snapshot, _plan) = engine.dry_run();
        let after: Vec<Option<String>> = engine.relevant_knobs().iter().map(Knob::read).collect();
        assert_eq!(before, after, "dry_run must not write anything");
        assert_eq!(snapshot.entries.len(), engine.relevant_knobs().len());
    }

    #[test]
    fn a_plan_never_contains_a_no_op() {
        let engine = BoosterEngine::detect();
        let (_snapshot, plan) = engine.dry_run();
        for change in &plan.changes {
            assert_ne!(
                change.from, change.to,
                "planned a change from {} to itself",
                change.from
            );
            assert!(!change.rationale.is_empty());
        }
    }

    #[test]
    fn every_planned_knob_was_captured_first() {
        let engine = BoosterEngine::detect();
        let (snapshot, plan) = engine.dry_run();
        for change in &plan.changes {
            assert!(
                snapshot.is_restorable(&change.knob),
                "planned {} without a restorable baseline",
                change.knob.id()
            );
        }
    }

    #[test]
    fn progress_stages_are_comparable() {
        assert_eq!(Progress::Finished, Progress::Finished);
        assert_ne!(Progress::Planning, Progress::Finished);
        assert_eq!(
            Progress::Applying {
                knob: "Power profile".into(),
                index: 1,
                total: 3
            },
            Progress::Applying {
                knob: "Power profile".into(),
                index: 1,
                total: 3
            }
        );
    }

    use journal::tests::{Fixture, boosted};
    use knob::Verification;
    use knob::bench::Bench;
    use plan::{Change, Risk};
    use snapshot::Captured;

    const POWER: Knob = Knob::PowerProfile;
    const GOVERNOR: Knob = Knob::CpuGovernor;

    /// The machine at its baseline, with the plan and snapshot over it.
    fn at_baseline() -> (Bench, Plan, Snapshot) {
        let baseline = [(POWER, "balanced"), (GOVERNOR, "powersave")];
        let changes = baseline
            .iter()
            .map(|(knob, from)| Change {
                knob: knob.clone(),
                from: (*from).to_owned(),
                to: "performance".into(),
                rationale: String::new(),
                risk: Risk::Thermal,
            })
            .collect();
        let entries = baseline
            .iter()
            .map(|(knob, value)| {
                let captured = Captured {
                    knob: knob.clone(),
                    value: Some((*value).to_owned()),
                };
                (knob.id(), captured)
            })
            .collect();
        let plan = Plan {
            changes,
            skipped: Vec::new(),
        };
        let snapshot = Snapshot {
            taken_at: 1,
            entries,
        };
        (Bench::holding(&baseline), plan, snapshot)
    }

    #[tokio::test]
    async fn activation_round_trips_to_the_baseline() {
        let f = Fixture::new("round-trip");
        let (machine, plan, snapshot) = at_baseline();
        let baseline = machine.values.borrow().clone();
        let applied = apply(plan, snapshot, f.path(), &machine, &mut |_| {})
            .await
            .unwrap();
        assert!(applied.iter().all(AppliedChange::succeeded));
        assert_eq!(machine.read(&GOVERNOR).as_deref(), Some("performance"));

        let outcomes = put_back(f.path(), &machine).await.unwrap();
        assert_eq!(outcomes.len(), 2);
        assert_eq!(*machine.values.borrow(), baseline);
        assert!(!f.path().exists());
    }

    #[tokio::test]
    async fn each_knob_is_recorded_before_its_write() {
        let f = Fixture::new("recorded-first");
        let (mut machine, plan, snapshot) = at_baseline();
        let path = f.path().to_owned();
        machine.at_write = Some(Box::new(move |knob| {
            let record = Journal::load_from(&path).unwrap().expect("saved before");
            assert!(record.applied.contains(&knob.id()));
            assert_eq!(record.snapshot.value_of(&POWER), Some("balanced"));
        }));
        apply(plan, snapshot, f.path(), &machine, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(machine.written.borrow().len(), 2);
    }

    #[tokio::test]
    async fn an_unsaved_baseline_changes_nothing() {
        let f = Fixture::new("unsaved-baseline");
        std::fs::create_dir(f.path()).unwrap();
        let (machine, plan, snapshot) = at_baseline();
        let refused = apply(plan, snapshot, f.path(), &machine, &mut |_| {}).await;
        assert!(refused.is_err());
        assert!(machine.written.borrow().is_empty());
    }

    #[tokio::test]
    async fn an_unrecorded_knob_is_left_alone() {
        let f = Fixture::new("unrecorded");
        let (machine, plan, snapshot) = at_baseline();
        // The record can be written once and no more: its place is taken as
        // the first knob is announced.
        let path = f.path().to_owned();
        let applied = apply(plan, snapshot, f.path(), &machine, &mut |stage| {
            if matches!(stage, Progress::Applying { index: 1, .. }) {
                std::fs::remove_file(&path).unwrap();
                std::fs::create_dir(&path).unwrap();
            }
        })
        .await
        .unwrap();
        assert_eq!(applied.len(), 2);
        assert!(applied.iter().all(|change| change.error.is_some()));
        assert!(machine.written.borrow().is_empty());
    }

    #[tokio::test]
    async fn a_refused_write_is_still_put_back() {
        let f = Fixture::new("refused-write");
        let (mut machine, plan, snapshot) = at_baseline();
        machine.refusing = vec![GOVERNOR];
        let applied = apply(plan, snapshot, f.path(), &machine, &mut |_| {})
            .await
            .unwrap();
        assert!(applied[0].succeeded());
        assert!(applied[1].error.is_some());
        let record = Journal::load_from(f.path()).unwrap().unwrap();
        assert_eq!(record.applied, [POWER.id(), GOVERNOR.id()]);
    }

    #[tokio::test]
    async fn an_ignored_write_is_no_success() {
        let f = Fixture::new("ignored-write");
        let (mut machine, plan, snapshot) = at_baseline();
        machine.deaf = vec![POWER];
        let applied = apply(plan, snapshot, f.path(), &machine, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(
            applied[0].verification,
            Verification::Mismatch {
                actual: "balanced".into()
            }
        );
        assert!(!applied[0].succeeded());
    }

    #[tokio::test]
    async fn only_a_knob_not_back_stays_recorded() {
        let f = Fixture::new("not-back");
        let (mut machine, plan, snapshot) = at_baseline();
        apply(plan, snapshot, f.path(), &machine, &mut |_| {})
            .await
            .unwrap();

        machine.refusing = vec![GOVERNOR];
        assert!(release_earlier(f.path(), &machine).await.is_err());
        let left = Journal::load_from(f.path()).unwrap().unwrap().applied;
        assert_eq!(left, [GOVERNOR.id()]);
        assert_eq!(machine.read(&POWER).as_deref(), Some("balanced"));

        // The profile is back, so Turbo's own value chosen by hand stays.
        machine.write(&POWER, "performance").await.unwrap();
        machine.refusing.clear();
        release_earlier(f.path(), &machine).await.unwrap();
        assert_eq!(machine.read(&GOVERNOR).as_deref(), Some("powersave"));
        assert_eq!(machine.read(&POWER).as_deref(), Some("performance"));
        assert!(!f.path().exists());
    }

    #[tokio::test]
    async fn an_earlier_boot_restores_no_kernel_setting() {
        let f = Fixture::new("earlier-boot");
        boosted("performance").save_to(f.path()).unwrap();
        // The governor is somebody's choice in this boot.
        let machine = Bench::holding(&[(POWER, "performance"), (GOVERNOR, "performance")]);
        put_back(f.path(), &machine).await.unwrap();
        let written = machine.written.borrow();
        assert!(written.iter().all(|(knob, _)| *knob == POWER));
        assert_eq!(machine.read(&POWER).as_deref(), Some("balanced"));
        assert!(!f.path().exists());
    }

    /// A machine on which Turbo is switched on while its power profile is read.
    struct SwitchedOnMeanwhile<'a>(&'a Path, Bench);

    impl Machine for SwitchedOnMeanwhile<'_> {
        fn read(&self, knob: &Knob) -> Option<String> {
            let (_, plan, snapshot) = at_baseline();
            Journal::new(snapshot, plan).save_to(self.0).unwrap();
            self.1.read(knob)
        }

        async fn write(&self, knob: &Knob, value: &str) -> Result<()> {
            self.1.write(knob, value).await
        }

        fn verify(&self, knob: &Knob, expected: &str) -> knob::Verification {
            self.1.verify(knob, expected)
        }

        fn is_gone(&self, knob: &Knob) -> bool {
            self.1.is_gone(knob)
        }
    }

    #[test]
    fn a_new_record_outlives_a_late_reader() {
        for profile in ["performance", "balanced"] {
            let f = Fixture::new("late-reader");
            boosted("performance").save_to(f.path()).unwrap();
            let machine = SwitchedOnMeanwhile(f.path(), Bench::holding(&[(POWER, profile)]));
            let read = current_journal(f.path(), &machine).unwrap().unwrap();
            assert_eq!(read.plan.changes.len(), 2);
            let there = Journal::load_from(f.path()).unwrap().unwrap();
            assert_eq!(there.plan.changes.len(), 2);
        }
    }

    #[tokio::test]
    async fn an_unread_power_profile_keeps_the_record() {
        let f = Fixture::new("unread-profile");
        boosted("performance").save_to(f.path()).unwrap();
        let machine = Bench::holding(&[]);
        assert!(put_back(f.path(), &machine).await.is_err());
        assert!(release_earlier(f.path(), &machine).await.is_err());
        assert!(Journal::load_from(f.path()).unwrap().is_some());
    }
}
