//! The arms of `bench relaunch`, applied with the game closed.
//!
//! Shadow of the Tomb Raider keeps its settings in its Wine registry, which
//! its wineserver writes back when it exits.

use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use bigame_core::graphics::{self, Target, config, ingame};

use super::{game, interrupt, processes};

const SETTINGS_KEY: &str = r"Software\Eidos Montreal\Shadow of the Tomb Raider\Graphics";

#[derive(Clone, Copy)]
pub enum Arm {
    /// AI Graphics' Recommended plan: DX12, `OptiScaler` in place of the
    /// game's own `XeSS` Quality.
    OptiScaler,
    /// The same without `OptiScaler`.
    NativeXess,
    /// 1920×1080 with no upscaler, through DX12 or DX11.
    Api { dx12: bool },
    /// [`Arm::OptiScaler`] with or without Gamescope in Steam's launch
    /// options.
    Gamescope(bool),
}

impl Arm {
    pub fn named(name: &str) -> Result<Self> {
        Ok(match name {
            "optiscaler" => Self::OptiScaler,
            "native_xess" => Self::NativeXess,
            "dx12" => Self::Api { dx12: true },
            "dx11" => Self::Api { dx12: false },
            "plain" => Self::Gamescope(false),
            "gamescope" => Self::Gamescope(true),
            _ => bail!("unknown arm '{name}'"),
        })
    }

    pub fn apply(self) -> Result<()> {
        let target =
            graphics::target_for_process(game::PROCESS).context("the game is not installed")?;
        match self {
            Self::OptiScaler => install_optiscaler(&target),
            Self::NativeXess => {
                remove_optiscaler(&target)?;
                set(&[("XESS", 3), ("DLSS", 0), ("EnableDX12", 1)])
            }
            Self::Api { dx12 } => {
                remove_optiscaler(&target)?;
                set(&[("XESS", 0), ("DLSS", 0), ("EnableDX12", u32::from(dx12))])
            }
            Self::Gamescope(on) => {
                install_optiscaler(&target)?;
                write_launch_options(on)
            }
        }
    }
}

fn has_optiscaler(target: &Target) -> bool {
    target.install_root.join("dxgi.dll").is_file()
}

fn install_optiscaler(target: &Target) -> Result<()> {
    if !has_optiscaler(target) {
        let wanted = config::AiGraphicsConfig {
            mode: config::Mode::Recommended,
            ..config::AiGraphicsConfig::default()
        };
        let analysis = graphics::analyze(target, &wanted);
        graphics::install(target, &analysis.plan, &wanted.version)?;
    }
    set(&[("EnableDX12", 1)])
}

fn remove_optiscaler(target: &Target) -> Result<()> {
    if has_optiscaler(target) {
        graphics::remove(target)?;
    }
    Ok(())
}

fn set(values: &[(&str, u32)]) -> Result<()> {
    let results = game::results_directory()?;
    let prefix = results
        .ancestors()
        .find(|directory| directory.ends_with("pfx"))
        .context("the results are outside a Proton prefix")?;
    ingame::set_values(&prefix.join("user.reg"), SETTINGS_KEY, values)
}

/// Steam writes its launch options back as it closes, so it is closed first,
/// then started in the session's own environment.
fn write_launch_options(gamescope: bool) -> Result<()> {
    let second = Duration::from_secs(1);
    steam(Command::new("steam").arg("-shutdown"))?;
    let closed = interrupt::until(60 * second, second, || processes("steam").is_empty())?;
    ensure!(closed, "Steam did not close");
    let written = Command::new(super::example("steam_gamescope")?)
        .args([game::PROCESS, if gamescope { "on" } else { "off" }])
        .status()?;
    // Steam comes back even when the options could not be written.
    steam(Command::new("systemd-run").args([
        "--user",
        "--quiet",
        "--collect",
        "steam",
        "-silent",
    ]))?;
    let started = interrupt::until(90 * second, second, || {
        !processes("steamwebhelper").is_empty()
    })?;
    ensure!(written.success(), "steam_gamescope: {written}");
    ensure!(started, "Steam did not start");
    interrupt::pause(20 * second)
}

fn steam(command: &mut Command) -> Result<()> {
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("run {}", command.get_program().display()))?;
    Ok(())
}
