//! Knobs — the individual pieces of system state Booster Mode may change.
//!
//! A knob is the smallest unit the engine understands, and it is deliberately
//! narrow: it can report its current value, write a new one, and say who is
//! allowed to write it. Everything interesting — planning, verification,
//! rollback — is built on top of those three operations, which is what makes
//! "did the change actually take effect?" a property of the architecture rather
//! than something each feature has to remember to do.
//!
//! Knobs never decide *whether* a change is a good idea. That is the planner's
//! job.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::text::{Arg, N_, Text};

/// Identifies one piece of system state.
///
/// Serialized into the crash-recovery journal, so the string forms are a
/// stability contract — renaming a variant orphans journals written by an
/// older build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Knob {
    /// power-profiles-daemon active profile.
    PowerProfile,
    /// CPU frequency governor, applied to every online CPU.
    CpuGovernor,
    /// Energy Performance Preference (`amd-pstate-epp` / `intel_pstate`).
    CpuEpp,
    /// `power_dpm_force_performance_level` for one DRM card.
    GpuDpmLevel {
        /// DRM node name, e.g. `card1`.
        card: String,
    },
    /// AMD 3D V-Cache mode.
    VCacheMode,
}

impl Knob {
    /// Stable identifier used in plans, reports and the journal.
    #[must_use]
    pub fn id(&self) -> String {
        match self {
            Self::PowerProfile => "power_profile".into(),
            Self::CpuGovernor => "cpu_governor".into(),
            Self::CpuEpp => "cpu_epp".into(),
            Self::GpuDpmLevel { card } => format!("gpu_dpm_level:{card}"),
            Self::VCacheMode => "vcache_mode".into(),
        }
    }

    /// Short human label, translatable, for the UI.
    #[must_use]
    pub fn title_text(&self) -> Text {
        match self {
            Self::PowerProfile => Text::plain(N_("Power profile")),
            Self::CpuGovernor => Text::plain(N_("CPU governor")),
            Self::CpuEpp => Text::plain(N_("CPU energy preference")),
            Self::GpuDpmLevel { card } => Text::with(N_("GPU power level (%s)"), [card]),
            Self::VCacheMode => Text::plain(N_("3D V-Cache mode")),
        }
    }

    /// Whether its state outlives a reboot. power-profiles-daemon keeps its
    /// profile; the kernel resets the sysfs knobs at boot.
    #[must_use]
    pub fn survives_reboot(&self) -> bool {
        matches!(self, Self::PowerProfile)
    }

    /// The label in English, for logs, progress and the journal.
    #[must_use]
    pub fn title(&self) -> String {
        self.title_text().english()
    }

    /// Read the current value, or `None` when this knob does not exist here.
    ///
    /// Reads always go straight to the source of truth — sysfs or the owning
    /// daemon — never to a cache, because the whole point of verification is to
    /// observe what the system really did.
    #[must_use]
    pub fn read(&self) -> Option<String> {
        match self {
            Self::PowerProfile => crate::dbus::power_profile_get(),
            Self::CpuGovernor | Self::CpuEpp => self.read_cpus().uniform(),
            Self::GpuDpmLevel { card } => read_sysfs(&PathBuf::from(format!(
                "/sys/class/drm/{card}/device/power_dpm_force_performance_level"
            ))),
            Self::VCacheMode => crate::hardware::Hardware::detect().cpu.vcache?.current_mode,
        }
    }

    /// The sysfs attribute of a knob set on every online CPU.
    fn per_cpu_attr(&self) -> Option<&'static str> {
        match self {
            Self::CpuGovernor => Some("scaling_governor"),
            Self::CpuEpp => Some("energy_performance_preference"),
            _ => None,
        }
    }

    /// A per-CPU knob as every online CPU holds it. cpu0 alone is not the
    /// knob: a write that failed on some CPUs leaves the others changed,
    /// and reading cpu0 back at its baseline would call that restored.
    fn read_cpus(&self) -> CpuValues {
        self.per_cpu_attr().map_or(CpuValues::Unreadable, |attr| {
            read_cpus(Path::new(CPU_ROOT), attr)
        })
    }

    /// Values this knob will accept on this machine.
    ///
    /// Empty means "this knob does not exist here", which the planner treats as
    /// grounds to skip rather than to fail.
    #[must_use]
    pub fn allowed_values(&self) -> Vec<String> {
        match self {
            Self::PowerProfile => crate::dbus::power_profiles_available(),
            Self::CpuGovernor => split_sysfs(&cpu_attr_path(0, "scaling_available_governors")),
            Self::CpuEpp => split_sysfs(&cpu_attr_path(
                0,
                "energy_performance_available_preferences",
            )),
            Self::GpuDpmLevel { card } => {
                // The helper takes the driver's own choice only.
                let level = PathBuf::from(format!(
                    "/sys/class/drm/{card}/device/power_dpm_force_performance_level"
                ));
                level
                    .exists()
                    .then(|| "auto".to_owned())
                    .into_iter()
                    .collect()
            }
            Self::VCacheMode => {
                if crate::hardware::Hardware::detect().cpu.vcache.is_some() {
                    vec!["frequency".into(), "cache".into()]
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// Whether `value` is one this knob accepts.
    #[must_use]
    pub fn accepts(&self, value: &str) -> bool {
        self.allowed_values().iter().any(|v| v == value)
    }

    /// Write `value`, routing through whichever mechanism owns this knob.
    ///
    /// Returns `Ok(())` only when the write was *attempted successfully*. It
    /// does **not** mean the system now holds that value — that is what
    /// [`Knob::verify`] is for, and the two are kept separate on purpose: an
    /// unchecked write is how a control reports success while the system stays
    /// unchanged.
    ///
    /// # Errors
    /// Returns an error if the value is not accepted here, or if the write
    /// mechanism fails.
    pub async fn write(&self, value: &str) -> Result<()> {
        let accepted = self.allowed_values();
        if accepted.is_empty() {
            return Err(NotAccepted(Text::with(
                N_("%s cannot be changed now: this machine or its service does not answer"),
                [Arg::Text(self.title_text())],
            ))
            .into());
        }
        if !accepted.iter().any(|v| v == value) {
            return Err(NotAccepted(Text::with(
                N_("%s does not accept %s on this machine (accepted: %s)"),
                [
                    Arg::Text(self.title_text()),
                    Arg::Raw(format!("{value:?}")),
                    Arg::Raw(accepted.join(", ")),
                ],
            ))
            .into());
        }
        match self {
            Self::PowerProfile => {
                // power-profiles-daemon is driven through zbus's blocking API,
                // which must not be called on a runtime worker: it would block
                // the reactor the rest of this function depends on.
                let v = value.to_owned();
                let ok = tokio::task::spawn_blocking(move || crate::dbus::power_profile_set(&v))
                    .await
                    .context("power profile write task")?;
                anyhow::ensure!(ok, "power-profiles-daemon rejected profile {value:?}");
                Ok(())
            }
            Self::CpuGovernor => {
                let proxy = crate::dbus_client::daemon_proxy().await?;
                proxy
                    .set_cpu_governor(value)
                    .await
                    .context("daemon set_cpu_governor")?;
                Ok(())
            }
            Self::CpuEpp => {
                let proxy = crate::dbus_client::daemon_proxy().await?;
                proxy
                    .set_cpu_epp(value)
                    .await
                    .context("daemon set_cpu_epp")?;
                Ok(())
            }
            Self::GpuDpmLevel { card } => {
                let proxy = crate::dbus_client::daemon_proxy().await?;
                proxy
                    .set_gpu_dpm_level(card, value)
                    .await
                    .context("daemon set_gpu_dpm_level")?;
                Ok(())
            }
            Self::VCacheMode => {
                let proxy = crate::dbus_client::daemon_proxy().await?;
                proxy
                    .set_vcache_mode(value)
                    .await
                    .context("daemon set_vcache_mode")?;
                Ok(())
            }
        }
    }

    /// Read the knob back and report whether it now holds `expected`.
    ///
    /// This is the step that turns "we sent a request" into "the system
    /// changed", and it is mandatory for every applied change.
    #[must_use]
    pub fn verify(&self, expected: &str) -> Verification {
        let read = if self.per_cpu_attr().is_some() {
            match self.read_cpus() {
                CpuValues::Uniform(v) => Some(v),
                CpuValues::Mixed(actual) => return Verification::Mismatch { actual },
                CpuValues::Unreadable => None,
            }
        } else {
            self.read()
        };
        Verification::of(read, expected)
    }
}

/// What holds the knobs: the running system, or a test's table.
pub(super) trait Machine {
    /// As [`Knob::read`].
    fn read(&self, knob: &Knob) -> Option<String>;
    /// As [`Knob::write`].
    async fn write(&self, knob: &Knob, value: &str) -> Result<()>;
    /// As [`Knob::verify`].
    fn verify(&self, knob: &Knob, expected: &str) -> Verification;
    /// Whether what kept the knob's state is no longer on this machine, so
    /// it will not be readable later either.
    fn is_gone(&self, knob: &Knob) -> bool;
}

/// The running system.
pub(super) struct Live;

impl Machine for Live {
    fn read(&self, knob: &Knob) -> Option<String> {
        knob.read()
    }

    async fn write(&self, knob: &Knob, value: &str) -> Result<()> {
        knob.write(value).await
    }

    fn verify(&self, knob: &Knob, expected: &str) -> Verification {
        knob.verify(expected)
    }

    fn is_gone(&self, knob: &Knob) -> bool {
        *knob == Knob::PowerProfile && crate::dbus::power_profiles_gone()
    }
}

impl fmt::Display for Knob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.title())
    }
}

/// A write refused because this machine does not offer the value.
///
/// Typed so the restore report can show it translated; anything else that
/// goes wrong in a write is a message from the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotAccepted(pub Text);

impl fmt::Display for NotAccepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.english())
    }
}

impl std::error::Error for NotAccepted {}

/// Outcome of reading a knob back after writing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Verification {
    /// The knob now holds the requested value.
    Confirmed,
    /// The write was accepted but the knob holds something else — typically a
    /// second writer (another daemon) contending for the same state.
    Mismatch {
        /// What the knob actually reads now.
        actual: String,
    },
    /// The knob could not be read back, so nothing can be claimed.
    Unreadable,
}

impl Verification {
    /// What `read` says of a knob that is to hold `expected`.
    fn of(read: Option<String>, expected: &str) -> Self {
        match read {
            Some(actual) if actual == expected => Self::Confirmed,
            Some(actual) => Self::Mismatch { actual },
            None => Self::Unreadable,
        }
    }

    /// True only when the change was observed to have taken effect.
    #[must_use]
    pub fn is_confirmed(&self) -> bool {
        matches!(self, Self::Confirmed)
    }
}

// ── sysfs helpers ────────────────────────────────────────────────────────────

const CPU_ROOT: &str = "/sys/devices/system/cpu";

fn cpu_attr_path(cpu: u32, attr: &str) -> PathBuf {
    PathBuf::from(format!("{CPU_ROOT}/cpu{cpu}/cpufreq/{attr}"))
}

/// What the online CPUs hold for one cpufreq attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CpuValues {
    /// Every CPU that has the attribute holds this value.
    Uniform(String),
    /// They disagree: each distinct value, in CPU order, for the report.
    Mixed(String),
    /// No CPU has it, or one that has it could not be read.
    Unreadable,
}

impl CpuValues {
    /// The one value, if there is one. Mixed values are no baseline (one
    /// write cannot put them back) and never "already restored".
    fn uniform(self) -> Option<String> {
        match self {
            Self::Uniform(v) => Some(v),
            Self::Mixed(_) | Self::Unreadable => None,
        }
    }
}

/// `attr` on every CPU under `root` that has it, as the daemon writes it:
/// a CPU without the attribute is offline or not driven by cpufreq.
fn read_cpus(root: &Path, attr: &str) -> CpuValues {
    let Ok(entries) = std::fs::read_dir(root) else {
        return CpuValues::Unreadable;
    };
    let mut cpus: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let index = name.to_str()?.strip_prefix("cpu")?.parse().ok()?;
            let path = e.path().join("cpufreq").join(attr);
            path.exists().then_some((index, path))
        })
        .collect();
    cpus.sort_by_key(|(index, _)| *index);
    let mut values: Vec<String> = Vec::new();
    for (_, path) in &cpus {
        let Some(value) = read_sysfs(path) else {
            return CpuValues::Unreadable;
        };
        if !values.contains(&value) {
            values.push(value);
        }
    }
    match values.len() {
        0 => CpuValues::Unreadable,
        1 => CpuValues::Uniform(values.remove(0)),
        _ => CpuValues::Mixed(values.join(", ")),
    }
}

fn read_sysfs(path: &PathBuf) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn split_sysfs(path: &PathBuf) -> Vec<String> {
    read_sysfs(path)
        .map(|s| s.split_whitespace().map(String::from).collect())
        .unwrap_or_default()
}

#[cfg(test)]
pub(super) mod bench {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::{Knob, Machine, Result, Verification};

    type AtWrite = Box<dyn Fn(&Knob)>;

    /// Knobs kept in a table, some of which refuse a write.
    #[derive(Default)]
    pub struct Bench {
        pub values: RefCell<BTreeMap<String, String>>,
        /// A write to these fails.
        pub refusing: Vec<Knob>,
        /// A write to these is accepted and changes nothing.
        pub deaf: Vec<Knob>,
        /// Every write that arrived, in order.
        pub written: RefCell<Vec<(Knob, String)>>,
        /// Run at each write.
        pub at_write: Option<AtWrite>,
        pub gone: bool,
    }

    impl Bench {
        pub fn holding(values: &[(Knob, &str)]) -> Self {
            let values = values.iter().map(|(k, v)| (k.id(), (*v).to_owned()));
            Self {
                values: RefCell::new(values.collect()),
                ..Self::default()
            }
        }
    }

    impl Machine for Bench {
        fn read(&self, knob: &Knob) -> Option<String> {
            self.values.borrow().get(&knob.id()).cloned()
        }

        fn write(&self, knob: &Knob, value: &str) -> impl Future<Output = Result<()>> {
            if let Some(look) = &self.at_write {
                look(knob);
            }
            let write = (knob.clone(), value.to_owned());
            self.written.borrow_mut().push(write);
            if self.refusing.contains(knob) {
                return std::future::ready(Err(anyhow::anyhow!("refused")));
            }
            if !self.deaf.contains(knob) {
                self.values.borrow_mut().insert(knob.id(), value.to_owned());
            }
            std::future::ready(Ok(()))
        }

        fn verify(&self, knob: &Knob, expected: &str) -> Verification {
            Verification::of(self.read(knob), expected)
        }

        fn is_gone(&self, _: &Knob) -> bool {
            self.gone
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_stable_and_unique() {
        let knobs = [
            Knob::PowerProfile,
            Knob::CpuGovernor,
            Knob::CpuEpp,
            Knob::VCacheMode,
            Knob::GpuDpmLevel {
                card: "card1".into(),
            },
        ];
        let ids: Vec<String> = knobs.iter().map(Knob::id).collect();
        assert_eq!(ids[0], "power_profile");
        assert_eq!(ids[1], "cpu_governor");
        assert_eq!(ids[2], "cpu_epp");
        assert_eq!(ids[3], "vcache_mode");
        // Per-card knobs must not collide with each other.
        assert_eq!(ids[4], "gpu_dpm_level:card1");
        assert_ne!(
            Knob::GpuDpmLevel {
                card: "card0".into()
            }
            .id(),
            Knob::GpuDpmLevel {
                card: "card1".into()
            }
            .id()
        );
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "knob ids must be unique");
    }

    #[test]
    fn journal_round_trip_preserves_knob_identity() {
        // Journals outlive the process; a knob must deserialize to itself.
        let knob = Knob::GpuDpmLevel {
            card: "card1".into(),
        };
        let json = serde_json::to_string(&knob).unwrap();
        assert_eq!(serde_json::from_str::<Knob>(&json).unwrap(), knob);

        let simple = Knob::CpuGovernor;
        let json = serde_json::to_string(&simple).unwrap();
        assert_eq!(serde_json::from_str::<Knob>(&json).unwrap(), simple);
    }

    #[test]
    fn verification_distinguishes_all_three_outcomes() {
        let of = |read: Option<&str>| Verification::of(read.map(str::to_owned), "performance");
        assert_eq!(of(Some("performance")), Verification::Confirmed);
        assert_eq!(
            of(Some("balanced")),
            Verification::Mismatch {
                actual: "balanced".into()
            }
        );
        assert_eq!(of(None), Verification::Unreadable);
        assert!(of(Some("performance")).is_confirmed());
        assert!(!of(Some("balanced")).is_confirmed());
        assert!(!of(None).is_confirmed());
    }

    #[test]
    fn verification_serializes_for_the_journal() {
        let v = Verification::Mismatch {
            actual: "balanced".into(),
        };
        let json = serde_json::to_string(&v).unwrap();
        assert_eq!(serde_json::from_str::<Verification>(&json).unwrap(), v);
    }

    #[test]
    fn governor_knob_reflects_this_machine() {
        // Only values the driver lists are accepted (amd-pstate-epp offers just
        // `performance` and `powersave`), so a plan for anything else is
        // rejected before it reaches the helper.
        let allowed = Knob::CpuGovernor.allowed_values();
        if allowed.is_empty() {
            return; // no cpufreq on this host; nothing to assert
        }
        for value in &allowed {
            assert!(Knob::CpuGovernor.accepts(value));
        }
        assert!(!Knob::CpuGovernor.accepts("definitely-not-a-governor"));
    }

    #[test]
    fn absent_hardware_yields_no_allowed_values() {
        let knob = Knob::GpuDpmLevel {
            card: "card999".into(),
        };
        assert!(knob.allowed_values().is_empty());
        assert!(!knob.accepts("high"));
        assert_eq!(knob.read(), None);
    }

    #[tokio::test]
    async fn write_refuses_values_the_machine_rejects() {
        // Must fail on validation, never reach the privileged helper.
        let err = Knob::CpuGovernor
            .write("definitely-not-a-governor")
            .await
            .unwrap_err();
        let refused = err.downcast_ref::<NotAccepted>().expect("a typed refusal");
        // A virtual machine has no cpufreq, so nothing to choose from.
        let expected = if Knob::CpuGovernor.allowed_values().is_empty() {
            "%s cannot be changed now: this machine or its service does not answer"
        } else {
            "%s does not accept %s on this machine (accepted: %s)"
        };
        assert_eq!(refused.0.template, expected);
    }

    /// A sysfs CPU tree in a private folder: `cpus` as (directory, value of
    /// `scaling_governor`, `None` for a CPU without cpufreq).
    fn cpu_tree(tag: &str, cpus: &[(&str, Option<&str>)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "bigame_knob_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("cpufreq")).unwrap();
        std::fs::create_dir_all(root.join("cpuidle")).unwrap();
        for (cpu, value) in cpus {
            let dir = root.join(cpu);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(v) = value {
                std::fs::create_dir_all(dir.join("cpufreq")).unwrap();
                std::fs::write(dir.join("cpufreq/scaling_governor"), format!("{v}\n")).unwrap();
            }
        }
        root
    }

    #[test]
    fn a_per_cpu_knob_is_read_on_every_cpu() {
        let root = cpu_tree(
            "uniform",
            &[
                ("cpu0", Some("powersave")),
                ("cpu1", Some("powersave")),
                ("cpu10", Some("powersave")),
                // Offline: no cpufreq, as the daemon skips it too.
                ("cpu2", None),
            ],
        );
        assert_eq!(
            read_cpus(&root, "scaling_governor"),
            CpuValues::Uniform("powersave".into())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_write_that_failed_on_some_cpus_is_not_a_baseline() {
        // cpu0 refused the write, the others took it: cpu0 alone reads as
        // restored while the rest stay at performance.
        let root = cpu_tree(
            "mixed",
            &[
                ("cpu0", Some("powersave")),
                ("cpu1", Some("performance")),
                ("cpu2", Some("performance")),
            ],
        );
        let values = read_cpus(&root, "scaling_governor");
        assert_eq!(values, CpuValues::Mixed("powersave, performance".into()));
        // Never captured, and never "already correct": restore writes it.
        assert_eq!(values.uniform(), None);
        assert_eq!(
            read_cpus(&root, "energy_performance_preference"),
            CpuValues::Unreadable
        );
        assert_eq!(
            read_cpus(&root.join("absent"), "scaling_governor"),
            CpuValues::Unreadable
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn titles_are_translatable_and_carry_the_card() {
        let gpu = Knob::GpuDpmLevel {
            card: "card1".into(),
        };
        assert_eq!(gpu.title_text().template, "GPU power level (%s)");
        assert_eq!(gpu.title(), "GPU power level (card1)");
        assert_eq!(Knob::PowerProfile.title(), "Power profile");
    }
}
