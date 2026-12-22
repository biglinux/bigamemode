//! The machine a session changes: the GPU games render on, the power profile,
//! the CPU's governor and energy preference and the GPU's DPM level.
//!
//! Changes go through the product's own owners (the privileged helper,
//! power-profiles-daemon), so what is measured is the Booster as shipped.

use std::fmt;

use anyhow::{Context, Result, ensure};
use bigame_core::booster::knob::Knob;
use bigame_core::hardware::{Gpu, Hardware};

use super::{log, variable};

/// What an arm asks of the machine.
#[derive(Clone, Copy)]
pub struct Settings {
    pub profile: &'static str,
    pub governor: &'static str,
    pub epp: &'static str,
    pub dpm: &'static str,
}

/// The distribution default: what an untouched machine runs.
pub const BASELINE: Settings = Settings {
    profile: "balanced",
    governor: "powersave",
    epp: "balance_performance",
    dpm: "auto",
};

/// The performance power profile with the GPU left to its firmware: the
/// Booster's plan.
pub const PERFORMANCE: Settings = Settings {
    profile: "performance",
    governor: "performance",
    epp: "performance",
    dpm: "auto",
};

/// The distribution default with only the CPU's governor and preference
/// raised, for a workload where the CPU limits the frame rate.
pub const CPU_GOVERNOR: Settings = Settings {
    profile: BASELINE.profile,
    ..PERFORMANCE
};

/// The machine's state, empty where it has no such setting.
#[derive(PartialEq, Eq)]
struct State {
    governor: String,
    epp: String,
    dpm: String,
    profile: String,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, value) in [
            ("governor", &self.governor),
            ("epp", &self.epp),
            ("dpm", &self.dpm),
            ("profile", &self.profile),
        ] {
            let value = if value.is_empty() { "''" } else { value };
            writeln!(f, "{name}={value}")?;
        }
        Ok(())
    }
}

pub struct Machine {
    pub gpu: Gpu,
    original: State,
}

impl Machine {
    /// The machine as it is now, which is what [`Self::restore`] returns to.
    pub fn capture() -> Result<Self> {
        let gpu = match variable("CARD") {
            Some(card) => gpu(&card)?,
            None => Hardware::detect()
                .render_gpu()
                .filter(|gpu| !gpu.card.is_empty())
                .context("no GPU was found")?
                .clone(),
        };
        let original = read(&gpu);
        Ok(Self { gpu, original })
    }

    /// The state found at the start, as a session keeps it in a file.
    pub fn original(&self) -> String {
        self.original.to_string()
    }

    /// The state now, as every run keeps it in a file.
    pub fn state(&self) -> String {
        format!("{}sched_ext={}\n", read(&self.gpu), scheduler())
    }

    pub fn ensure_dpm(&self) -> Result<()> {
        ensure!(
            self.gpu.dpm_level_path.is_some(),
            "{} has no DPM level to force (its driver is not amdgpu)",
            self.gpu.card
        );
        Ok(())
    }

    /// Asks for `settings`. A refusal is logged and does not end the session:
    /// each run records what the machine really held.
    pub fn apply(&self, settings: Settings) {
        self.set(
            settings.profile,
            settings.governor,
            settings.epp,
            settings.dpm,
        );
    }

    /// Puts back what was found, if anything is different now.
    pub fn restore(&self) {
        if read(&self.gpu) == self.original {
            return;
        }
        log("restoring the machine to how it was found");
        let State {
            governor,
            epp,
            dpm,
            profile,
        } = &self.original;
        self.set(profile, governor, epp, dpm);
        for line in read(&self.gpu).to_string().lines() {
            log(format_args!("  {line}"));
        }
    }

    /// The power profile first: power-profiles-daemon moves the governor and
    /// the energy preference with it.
    fn set(&self, profile: &str, governor: &str, epp: &str, dpm: &str) {
        if !profile.is_empty() && !bigame_core::dbus::power_profile_set(profile) {
            log(format_args!("the power profile {profile} was refused"));
        }
        let helper = match bigame_core::dbus_client::daemon_proxy_blocking() {
            Ok(helper) => helper,
            Err(error) => return log(format_args!("no helper: {error:#}")),
        };
        let refused = |what: &str, value: &str, result: zbus::Result<()>| {
            if let Err(error) = result {
                log(format_args!("{what} {value} was refused: {error}"));
            }
        };
        if !governor.is_empty() {
            refused("governor", governor, helper.set_cpu_governor(governor));
        }
        if !epp.is_empty() {
            refused("energy preference", epp, helper.set_cpu_epp(epp));
        }
        if !dpm.is_empty() && self.gpu.dpm_level_path.is_some() {
            let result = helper.set_gpu_dpm_level(&self.gpu.card, dpm);
            refused("DPM level", dpm, result);
        }
    }
}

/// The GPU of a DRM card (`card1`).
pub fn gpu(card: &str) -> Result<Gpu> {
    Hardware::detect()
        .gpus
        .into_iter()
        .find(|gpu| gpu.card == card)
        .with_context(|| format!("no GPU {card}"))
}

/// What the kernel calls the loaded sched-ext scheduler, version included, or
/// `none`.
pub fn scheduler() -> String {
    std::fs::read_to_string("/sys/kernel/sched_ext/root/ops")
        .map_or_else(|_| "none".to_owned(), |ops| ops.trim_end().to_owned())
}

fn read(gpu: &Gpu) -> State {
    let read = |knob: Knob| knob.read().unwrap_or_default();
    State {
        governor: read(Knob::CpuGovernor),
        epp: read(Knob::CpuEpp),
        dpm: gpu.dpm_level().unwrap_or_default(),
        profile: read(Knob::PowerProfile),
    }
}
