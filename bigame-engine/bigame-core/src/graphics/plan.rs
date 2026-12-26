//! What to do for one game: the smallest set of changes that gives the best
//! upscaling this game and this GPU can have — or nothing, when the game's
//! own options are already the best.
//!
//! A plan is a dry run. It lists every step, what the user selects in the
//! game's menu, every file that would change, and every technology that has
//! to be turned off for this game, and it changes nothing. Applying it is a
//! separate, explicit step ([`super::transaction`]).
//!
//! Verdicts are earned: "Recommended" only for a combination verified to work
//! or that is the game's own feature; one upstream documents but that has not
//! been verified is "Compatible"; one that depends on spoofing or is reported
//! but not established is "Experimental".
//!
//! Every sentence is a [`Text`]: a translatable template and its values.

use std::path::PathBuf;

use serde::Serialize;

use super::backend::Backend;
use super::config::{AiGraphicsConfig, Layer, Mode, Upscaler};
use super::gamedb::Prefer;
use super::optiscaler::{self, Api, FrameGen, Input, Output};
use super::pe::Machine;
use super::report::{Confidence, Report};
use super::rules::{self, Tech};
use super::scan::ProxyOwner;
use super::text::{Arg, N_, Text};
use crate::hardware::GpuVendor;

/// How good a plan is (no false precision — five levels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// The game's own feature, or verified to work on Big Game Mode's test
    /// machines.
    Recommended,
    /// Documented upstream; not verified.
    Compatible,
    /// Depends on spoofing or is not established.
    Experimental,
    /// Nothing worth doing (or it would be worse).
    NotRecommended,
    /// Would put the user's account at risk.
    Blocked,
}

/// One thing the plan does or asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "text")]
pub enum Step {
    /// Something to select in the game's own menu.
    InGame(Text),
    /// Something Big Game Mode would install.
    Install(Text),
    /// Something Big Game Mode would turn off for this game.
    Disable(Text),
    /// Something left as it is, on purpose.
    Keep(Text),
    /// Information.
    Note(Text),
    /// Something the player can use instead, outside AI Graphics.
    Instead(Text),
}

impl Step {
    /// The sentence.
    #[must_use]
    pub fn text(&self) -> &Text {
        match self {
            Self::InGame(t)
            | Self::Install(t)
            | Self::Disable(t)
            | Self::Keep(t)
            | Self::Note(t)
            | Self::Instead(t) => t,
        }
    }
}

/// Which frame generation the plan leaves the game with. One at most: two
/// generators in series interpolate interpolated frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameGenPlan {
    /// None.
    Off,
    /// The game's own.
    Native,
    /// `OptiScaler`'s (`OptiFG`).
    #[serde(rename = "optiscaler")]
    OptiScaler,
    /// lsfg-vk, set up on the Profiles page and left on.
    LsfgVk,
}

/// A plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Plan {
    /// How good.
    pub standing: Standing,
    /// Which backend does the upscaling.
    pub backend: Backend,
    /// Which frame generation the game is left with.
    pub frame_generation: FrameGenPlan,
    /// What Apply does when the backend is Native: nothing, or one action.
    pub native_action: Option<NativeAction>,
    /// One line: what the game will run.
    pub summary: Text,
    /// The steps, in order.
    pub steps: Vec<Step>,
    /// `OptiScaler` configuration, when the plan installs it.
    pub optiscaler: Option<optiscaler::Options>,
    /// Files that would be placed (relative to the install folder).
    pub files: Vec<PathBuf>,
    /// Technologies the launch must turn off for this game.
    pub disable: Vec<Tech>,
    /// Combinations worth a warning.
    pub problems: Vec<rules::Rule>,
}

/// Something the Native backend does for the game — the one action it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeAction {
    /// Add `FSR4_UPGRADE=1` to the game's Steam launch options, so Proton's
    /// provider upgrades the game's FSR 3.1 to FSR 4.
    Fsr4Upgrade,
}

/// What else is configured for the game, from video settings and the profile.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the launch, not a state machine in disguise"
)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Context {
    /// The game's Steam launch options already carry `FSR4_UPGRADE=1`.
    pub fsr4_upgrade: bool,
    /// Gamescope renders below the output size and upscales.
    pub gamescope_upscaling: bool,
    /// `WINE_FULLSCREEN_FSR`.
    pub wine_fsr: bool,
    /// lsfg-vk is on for this game.
    pub lsfg: bool,
    /// `MangoHud` is on.
    pub mangohud: bool,
    /// Heroic starts the game: its FSR 4 upgrade goes into the game's
    /// settings in Heroic, not into Steam's launch options.
    pub heroic: bool,
    /// The `OptiScaler` version the profile's policy resolves to; `None` for
    /// the recommended release.
    pub optiscaler_version: Option<String>,
}

fn nothing(standing: Standing, summary: Text, steps: Vec<Step>) -> Plan {
    Plan {
        standing,
        backend: Backend::Native,
        frame_generation: FrameGenPlan::Off,
        native_action: None,
        summary,
        steps,
        optiscaler: None,
        files: Vec::new(),
        disable: Vec::new(),
        problems: Vec::new(),
    }
}

/// The game's own upscaler that is best for `vendor`: its name (a product
/// name, not translated) and technology. DLSS only where it runs: an RTX
/// card (`dlss_runs`); a GTX gets what an AMD card would.
fn native_choice(r: &Report, vendor: GpuVendor, dlss_runs: bool) -> Option<(&'static str, Tech)> {
    let n = &r.native;
    let dlss = n.dlss.as_ref().map(|_| ("DLSS", Tech::NativeDlss));
    // FSR built into the executable is the game's own as much as a DLL is.
    let fsr = if n.fsr.is_some() {
        Some(("FSR", Tech::NativeFsr))
    } else {
        n.built_in_fsr().map(|b| (b.label(), Tech::NativeFsr))
    };
    let xess = n.xess.as_ref().map(|_| ("XeSS", Tech::NativeXess));
    match vendor {
        GpuVendor::Nvidia if dlss_runs => dlss.or(xess).or(fsr),
        GpuVendor::Intel => xess.or(fsr),
        // XeSS runs on AMD and pre-RTX GeForce through its DP4a path, at a
        // higher cost than FSR; FSR runs on everything.
        _ => fsr.or(xess),
    }
}

/// What works without the game's help, for a game AI Graphics cannot
/// upscale: scaling the finished image from outside it, and frame
/// generation outside it. Neither is AI Graphics' to switch on here.
///
/// A game that has anti-cheat, or may have, or that the game list blocks, gets
/// Gamescope alone: lsfg-vk is a Vulkan layer loaded into the game, which is
/// what anti-cheat looks for.
fn outside_the_game(r: &Report) -> Vec<Step> {
    let blocked = r.listed.as_ref().is_some_and(|e| e.block.is_some());
    if blocked || !r.anti_cheat.is_empty() || r.scan_truncated || r.scan_unreadable.is_some() {
        return vec![Step::Instead(Text::plain(N_(
            "Gamescope's FSR 1 upscales the finished image from outside the game: spatial, less sharp than a temporal upscaler, but it needs nothing from the game",
        )))];
    }
    vec![
        Step::Instead(Text::plain(N_(
            "Gamescope's or Wine's FSR 1 upscales the finished image from outside the game: spatial, less sharp than a temporal upscaler, but it needs nothing from the game",
        ))),
        Step::Instead(Text::plain(N_(
            "frame generation with lsfg-vk, in the game's profile, works in any game, with added latency",
        ))),
    ]
}

/// Why a game whose folder the scan could not read whole gets nothing
/// injected.
pub const TOO_LARGE_TO_CHECK: &str = N_(
    "the game's folder has too many files to check them all for anti-cheat, so nothing is injected into it",
);

/// Why a game with a folder the scan could not list gets nothing injected.
pub const FOLDER_NOT_READ: &str = N_(
    "the folder %s cannot be read, so it was not checked for anti-cheat and nothing is injected into this game",
);

/// Build the plan for a game.
#[must_use]
pub fn plan(r: &Report, cfg: &AiGraphicsConfig, ctx: &Context) -> Plan {
    let mut p = plan_for_gpu(r, cfg, ctx);
    // Two GPUs and the game not running: the plan is for the card games are
    // expected to use, which is only confirmed once the game has it open.
    if cfg.mode != Mode::Off
        && r.gpus.len() > 1
        && !r.gpus.iter().any(|g| g.renders_game)
        && let Some(g) = r.gpu()
    {
        p.steps.push(Step::Note(Text::with(
                N_("this computer has more than one GPU: the plan is for %s, the one DXVK and VKD3D-Proton pick for Windows games; it is confirmed when the game runs"),
                [g.shown_name()],
            )));
    }
    p
}

#[expect(
    clippy::too_many_lines,
    reason = "one decision, in the order the reasons are shown"
)]
fn plan_for_gpu(r: &Report, cfg: &AiGraphicsConfig, ctx: &Context) -> Plan {
    if cfg.mode == Mode::Off {
        return nothing(
            Standing::NotRecommended,
            Text::plain(N_("AI Graphics is off for this game")),
            vec![],
        );
    }
    let vendor = r.gpu().map_or(GpuVendor::Other, |g| g.vendor);
    let fsr4 = r.gpu().is_some_and(super::report::GpuInfo::fsr4);
    // Only a confirmed RTX card counts: an unknown NVIDIA model is not
    // promised DLSS.
    let dlss_runs = r.gpu().and_then(super::report::GpuInfo::dlss) == Some(true);
    let native = native_choice(r, vendor, dlss_runs);
    let keep_native = |why: Text| -> Plan {
        let fg = if ctx.lsfg {
            FrameGenPlan::LsfgVk
        } else if r.native.frame_gen() {
            FrameGenPlan::Native
        } else {
            FrameGenPlan::Off
        };
        let mut p = match native {
            Some((name, _)) => nothing(
                Standing::Recommended,
                Text::with(N_("the game's own %s"), [name]),
                vec![
                    Step::InGame(Text::with(
                        N_("choose %s (Quality) in the game's graphics menu"),
                        [name],
                    )),
                    Step::Keep(Text::plain(N_("no files are changed"))),
                    Step::Note(why),
                ],
            ),
            None => nothing(
                Standing::NotRecommended,
                Text::plain(N_("no upscaler available")),
                [
                    // Rise of the Tomb Raider on an AMD card: DLSS is there,
                    // and it is not an upscaler this GPU runs.
                    Step::Note(Text::plain(if r.native.dlss.is_some() {
                        N_("the game's only upscaler is DLSS, which runs only on NVIDIA RTX cards")
                    } else {
                        N_("the game ships no DLSS, FSR or XeSS")
                    })),
                    Step::Note(why),
                ]
                .into_iter()
                .chain(outside_the_game(r))
                .collect(),
            ),
        };
        p.frame_generation = fg;
        // What else runs with the game's own upscaler is checked as it is
        // with OptiScaler's: a second upscaler or frame generator in series.
        let mut active: Vec<Tech> = native.map(|(_, t)| t).into_iter().collect();
        if r.native.frame_gen() {
            active.push(Tech::NativeFrameGen);
        }
        for (on, t) in [
            (ctx.lsfg, Tech::LsfgVk),
            (ctx.gamescope_upscaling, Tech::GamescopeUpscaling),
            (ctx.wine_fsr, Tech::WineFsr),
            (ctx.mangohud, Tech::MangoHud),
        ] {
            if on {
                active.push(t);
            }
        }
        p.problems = rules::problems(&active);
        p
    };

    // Accounts first.
    if let Some(ac) = r.anti_cheat.first() {
        let mut p = keep_native(Text::plain(N_(
            "graphics injection is disabled for games with anti-cheat",
        )));
        p.steps.insert(
            0,
            Step::Note(Text::with(
                N_("%s protects this game (%s): external graphics injection is disabled to avoid compatibility problems or account penalties"),
                [ac.name.clone(), ac.evidence.display().to_string()],
            )),
        );
        p.summary = if let Some((name, _)) = native {
            Text::with(
                N_("the game's own %s — injection blocked by %s"),
                [name.to_owned(), ac.name.clone()],
            )
        } else {
            p.standing = Standing::Blocked;
            Text::with(N_("blocked by %s"), [ac.name.clone()])
        };
        return p;
    }
    // Then the game list: a game listed as blocked gets no injection either.
    if let Some(reason) = r.listed.as_ref().and_then(|e| e.block.clone()) {
        let mut p = keep_native(Text::with(
            N_("the game list blocks graphics injection for this game: %s"),
            [reason],
        ));
        if native.is_none() {
            p.standing = Standing::Blocked;
            p.summary = Text::plain(N_("blocked by the game list"));
        }
        return p;
    }
    // A folder not read whole may hold anti-cheat the scan never reached:
    // nothing is injected into it.
    let not_checked = match &r.scan_unreadable {
        Some(folder) => Some(Text::with(
            FOLDER_NOT_READ,
            [r.install_root.join(folder).display().to_string()],
        )),
        None => r.scan_truncated.then(|| Text::plain(TOO_LARGE_TO_CHECK)),
    };
    if let Some(why) = not_checked {
        let mut p = keep_native(why);
        if native.is_none() {
            p.standing = Standing::Blocked;
        }
        return p;
    }
    let prefer = r.listed.as_ref().and_then(|e| e.prefer);
    if cfg.mode == Mode::Recommended && prefer == Some(Prefer::Nothing) {
        return nothing(
            Standing::NotRecommended,
            Text::plain(N_(
                "the game list says AI Graphics brings nothing to this game",
            )),
            vec![Step::Keep(Text::plain(N_("no files are changed")))],
        );
    }
    if cfg.mode == Mode::Recommended && prefer == Some(Prefer::Native) {
        return keep_native(Text::plain(N_(
            "the game list says the game's own upscaler is the best choice here",
        )));
    }
    if r.executable.is_none() || r.runtime.as_deref() == Some("native") {
        // No Windows executable: a native Linux game. OptiScaler, and the
        // DLL-slot approach it rests on, are for Windows games under Proton
        // or Wine; a native game's own options are all there is.
        let mut p = keep_native(Text::plain(N_(
            "this is a native Linux game: OptiScaler works with Windows games under Proton or Wine",
        )));
        if native.is_none() {
            p.summary = Text::plain(N_("native Linux game: nothing for AI Graphics to do"));
        }
        return p;
    }
    if r.machine == Some(Machine::X86) {
        return keep_native(Text::plain(N_(
            "OptiScaler exists only for 64-bit games and this one is 32-bit",
        )));
    }
    // A Vulkan game draws without DXGI and need not load dxgi.dll at all,
    // the one slot OptiScaler goes in as; no Vulkan game has been tested.
    if r.api.api == Some(Api::Vulkan) {
        return keep_native(Text::plain(N_(
            "OptiScaler goes in as dxgi.dll, which a Vulkan game need not load: Big Game Mode does not install it in Vulkan games yet",
        )));
    }
    if cfg.mode == Mode::Advanced
        && matches!(cfg.upscaler, Upscaler::NativeDlss | Upscaler::Dlaa)
        && !dlss_runs
    {
        let gpu = r
            .gpu()
            .map_or_else(String::new, super::report::GpuInfo::shown_name);
        return nothing(
            Standing::NotRecommended,
            Text::plain(N_("DLSS does not run on this GPU")),
            vec![Step::Note(Text::with(
                N_(
                    "DLSS and DLAA need an NVIDIA RTX GPU; this game renders on %s. Choose FSR or XeSS instead",
                ),
                [gpu],
            ))],
        );
    }
    if cfg.mode == Mode::Advanced && cfg.layer == Layer::Native {
        return keep_native(Text::plain(N_("only the game's own options were chosen")));
    }

    // Where OptiScaler would take over, and what it would run.
    let n = &r.native;
    // OptiScaler's DLSS output runs the game's own DLSS runtime, and Big
    // Game Mode never places one: without it there is nothing to run.
    if cfg.mode == Mode::Advanced
        && matches!(cfg.upscaler, Upscaler::NativeDlss | Upscaler::Dlaa)
        && n.dlss.is_none()
    {
        return nothing(
            Standing::NotRecommended,
            Text::plain(N_("the game ships no DLSS")),
            vec![Step::Note(Text::plain(N_(
                "OptiScaler runs DLSS with the game's own DLSS runtime (nvngx_dlss.dll), which this game does not ship and Big Game Mode never places. Choose FSR or XeSS instead",
            )))],
        );
    }
    let want_output = match (cfg.mode, cfg.upscaler) {
        (Mode::Advanced, Upscaler::Xess) => Output::Xess,
        (Mode::Advanced, Upscaler::NativeDlss | Upscaler::Dlaa) => Output::Dlss,
        _ => match vendor {
            GpuVendor::Nvidia if dlss_runs && n.dlss.is_some() => Output::Dlss,
            GpuVendor::Intel => Output::Xess,
            _ => Output::Fsr,
        },
    };
    // The game list asks for OptiScaler: taken like any Recommended
    // OptiScaler plan, with the standing its input earns.
    let listed_optiscaler = cfg.mode == Mode::Recommended
        && prefer == Some(Prefer::OptiScaler)
        && !(dlss_runs && n.dlss.is_some());
    // Recommended installs OptiScaler only where it beats the game's own
    // options: FSR 4 on RDNA 4 for a game that has no FSR 4, or where the
    // game list asks for it. Everywhere else the game's own upscaler is
    // already the best this GPU can run.
    // A game whose own FSR already runs FSR 4 here (it ships the FidelityFX
    // API, and Proton ships AMD's provider into its prefix) has nothing to
    // gain from OptiScaler's FSR 4: fewest changes wins.
    // Also before Proton has placed its provider in the prefix (a new
    // prefix, or GE-Proton, which fetches it with the launch option): the
    // game's own FSR reaches FSR 4 through Proton, where OptiScaler on top of
    // the same game measured 6.4 % slower (Cyberpunk 2077, RX 9060 XT).
    let provider_missing =
        vendor == GpuVendor::Amd && fsr4 && n.ffx_api.is_some() && !r.native_fsr4_path();
    let native_fsr4 = r.native_fsr4_path() || provider_missing;
    let recommended_worth_it = match vendor {
        GpuVendor::Amd => (fsr4 && !native_fsr4) || listed_optiscaler,
        _ => listed_optiscaler,
    };
    // Advanced with the upscaler left on "Recommended" (the page's choice
    // once OptiScaler's frame generation is picked) decides the upscaler as
    // Recommended does; OptiScaler's frame generation needs OptiScaler.
    let optiscaler_worth_it = match cfg.mode {
        Mode::Advanced => {
            cfg.layer == Layer::OptiScaler
                || !matches!(cfg.upscaler, Upscaler::Auto | Upscaler::Off)
                || cfg.optiscaler_frame_generation()
                || cfg.layer == Layer::Auto
                    && cfg.upscaler == Upscaler::Auto
                    && recommended_worth_it
        }
        _ => recommended_worth_it,
    };
    if want_output == Output::Dlss && dlss_runs && n.dlss.is_some() {
        return keep_native(Text::plain(N_(
            "DLSS is the game's own feature and runs natively on this GPU",
        )));
    }
    if !optiscaler_worth_it {
        if native_fsr4 {
            // The game's FSR 3.1 path, upgraded to FSR 4 by the provider
            // Proton placed in the prefix — when the game runs with
            // FSR4_UPGRADE=1 (Proton's amdxc64.dll reads it; checked here:
            // without it the provider is never mapped). Expected, and
            // confirmed only when the game runs with the provider loaded.
            let mut p = keep_native(Text::plain(if provider_missing {
                N_(
                    "this game ships AMD's FidelityFX API: on this RDNA 4 card its own FSR runs FSR 4 through Proton, and OptiScaler on top of such a game measured slower",
                )
            } else {
                N_(
                    "this game ships AMD's FidelityFX API, and Proton placed AMD's FSR 4 provider (amdxcffx64.dll) in its prefix: the game's own FSR runs FSR 4 on this RDNA 4 card, so OptiScaler would bring nothing it does not have",
                )
            }));
            p.steps[0] = Step::InGame(Text::plain(N_(
                "choose FSR (3.1 or newer) in the game's graphics menu",
            )));
            if ctx.fsr4_upgrade {
                p.summary = Text::plain(N_("the game's own FSR — FSR 4 expected through Proton"));
                p.steps.insert(
                    1,
                    Step::Keep(Text::plain(if ctx.heroic {
                        N_(
                            "Heroic's settings for this game carry PROTON_FSR4_UPGRADE=1 and FSR4_UPGRADE=1: Proton hands the game's FSR to AMD's FSR 4 provider",
                        )
                    } else {
                        N_(
                            "the launch option FSR4_UPGRADE=1 is set: Proton hands the game's FSR to AMD's FSR 4 provider",
                        )
                    })),
                );
            } else {
                p.summary = Text::plain(N_(
                    "the game's own FSR — FSR 4 through Proton with one launch option",
                ));
                p.native_action = Some(NativeAction::Fsr4Upgrade);
                p.steps.insert(
                    1,
                    Step::Install(Text::plain(if ctx.heroic {
                        N_(
                            "the variables PROTON_FSR4_UPGRADE=1 (GE-Proton, which also fetches the provider) and FSR4_UPGRADE=1 (Valve's Proton) in Heroic's settings for this game (Heroic closed; backed up): Proton then hands the game's FSR to AMD's FSR 4 provider. No file in the game changes",
                        )
                    } else {
                        N_(
                            "the launch option FSR4_UPGRADE=1 in Steam for this game (Steam closed; backed up and read back): Proton then hands the game's FSR to AMD's FSR 4 provider. No file in the game changes",
                        )
                    })),
                );
            }
            if provider_missing {
                p.steps.push(Step::Note(Text::plain(N_(
                    "AMD's FSR 4 provider is not in this game's prefix yet: Proton places it when the game runs with the launch option. Check Again after playing",
                ))));
            }
            p.steps.push(Step::Note(Text::plain(N_(
                "FSR 4 is expected, not proven: it is confirmed when the game runs with the provider loaded, and the game's own menu is the last word",
            ))));
            return p;
        }
        return keep_native(Text::plain(if vendor == GpuVendor::Amd {
            N_(
                "FSR 4 needs an RDNA 4 GPU under Proton, so OptiScaler would bring nothing the game does not have",
            )
        } else {
            N_("the game's own upscaler is the best this GPU runs")
        }));
    }
    let (input, input_name, standing, input_why) = if n.xess.is_some() {
        (
            Input::Xess,
            "XeSS",
            Standing::Recommended,
            N_(
                "OptiScaler takes over the game's XeSS — verified with Shadow of the Tomb Raider on an AMD RDNA 4 card and a GeForce GTX 1050 Ti",
            ),
        )
    } else if n.fsr.is_some() {
        (
            Input::Fsr,
            "FSR",
            Standing::Compatible,
            N_(
                "OptiScaler takes over the game's FSR — documented upstream, not yet verified by Big Game Mode",
            ),
        )
    } else if let Some(b) = n.built_in_fsr().filter(|_| built_in_fsr_crashes(r)) {
        // Tested on Big Game Mode's RDNA 4 machine (GE-Proton10-20, OptiScaler
        // 0.9.4), The Outer Worlds: Spacer's Choice Edition and The Callisto
        // Protocol both: OptiScaler takes the compiled-in FSR 2 over, and
        // the game crashes the moment FSR 3.1 or FSR 4 runs in its place —
        // the same access violation in amd_fidelityfx_upscaler_dx12.dll
        // over VKD3D-Proton's d3d12core, with and without the FSR 4
        // provider. Only OptiScaler's own FSR 2.1 ran, which is no gain.
        let crash = N_(
            "OptiScaler takes over an FSR 2 built into the game, but under VKD3D-Proton FSR 3.1 or FSR 4 in its place crashed the game at once — tested with The Outer Worlds: Spacer's Choice Edition and The Callisto Protocol on an RDNA 4 card (OptiScaler 0.9.4). The game's own FSR stays",
        );
        if cfg.mode == Mode::Recommended {
            return keep_native(Text::plain(crash));
        }
        (Input::Fsr, b.label(), Standing::NotRecommended, crash)
    } else if let Some(b) = n.built_in_fsr() {
        // OptiScaler's own documentation: FSR 2 and FSR 3 "support custom
        // interfaces, game support will depend on the developers'
        // implementation" — its compatibility list has games with a
        // compiled-in FSR 2 that work (The Outer Worlds: Spacer's Choice
        // Edition, as dxgi.dll with spoofing off), and it does not promise
        // it for every game.
        (
            Input::Fsr,
            b.label(),
            Standing::Experimental,
            N_(
                "the game's FSR is built into its executable, not shipped as a DLL: OptiScaler takes over a built-in FSR in some games and not in others, depending on how the game built it — its compatibility list is the place to check. If nothing changes in the game, Restore Game Graphics puts every file back",
            ),
        )
    } else if n.dlss.is_some() && vendor == GpuVendor::Nvidia {
        (
            Input::Dlss,
            "DLSS",
            Standing::Experimental,
            N_(
                "the game has only DLSS, which does not run on this GeForce: whether the game offers it anyway for OptiScaler to take over depends on the game and is not established",
            ),
        )
    } else if n.dlss.is_some() {
        (
            Input::Dlss,
            "DLSS",
            Standing::Experimental,
            N_(
                "the game has only DLSS, which it hides on this GPU: OptiScaler has to report an NVIDIA GPU (spoofing), which can send the game down NVIDIA-only code paths",
            ),
        )
    } else {
        let mut steps = vec![Step::Note(Text::plain(N_(
            "OptiScaler replaces an upscaler the game already has (DLSS, FSR 2 or newer, XeSS); this game has none",
        )))];
        // DLSS and XeSS always run from their DLL: code that calls them
        // without the DLL in the game's folder is nothing to take over.
        for b in n.built_in.iter().filter(|b| !b.runs_without_a_dll()) {
            steps.push(Step::Note(Text::with(
                N_(
                    "the executable has code for %s, but the DLL it runs from is not in the game's folder, so the game cannot offer it",
                ),
                [b.label()],
            )));
        }
        steps.extend(outside_the_game(r));
        return nothing(
            Standing::NotRecommended,
            Text::plain(N_("no upscaler for OptiScaler to take over")),
            steps,
        );
    };
    // XeSS in place of the game's own XeSS runs what the game already runs.
    let output_chosen = cfg.mode == Mode::Advanced && cfg.upscaler != Upscaler::Auto;
    if input == Input::Xess && want_output == Output::Xess && !output_chosen {
        return keep_native(Text::plain(N_(
            "the game's own XeSS is what OptiScaler would run in its place: nothing to gain",
        )));
    }
    // Verified: OptiScaler's FSR from the game's XeSS. Any other output
    // from it is documented upstream, not verified here.
    let standing = if input == Input::Xess && want_output != Output::Fsr {
        standing.max(Standing::Compatible)
    } else {
        standing
    };
    // Recommended installs only what Big Game Mode verified, or what the game
    // list asks for. A take-over documented upstream but not tested here, or
    // one that needs spoofing, waits for Choose yourself.
    if cfg.mode == Mode::Recommended && standing > Standing::Recommended && !listed_optiscaler {
        return keep_native(Text::with(
            N_(
                "OptiScaler taking over this game's %s is not verified by Big Game Mode, so Recommended keeps the game's own upscaler; choose FSR (OptiScaler) or XeSS (OptiScaler) as the upscaler to try it",
            ),
            [input_name],
        ));
    }
    // Experimental, by choice: only with experimental options allowed.
    if standing == Standing::Experimental && !cfg.experimental {
        return nothing(
            Standing::Experimental,
            Text::with(
                N_("OptiScaler taking over this game's %s is experimental"),
                [input_name],
            ),
            vec![Step::Note(Text::plain(N_(
                "Allow experimental options (Advanced options) to try it",
            )))],
        );
    }
    let api = r.api.api.unwrap_or(Api::Dx12);
    // OptiScaler goes in as `dxgi.dll`: the slot upstream recommends, and one
    // Proton already loads natively from the game folder (it sets dxgi to
    // native for DXVK), so no override is needed. When another tool has it,
    // that is reported, not overwritten: which of two DXGI hooks wins is the
    // user's decision, and chaining them is OptiScaler's own setting. Every
    // other slot is read too: a second OptiScaler, or the external neural
    // proxy, must not load with it.
    let ours = |p: &super::scan::Proxy| {
        r.installed
            .as_ref()
            .is_some_and(|m| m.entries.iter().any(|e| e.path == p.path))
    };
    let mut alongside = Vec::new();
    for p in &r.proxies {
        let why = match &p.owner {
            ProxyOwner::OptiScaler if ours(p) => continue,
            ProxyOwner::OptiScaler => Text::plain(N_(
                "a second OptiScaler would load with the one Big Game Mode installs; remove it with the tool that put it there first",
            )),
            ProxyOwner::DlssNrOnAmd => {
                Text::plain(rules::check(Tech::AmdNeuralExternal, Tech::OptiScalerUpscaler).why)
            }
            owner if p.slot == "dxgi.dll" => {
                return nothing(
                    Standing::NotRecommended,
                    Text::plain(N_("the DLL slot OptiScaler needs is taken")),
                    vec![Step::Note(Text::with(
                        N_(
                            "dxgi.dll beside the game belongs to %s; it is not overwritten. Remove it, or load it through OptiScaler, before AI Graphics can install OptiScaler",
                        ),
                        [Arg::Text(Text::plain(owner.label()))],
                    ))],
                );
            }
            ProxyOwner::ReShade => {
                alongside.push(Tech::ReShade);
                continue;
            }
            ProxyOwner::SpecialK => {
                alongside.push(Tech::SpecialK);
                continue;
            }
            ProxyOwner::AsiLoader => {
                alongside.push(Tech::AsiLoader);
                continue;
            }
            _ => continue,
        };
        return nothing(
            Standing::NotRecommended,
            Text::plain(N_("another tool already hooks the game")),
            vec![Step::Note(Text::with(
                N_("%s beside the game is %s: %s"),
                [
                    Arg::from(&p.slot),
                    Arg::Text(Text::plain(p.owner.label())),
                    Arg::Text(why),
                ],
            ))],
        );
    }
    // The game list can name another slot for a game; it takes a Wine DLL
    // override at every launch, which is not written.
    if let Some(slot) = r
        .listed
        .as_ref()
        .and_then(|e| e.proxy.as_deref())
        .filter(|s| !s.eq_ignore_ascii_case("dxgi.dll"))
    {
        return keep_native(Text::with(
            N_(
                "the game list says OptiScaler needs %s in this game, which takes a Wine DLL override Big Game Mode does not write; it is not installed",
            ),
            [slot],
        ));
    }
    // OptiFG is a DirectX 12 frame generator. Not on a GeForce without DLSS
    // (GTX): on the lab laptop's GTX 1050 Ti it raised NVIDIA Xid 69 and 31
    // errors, and the second ended the game.
    let gtx = vendor == GpuVendor::Nvidia && !dlss_runs;
    let frame_gen = if cfg.optiscaler_frame_generation() && api == Api::Dx12 && !gtx {
        FrameGen::OptiFgFsr
    } else {
        FrameGen::Off
    };
    let exe_dir = r
        .executable
        .as_ref()
        .and_then(|e| e.parent())
        .map(PathBuf::from)
        .unwrap_or_default();
    let game_xess = r.components.iter().any(|c| {
        c.kind == super::scan::ComponentKind::Xess
            && c.path.parent().unwrap_or_else(|| std::path::Path::new("")) == exe_dir
    });
    let o = optiscaler::Options {
        proxy: "dxgi.dll".to_owned(),
        api,
        input,
        output: want_output,
        frame_gen,
        nvidia: vendor == GpuVendor::Nvidia,
        dlss: dlss_runs,
        game_xess,
    };
    let output_name = match want_output {
        Output::Fsr if fsr4 => "FSR 4",
        Output::Fsr => "FSR 3.1",
        Output::Xess => "XeSS",
        Output::Dlss => "DLSS",
    };
    let mut files = vec![exe_dir.join(&o.proxy), exe_dir.join("OptiScaler.ini")];
    files.extend(
        optiscaler::release_files(&o)
            .into_iter()
            .map(|f| exe_dir.join(f)),
    );

    let mut steps = vec![
        Step::Install(Text::with(
            N_("OptiScaler %s as %s beside the game, with %s configured as the output"),
            [
                ctx.optiscaler_version
                    .clone()
                    .unwrap_or_else(|| optiscaler::Release::recommended().version),
                o.proxy.clone(),
                output_name.to_owned(),
            ],
        )),
        // Where the game list says where the game keeps that switch, Apply
        // turns it on; otherwise it is the one step left to the player.
        if r.listed
            .as_ref()
            .and_then(|e| e.input_setting.as_ref())
            .is_some_and(|s| s.input == input)
        {
            Step::Install(Text::with(
                N_(
                    "%s switched on in the game's settings if it is off, and put back by Restore — OptiScaler runs %s in its place; the quality stays yours to change in the game's menu",
                ),
                [input_name, output_name],
            ))
        } else {
            Step::InGame(Text::with(
                N_(
                    "choose %s in the game's graphics menu, at the quality you want — OptiScaler runs %s in its place",
                ),
                [input_name, output_name],
            ))
        },
        Step::Note(Text::plain(input_why)),
        Step::Keep(Text::plain(N_(
            "every file that is replaced is backed up first, and Restore puts it back",
        ))),
    ];
    // OptiScaler's wiki ("Unreal Engine Tweaks") for a crash with the FSR
    // input of Unreal's own plugin. Said, not done: Engine.ini is the
    // player's.
    if let (Some(b), Some(super::scan::Engine::Unreal)) = (n.built_in_fsr(), r.engine) {
        let cvar = match b {
            super::scan::BuiltIn::Fsr3 => "r.FidelityFX.FSR3.UseNativeDX12=1",
            _ => "r.FidelityFX.FSR2.UseNativeDX12=1",
        };
        steps.push(Step::Note(Text::with(
            N_(
                "if the game crashes with it, OptiScaler's wiki suggests %s under [SystemSettings] in the game's Engine.ini",
            ),
            [cvar],
        )));
    }
    if let Some(v) = r.listed.as_ref().and_then(|e| e.tested_optiscaler.clone()) {
        steps.push(Step::Note(Text::with(
            N_("the game list records this game as tested with OptiScaler %s"),
            [v],
        )));
    }
    let version = ctx
        .optiscaler_version
        .clone()
        .unwrap_or_else(|| optiscaler::Release::recommended().version);
    let bad = r
        .listed
        .as_ref()
        .is_some_and(|e| e.bad_optiscaler.contains(&version));
    if bad {
        steps.push(Step::Note(Text::with(
            N_("the game list records OptiScaler %s as broken for this game: choose another version"),
            [version],
        )));
    }
    if cfg.optiscaler_frame_generation() && frame_gen == FrameGen::Off {
        steps.push(Step::Note(Text::plain(N_(
            "OptiScaler's frame generation is for DirectX 12 games, and this one is not: it is left off",
        ))));
    }
    if r.api.confidence >= Confidence::Likely {
        steps.push(Step::Note(Text::plain(N_(
            "the game's graphics API is not certain yet; it is confirmed the first time the game runs",
        ))));
    }
    let mut disable = Vec::new();
    let mut active = vec![Tech::OptiScalerUpscaler];
    if ctx.gamescope_upscaling {
        disable.push(Tech::GamescopeUpscaling);
        steps.push(Step::Disable(Text::plain(N_(
            "Gamescope upscaling for this game: two upscalers in series",
        ))));
    }
    if ctx.wine_fsr {
        disable.push(Tech::WineFsr);
        steps.push(Step::Disable(Text::plain(N_(
            "Wine FSR for this game: two upscalers in series",
        ))));
    }
    let mut standing = standing;
    if frame_gen != FrameGen::Off {
        active.push(Tech::OptiScalerFrameGen);
        standing = standing.max(Standing::Experimental);
        steps.push(Step::Note(Text::plain(N_(
            "frame generation raises the presented frame rate, not the rendered one, and adds latency",
        ))));
        if ctx.lsfg {
            disable.push(Tech::LsfgVk);
            steps.push(Step::Disable(Text::plain(N_(
                "lsfg-vk for this game: two frame generators in series",
            ))));
        }
        if n.frame_gen() {
            steps.push(Step::InGame(Text::plain(N_(
                "turn the game's own frame generation off",
            ))));
        }
    } else if ctx.lsfg {
        active.push(Tech::LsfgVk);
    }
    if ctx.mangohud {
        active.push(Tech::MangoHud);
    }
    active.extend(alongside);
    let problems = rules::problems(&active);
    let standing = if bad {
        standing.max(Standing::NotRecommended)
    } else {
        standing
    };
    let frame_generation = if frame_gen != FrameGen::Off {
        FrameGenPlan::OptiScaler
    } else if ctx.lsfg {
        FrameGenPlan::LsfgVk
    } else {
        FrameGenPlan::Off
    };
    Plan {
        standing,
        backend: Backend::OptiScaler,
        frame_generation,
        native_action: None,
        summary: Text::with(
            N_("%s through OptiScaler, from the game's %s"),
            [output_name, input_name],
        ),
        steps,
        optiscaler: Some(o),
        files,
        disable,
        problems,
    }
}

/// Whether taking over the game's compiled-in FSR crashes it here: a DX12
/// game, which runs over VKD3D-Proton (the API is DX12 until the game is
/// seen running otherwise).
fn built_in_fsr_crashes(r: &Report) -> bool {
    r.api.api.unwrap_or(Api::Dx12) == Api::Dx12
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::config::FrameGeneration;
    use crate::graphics::report::{ApiEvidence, GpuInfo, Native};
    use crate::graphics::scan::{AntiCheat, Proxy};

    fn gpu(vendor: GpuVendor, rdna: Option<u8>) -> GpuInfo {
        GpuInfo {
            card: "card1".into(),
            vendor,
            name: "x".into(),
            product: None,
            driver: "amdgpu".into(),
            userspace: None,
            vram: None,
            discrete: true,
            rdna,
            renders_game: true,
        }
    }

    fn report(native: Native, g: GpuInfo) -> Report {
        Report {
            game: "Game".into(),
            app_id: Some("1".into()),
            install_root: "/g".into(),
            executable: Some("Game.exe".into()),
            launcher_stub: None,
            engine: None,
            machine: Some(Machine::X64),
            runtime: None,
            api: ApiEvidence {
                api: Some(Api::Dx12),
                confidence: Confidence::Fact,
                evidence: vec![],
                translation: Some("VKD3D-Proton"),
            },
            native,
            proxies: vec![],
            anti_cheat: vec![],
            gpus: vec![g],
            render_gpu: Some(0),
            installed: None,
            scan_truncated: false,
            scan_unreadable: None,
            listed: None,
            proton: None,
            components: vec![],
        }
    }

    fn sottr() -> Native {
        Native {
            dlss: Some("2.3.2.0".into()),
            xess: Some("1.1.0.21".into()),
            ..Native::default()
        }
    }

    fn recommended() -> AiGraphicsConfig {
        AiGraphicsConfig {
            mode: Mode::Recommended,
            ..AiGraphicsConfig::default()
        }
    }

    #[test]
    fn sottr_on_rdna4_gets_fsr4_from_its_xess_with_the_files_listed() {
        let p = plan(
            &report(sottr(), gpu(GpuVendor::Amd, Some(4))),
            &recommended(),
            &Context::default(),
        );
        assert_eq!(p.standing, Standing::Recommended);
        assert_eq!(
            p.summary.english(),
            "FSR 4 through OptiScaler, from the game's XeSS"
        );
        let o = p.optiscaler.unwrap();
        assert_eq!(
            (o.input, o.output, o.proxy.as_str()),
            (Input::Xess, Output::Fsr, "dxgi.dll")
        );
        assert!(p.files.contains(&PathBuf::from("dxgi.dll")));
        assert!(
            !p.files.iter().any(|f| f.ends_with("libxess.dll")),
            "the game's XeSS is not replaced"
        );
        assert!(
            p.steps
                .iter()
                .any(|s| matches!(s, Step::InGame(t) if t.english().contains("XeSS")))
        );
    }

    #[test]
    fn a_listed_switch_takes_the_menu_step_off_the_player() {
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.listed = crate::graphics::gamedb::GameDb::from_texts(None)
            .lookup(Some("750920"), "SOTTR.exe")
            .cloned();
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.steps.iter().any(|s| matches!(s, Step::Install(t)
                if t.english().starts_with("XeSS switched on in the game's settings"))));
        assert!(
            !p.steps.iter().any(|s| matches!(s, Step::InGame(_))),
            "{:#?}",
            p.steps
        );
        // A switch for another of the game's upscalers is not this one.
        r.listed = listed(
            "[[game]]\nsteam_app_id = \"1\"\n[game.input_setting]\ninput = \"dlss\"\nregistry = 'Software\\G'\nvalue = \"DLSS\"\non = 1\n",
        );
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.steps.iter().any(|s| matches!(s, Step::InGame(_))));
    }

    #[test]
    fn a_game_whose_own_fsr_runs_fsr4_through_proton_gets_no_optiscaler() {
        // Cyberpunk 2077 on the reference desktop: FidelityFX API shipped,
        // amdxcffx64.dll placed by Proton Experimental, RDNA 4.
        let n = Native {
            dlss: Some("310.1.0.0".into()),
            xess: Some("2.0.1.41".into()),
            fsr: Some("1.0.1.41314".into()),
            ffx_api: Some("1.0.1.41314".into()),
            fsr_fg: true,
            ..Native::default()
        };
        let mut r = report(n, gpu(GpuVendor::Amd, Some(4)));
        r.proton = Some(super::super::report::ProtonInfo {
            prefix: "/pfx".into(),
            fsr4_provider: true,
            windows_version: Some("10".into()),
            tool: None,
            hip_runtime: false,
        });
        let p = plan(&r, &recommended(), &Context::default());
        assert_eq!(p.standing, Standing::Recommended);
        assert_eq!(p.backend, Backend::Native);
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        // Without the launch option, Apply adds it; nothing in the game changes.
        assert_eq!(p.native_action, Some(NativeAction::Fsr4Upgrade));
        assert_eq!(
            p.summary.english(),
            "the game's own FSR — FSR 4 through Proton with one launch option"
        );
        assert_eq!(p.frame_generation, FrameGenPlan::Native);
        let with = Context {
            fsr4_upgrade: true,
            ..Context::default()
        };
        let p = plan(&r, &recommended(), &with);
        assert_eq!(p.native_action, None);
        assert_eq!(
            p.summary.english(),
            "the game's own FSR — FSR 4 expected through Proton"
        );
        // Without the provider in the prefix yet (a new prefix, GE-Proton
        // before its first run with the option): still the game's own FSR,
        // never OptiScaler over it, which measured 6.4 % slower here.
        r.proton = Some(super::super::report::ProtonInfo {
            prefix: "/pfx".into(),
            fsr4_provider: false,
            windows_version: None,
            tool: None,
            hip_runtime: false,
        });
        let p = plan(&r, &recommended(), &Context::default());
        assert_eq!(p.backend, Backend::Native);
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        assert_eq!(p.native_action, Some(NativeAction::Fsr4Upgrade));
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english().contains("not in this game's prefix yet")),
            "{:#?}",
            p.steps
        );
    }

    #[test]
    fn on_older_amd_the_game_keeps_its_own_upscaler_and_nothing_changes() {
        let p = plan(
            &report(sottr(), gpu(GpuVendor::Amd, Some(3))),
            &recommended(),
            &Context::default(),
        );
        assert_eq!(p.standing, Standing::Recommended);
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        assert_eq!(p.summary.english(), "the game's own XeSS");
    }

    fn named(vendor: GpuVendor, name: &str) -> GpuInfo {
        GpuInfo {
            name: name.into(),
            driver: "nvidia".into(),
            ..gpu(vendor, None)
        }
    }

    #[test]
    fn nvidia_rtx_with_native_dlss_installs_nothing() {
        let p = plan(
            &report(
                sottr(),
                named(GpuVendor::Nvidia, "AD104 [GeForce RTX 4070 Ti]"),
            ),
            &recommended(),
            &Context::default(),
        );
        assert_eq!(p.summary.english(), "the game's own DLSS");
        assert!(p.files.is_empty());
    }

    #[test]
    fn a_gtx_is_never_told_to_use_dlss() {
        // The lab laptop's GTX 1050 Ti with Shadow of the Tomb Raider, which
        // ships DLSS 2.3 and XeSS 1.1.
        let gtx = named(GpuVendor::Nvidia, "GP107M [GeForce GTX 1050 Ti Mobile]");
        let p = plan(
            &report(sottr(), gtx.clone()),
            &recommended(),
            &Context::default(),
        );
        assert_eq!(p.summary.english(), "the game's own XeSS");
        assert!(p.files.is_empty());
        assert!(
            !p.steps.iter().any(|s| s.text().english().contains("DLSS")),
            "{:#?}",
            p.steps
        );
        // A model the database does not name is not promised DLSS either.
        let unknown = named(GpuVendor::Nvidia, "10de:9999");
        let p = plan(
            &report(sottr(), unknown),
            &recommended(),
            &Context::default(),
        );
        assert_eq!(p.summary.english(), "the game's own XeSS");
        // Asked for by hand, DLSS is refused with the reason.
        let adv = AiGraphicsConfig {
            mode: Mode::Advanced,
            upscaler: Upscaler::NativeDlss,
            ..AiGraphicsConfig::default()
        };
        let p = plan(&report(sottr(), gtx), &adv, &Context::default());
        assert_eq!(p.standing, Standing::NotRecommended);
        assert_eq!(p.summary.english(), "DLSS does not run on this GPU");
        assert!(p.optiscaler.is_none());
    }

    #[test]
    fn with_two_gpus_the_plan_says_which_one_it_is_for_until_the_game_runs() {
        let mut r = report(
            sottr(),
            named(GpuVendor::Nvidia, "GP107M [GeForce GTX 1050 Ti Mobile]"),
        );
        r.gpus[0].renders_game = false;
        r.gpus.push(GpuInfo {
            card: "card1".into(),
            discrete: false,
            renders_game: false,
            ..named(GpuVendor::Intel, "Kaby Lake-H GT2 [HD Graphics 630]")
        });
        let note = |p: &Plan| {
            p.steps
                .iter()
                .any(|s| s.text().english().contains("more than one GPU"))
        };
        let p = plan(&r, &recommended(), &Context::default());
        assert!(note(&p), "{:#?}", p.steps);
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english().contains("GTX 1050 Ti"))
        );
        // Once the game has the GeForce open, it is a fact: no note.
        r.gpus[0].renders_game = true;
        assert!(!note(&plan(&r, &recommended(), &Context::default())));
    }

    #[test]
    fn anti_cheat_blocks_injection_but_still_points_at_the_games_own_upscaler() {
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.anti_cheat.push(AntiCheat {
            name: "Easy Anti-Cheat".into(),
            evidence: "EasyAntiCheat".into(),
        });
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        assert!(p.summary.english().contains("blocked by Easy Anti-Cheat"));
        r.native = Native::default();
        assert_eq!(
            plan(&r, &recommended(), &Context::default()).standing,
            Standing::Blocked
        );
    }

    #[test]
    fn a_32_bit_game_keeps_native() {
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.machine = Some(Machine::X86);
        assert!(
            plan(&r, &recommended(), &Context::default())
                .optiscaler
                .is_none()
        );
    }

    /// The Outer Worlds: Spacer's Choice Edition: FSR 2 compiled into its
    /// Unreal executable, no upscaler DLL anywhere.
    fn tow() -> Native {
        Native {
            built_in: vec![crate::graphics::scan::BuiltIn::Fsr2],
            ..Native::default()
        }
    }

    #[test]
    fn a_built_in_fsr2_under_vkd3d_stays_the_games_own_and_elsewhere_is_experimental() {
        // DX12 over VKD3D-Proton: taking it over crashed two games, so
        // Recommended keeps the game's FSR 2 and says why.
        let mut r = report(tow(), gpu(GpuVendor::Amd, Some(4)));
        r.engine = Some(crate::graphics::scan::Engine::Unreal);
        let p = plan(&r, &recommended(), &Context::default());
        assert_eq!(p.standing, Standing::Recommended);
        assert_eq!(p.summary.english(), "the game's own FSR 2");
        assert!(p.optiscaler.is_none());
        let text: Vec<String> = p.steps.iter().map(|s| s.text().english()).collect();
        assert!(
            text.iter().any(|t| t.contains("crashed the game at once")),
            "{text:#?}"
        );

        // A DX11 game (DXVK) was not tested: Recommended keeps the game's
        // own FSR 2 and says which upscaler choice can try it.
        r.api.api = Some(Api::Dx11);
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        let text: Vec<String> = p.steps.iter().map(|s| s.text().english()).collect();
        assert!(
            text.iter()
                .any(|t| t.contains("not verified by Big Game Mode")),
            "{text:#?}"
        );
        // Chosen, with experimental options allowed: Experimental, and what
        // is known is said — built in, may or may not be taken over, and
        // the wiki's Unreal tweak for a crash.
        let chosen = AiGraphicsConfig {
            mode: Mode::Advanced,
            experimental: true,
            ..AiGraphicsConfig::default()
        };
        let p = plan(&r, &chosen, &Context::default());
        assert_eq!(p.standing, Standing::Experimental);
        assert_eq!(
            p.summary.english(),
            "FSR 4 through OptiScaler, from the game's FSR 2"
        );
        let o = p.optiscaler.as_ref().unwrap();
        assert_eq!((o.input, o.output), (Input::Fsr, Output::Fsr));
        let text: Vec<String> = p.steps.iter().map(|s| s.text().english()).collect();
        assert!(
            text.iter().any(|t| t.contains("built into its executable")),
            "{text:#?}"
        );
        assert!(
            text.iter()
                .any(|t| t.starts_with("choose FSR 2 in the game's graphics menu"))
        );

        // Below RDNA 4 the game's own FSR 2 is the answer: its menu.
        let p = plan(
            &report(tow(), gpu(GpuVendor::Amd, Some(3))),
            &recommended(),
            &Context::default(),
        );
        assert_eq!(p.standing, Standing::Recommended);
        assert_eq!(p.summary.english(), "the game's own FSR 2");
        assert!(p.optiscaler.is_none());
        assert!(p.steps.iter().any(|s| matches!(s, Step::InGame(t)
            if t.english() == "choose FSR 2 (Quality) in the game's graphics menu")));
    }

    #[test]
    fn a_game_with_no_upscaler_is_told_why_and_what_works_instead() {
        let n = Native {
            // DLSS code without its DLL is nothing to take over.
            built_in: vec![crate::graphics::scan::BuiltIn::Dlss],
            ..Native::default()
        };
        let p = plan(
            &report(n, gpu(GpuVendor::Amd, Some(4))),
            &recommended(),
            &Context::default(),
        );
        assert_eq!(p.standing, Standing::NotRecommended);
        assert!(p.optiscaler.is_none());
        assert!(p.steps.iter().any(|s| matches!(s, Step::Note(t)
            if t.english().starts_with("the executable has code for DLSS"))));
        assert!(
            p.steps
                .iter()
                .filter(|s| matches!(s, Step::Instead(_)))
                .count()
                == 2,
            "{:#?}",
            p.steps
        );
    }

    #[test]
    fn dlss_only_needs_spoofing_and_is_experimental() {
        let n = Native {
            dlss: Some("2.3.2.0".into()),
            ..Native::default()
        };
        let r = report(n, gpu(GpuVendor::Amd, Some(4)));
        // Recommended does not spoof an NVIDIA GPU on its own.
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        // Chosen without experimental options: said, not installed.
        let chosen = AiGraphicsConfig {
            mode: Mode::Advanced,
            ..AiGraphicsConfig::default()
        };
        let p = plan(&r, &chosen, &Context::default());
        assert_eq!(p.standing, Standing::Experimental);
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        // With them allowed: installed, with the spoofing it needs.
        let chosen = AiGraphicsConfig {
            experimental: true,
            ..chosen
        };
        let p = plan(&r, &chosen, &Context::default());
        assert_eq!(p.standing, Standing::Experimental);
        assert_eq!(p.optiscaler.unwrap().input, Input::Dlss);
        assert!(p.files.iter().any(|f| f.ends_with("fakenvapi.dll")));
    }

    #[test]
    fn a_dxgi_owned_by_reshade_stops_the_plan_instead_of_overwriting_it() {
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.proxies.push(Proxy {
            slot: "dxgi.dll".into(),
            path: "dxgi.dll".into(),
            owner: ProxyOwner::ReShade,
            version: None,
        });
        let p = plan(&r, &recommended(), &Context::default());
        assert_eq!(p.standing, Standing::NotRecommended);
        assert!(p.files.is_empty());
    }

    #[test]
    fn gamescope_and_wine_fsr_are_turned_off_for_the_game_never_stacked() {
        let ctx = Context {
            gamescope_upscaling: true,
            wine_fsr: true,
            ..Context::default()
        };
        let p = plan(
            &report(sottr(), gpu(GpuVendor::Amd, Some(4))),
            &recommended(),
            &ctx,
        );
        assert_eq!(p.disable, [Tech::GamescopeUpscaling, Tech::WineFsr]);
    }

    fn listed(user: &str) -> Option<crate::graphics::gamedb::Entry> {
        crate::graphics::gamedb::GameDb::from_texts(Some(user))
            .lookup(Some("1"), "Game.exe")
            .cloned()
    }

    #[test]
    fn the_game_list_can_block_or_prefer_but_never_unblock() {
        let entry = |body: &str| listed(&format!("[[game]]\nsteam_app_id = \"1\"\n{body}\n"));
        let rdna4 = || report(sottr(), gpu(GpuVendor::Amd, Some(4)));

        let mut r = rdna4();
        r.listed = entry("block = \"crashes with a proxy dxgi.dll\"");
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english().contains("crashes with a proxy"))
        );

        // RDNA 4 would get OptiScaler FSR 4; the list prefers the game's own.
        let mut r = rdna4();
        r.listed = entry("prefer = \"native\"");
        let p = plan(&r, &recommended(), &Context::default());
        assert_eq!(p.summary.english(), "the game's own XeSS");
        // Advanced is the user's own choice; the list does not overrule it.
        let adv = AiGraphicsConfig {
            mode: Mode::Advanced,
            layer: Layer::OptiScaler,
            upscaler: Upscaler::Fsr,
            ..AiGraphicsConfig::default()
        };
        assert!(plan(&r, &adv, &Context::default()).optiscaler.is_some());

        let mut r = rdna4();
        r.listed = entry("prefer = \"nothing\"");
        assert_eq!(
            plan(&r, &recommended(), &Context::default()).standing,
            Standing::NotRecommended
        );

        // On a GTX, "optiscaler" makes it the plan, with the note of the
        // tested version.
        let mut r = report(
            sottr(),
            named(GpuVendor::Nvidia, "GP107M [GeForce GTX 1050 Ti Mobile]"),
        );
        r.listed = entry("prefer = \"optiscaler\"\ntested_optiscaler = \"0.9.4\"");
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_some(), "{:#?}", p.steps);
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english().contains("tested with OptiScaler 0.9.4"))
        );

        // Anti-cheat still wins over a list that asks for OptiScaler.
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.listed = entry("prefer = \"optiscaler\"");
        r.anti_cheat = vec![AntiCheat {
            name: "Easy Anti-Cheat".into(),
            evidence: "EasyAntiCheat/".into(),
        }];
        assert!(
            plan(&r, &recommended(), &Context::default())
                .optiscaler
                .is_none()
        );
    }

    #[test]
    fn frame_generation_is_never_automatic_and_is_experimental_when_chosen() {
        let ctx = Context {
            lsfg: true,
            ..Context::default()
        };
        let p = plan(
            &report(sottr(), gpu(GpuVendor::Amd, Some(4))),
            &recommended(),
            &ctx,
        );
        assert_eq!(p.optiscaler.as_ref().unwrap().frame_gen, FrameGen::Off);
        assert!(
            p.disable.is_empty(),
            "lsfg-vk alone with an upscaler is not stacking"
        );
        let adv = AiGraphicsConfig {
            mode: Mode::Advanced,
            layer: Layer::OptiScaler,
            frame_generation: FrameGeneration::OptiScaler,
            experimental: true,
            ..AiGraphicsConfig::default()
        };
        let p = plan(&report(sottr(), gpu(GpuVendor::Amd, Some(4))), &adv, &ctx);
        assert_eq!(p.standing, Standing::Experimental);
        assert!(p.disable.contains(&Tech::LsfgVk));
        // Without the experimental opt-in, it stays off.
        let p = plan(
            &report(sottr(), gpu(GpuVendor::Amd, Some(4))),
            &AiGraphicsConfig {
                experimental: false,
                ..adv.clone()
            },
            &ctx,
        );
        assert_eq!(p.optiscaler.unwrap().frame_gen, FrameGen::Off);
        // Not on a GeForce GTX, where it raised Xid errors and ended a game.
        let gtx = named(GpuVendor::Nvidia, "GP107M [GeForce GTX 1050 Ti Mobile]");
        let p = plan(&report(sottr(), gtx), &adv, &ctx);
        assert!(
            p.optiscaler
                .as_ref()
                .is_none_or(|o| o.frame_gen == FrameGen::Off),
            "{p:#?}"
        );
    }

    #[test]
    fn frame_generation_with_the_recommended_upscaler_keeps_the_recommendation() {
        // The page's choice once OptiScaler's frame generation is picked:
        // Advanced, the upscaler left on Recommended. On RDNA 4 that is
        // still OptiScaler's FSR 4, now with its frame generation — not the
        // game's own FSR with a note that the card is not RDNA 4.
        let cfg = AiGraphicsConfig {
            mode: Mode::Advanced,
            frame_generation: FrameGeneration::OptiScaler,
            experimental: true,
            ..AiGraphicsConfig::default()
        };
        let p = plan(
            &report(tow(), gpu(GpuVendor::Amd, Some(4))),
            &cfg,
            &Context::default(),
        );
        let o = p.optiscaler.expect("OptiScaler");
        assert_eq!((o.output, o.frame_gen), (Output::Fsr, FrameGen::OptiFgFsr));
        // Frame generation alone asks for OptiScaler below RDNA 4 too.
        let p = plan(
            &report(tow(), gpu(GpuVendor::Amd, Some(3))),
            &cfg,
            &Context::default(),
        );
        assert_eq!(p.optiscaler.map(|o| o.frame_gen), Some(FrameGen::OptiFgFsr));
    }

    #[test]
    fn a_native_linux_game_gets_a_plain_explanation_and_no_files() {
        let mut r = report(Native::default(), gpu(GpuVendor::Amd, Some(4)));
        r.executable = None;
        r.machine = None;
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.files.is_empty() && p.optiscaler.is_none());
        assert!(p.summary.english().contains("native Linux game"));
    }

    #[test]
    fn off_does_nothing() {
        let p = plan(
            &report(sottr(), gpu(GpuVendor::Amd, Some(4))),
            &AiGraphicsConfig::default(),
            &Context::default(),
        );
        assert!(p.optiscaler.is_none() && p.files.is_empty() && p.steps.is_empty());
    }

    #[test]
    fn a_folder_too_large_to_check_for_anti_cheat_gets_nothing_injected() {
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.scan_truncated = true;
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english() == TOO_LARGE_TO_CHECK)
        );
        r.native = Native::default();
        assert_eq!(
            plan(&r, &recommended(), &Context::default()).standing,
            Standing::Blocked
        );
        // A folder that cannot be read is named, not called too large.
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.scan_unreadable = Some("bin".into());
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        assert!(p.steps.iter().any(|s| {
            let text = s.text().english();
            text.contains("bin") && text != TOO_LARGE_TO_CHECK
        }));
    }

    #[test]
    fn a_game_with_anti_cheat_is_offered_no_layer() {
        let instead = |r: &Report| -> Vec<String> {
            plan(r, &recommended(), &Context::default())
                .steps
                .iter()
                .filter(|s| matches!(s, Step::Instead(_)))
                .map(|s| s.text().english())
                .collect()
        };
        let plain = report(Native::default(), gpu(GpuVendor::Amd, Some(4)));
        assert!(instead(&plain).iter().any(|s| s.contains("lsfg-vk")));
        let mut protected = plain.clone();
        protected.anti_cheat = vec![AntiCheat {
            name: "BattlEye".into(),
            evidence: "BattlEye".into(),
        }];
        let mut unread = plain.clone();
        unread.scan_unreadable = Some("bin".into());
        let mut too_large = plain.clone();
        too_large.scan_truncated = true;
        let mut blocked = plain;
        blocked.listed = listed("[[game]]\nsteam_app_id = \"1\"\nblock = \"it bans\"\n");
        assert!(blocked.listed.is_some());
        for r in [protected, unread, too_large, blocked] {
            let offered = instead(&r);
            assert_eq!(offered.len(), 1, "{offered:?}");
            assert!(offered[0].contains("Gamescope") && !offered[0].contains("lsfg-vk"));
        }
    }

    #[test]
    fn xess_from_the_games_own_xess_is_not_installed_and_its_libxess_never_replaced() {
        // Shadow of the Tomb Raider on an Intel card: the list prefers
        // OptiScaler, and XeSS through it is what the game already runs.
        let mut r = report(sottr(), named(GpuVendor::Intel, "DG2 [Arc A770]"));
        r.listed = listed("[[game]]\nsteam_app_id = \"1\"\nprefer = \"optiscaler\"\n");
        r.components.push(crate::graphics::scan::Component {
            kind: crate::graphics::scan::ComponentKind::Xess,
            path: "libxess.dll".into(),
            version: None,
        });
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none(), "{:#?}", p.steps);
        assert_eq!(p.summary.english(), "the game's own XeSS");
        // Chosen by hand: installed, with the game's libxess.dll kept, and
        // not Recommended (only XeSS to FSR was verified).
        let adv = AiGraphicsConfig {
            mode: Mode::Advanced,
            layer: Layer::OptiScaler,
            upscaler: Upscaler::Xess,
            ..AiGraphicsConfig::default()
        };
        let p = plan(&r, &adv, &Context::default());
        assert!(p.optiscaler.as_ref().is_some_and(|o| o.game_xess));
        assert!(
            !p.files.iter().any(|f| f.ends_with("libxess.dll")),
            "{:?}",
            p.files
        );
        assert_eq!(p.standing, Standing::Compatible);
    }

    #[test]
    fn dlss_through_optiscaler_needs_the_games_own_dlss_runtime() {
        let rtx = named(GpuVendor::Nvidia, "AD104 [GeForce RTX 4070 Ti]");
        let xess_only = Native {
            xess: Some("1.1.0.21".into()),
            ..Native::default()
        };
        let adv = AiGraphicsConfig {
            mode: Mode::Advanced,
            layer: Layer::OptiScaler,
            upscaler: Upscaler::NativeDlss,
            ..AiGraphicsConfig::default()
        };
        let p = plan(
            &report(xess_only.clone(), rtx.clone()),
            &adv,
            &Context::default(),
        );
        assert!(p.optiscaler.is_none());
        assert_eq!(p.summary.english(), "the game ships no DLSS");
        // Recommended on RTX, listed for OptiScaler: an output that runs.
        let mut r = report(xess_only, rtx);
        r.listed = listed("[[game]]\nsteam_app_id = \"1\"\nprefer = \"optiscaler\"\n");
        let o = plan(&r, &recommended(), &Context::default())
            .optiscaler
            .unwrap();
        assert_eq!(o.output, Output::Fsr);
    }

    #[test]
    fn vulkan_games_get_no_optiscaler_and_frame_generation_is_for_dx12_only() {
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.api.api = Some(Api::Vulkan);
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none() && p.files.is_empty());
        r.api.api = Some(Api::Dx11);
        let fg = AiGraphicsConfig {
            mode: Mode::Advanced,
            layer: Layer::OptiScaler,
            frame_generation: FrameGeneration::OptiScaler,
            experimental: true,
            ..AiGraphicsConfig::default()
        };
        let p = plan(&r, &fg, &Context::default());
        let o = p.optiscaler.as_ref().unwrap();
        assert_eq!(o.frame_gen, FrameGen::Off);
        assert!(
            !p.files
                .iter()
                .any(|f| f.to_string_lossy().contains("framegeneration"))
        );
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english().contains("for DirectX 12 games"))
        );
    }

    #[test]
    fn every_dll_slot_is_read_not_only_dxgi() {
        let with = |slot: &str, owner: ProxyOwner| {
            let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
            r.proxies.push(Proxy {
                slot: slot.into(),
                path: slot.into(),
                owner,
                version: None,
            });
            plan(&r, &recommended(), &Context::default())
        };
        // A second OptiScaler, or the neural proxy: stopped.
        for (slot, owner) in [
            ("winmm.dll", ProxyOwner::OptiScaler),
            ("version.dll", ProxyOwner::DlssNrOnAmd),
            ("dxgi.dll", ProxyOwner::OptiScaler),
        ] {
            let p = with(slot, owner.clone());
            assert!(p.optiscaler.is_none(), "{slot} {owner:?}");
            assert_eq!(p.summary.english(), "another tool already hooks the game");
        }
        // ReShade or Special K elsewhere: installed, and said.
        let p = with("d3d12.dll", ProxyOwner::SpecialK);
        assert!(p.optiscaler.is_some());
        assert!(
            p.problems
                .iter()
                .any(|r| r.b == Tech::SpecialK || r.a == Tech::SpecialK)
        );
        let p = with("d3d11.dll", ProxyOwner::ReShade);
        assert!(
            p.problems
                .iter()
                .any(|r| r.b == Tech::ReShade || r.a == Tech::ReShade)
        );
    }

    #[test]
    fn the_game_lists_broken_versions_and_other_slots_are_honored() {
        let mut r = report(sottr(), gpu(GpuVendor::Amd, Some(4)));
        r.listed = listed("[[game]]\nsteam_app_id = \"1\"\nbad_optiscaler = [\"0.9.4\"]\n");
        let p = plan(&r, &recommended(), &Context::default());
        assert_eq!(p.standing, Standing::NotRecommended);
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english().contains("as broken for this game"))
        );
        let other = Context {
            optiscaler_version: Some("0.9.5".into()),
            ..Context::default()
        };
        assert_eq!(
            plan(&r, &recommended(), &other).standing,
            Standing::Recommended
        );
        r.listed = listed("[[game]]\nsteam_app_id = \"1\"\nproxy = \"winmm.dll\"\n");
        let p = plan(&r, &recommended(), &Context::default());
        assert!(p.optiscaler.is_none());
        assert!(
            p.steps
                .iter()
                .any(|s| s.text().english().contains("winmm.dll"))
        );
    }

    #[test]
    fn the_games_own_upscaler_with_a_second_one_is_a_problem_too() {
        // RDNA 3: the game's own XeSS stays; Wine FSR and lsfg-vk are on.
        let ctx = Context {
            wine_fsr: true,
            lsfg: true,
            ..Context::default()
        };
        let n = Native {
            fsr_fg: true,
            ..sottr()
        };
        let p = plan(
            &report(n, gpu(GpuVendor::Amd, Some(3))),
            &recommended(),
            &ctx,
        );
        assert!(p.optiscaler.is_none());
        let pairs: Vec<(Tech, Tech)> = p.problems.iter().map(|r| (r.a, r.b)).collect();
        assert!(
            pairs.contains(&(Tech::NativeXess, Tech::WineFsr)),
            "{pairs:?}"
        );
        assert!(
            pairs.contains(&(Tech::NativeFrameGen, Tech::LsfgVk)),
            "{pairs:?}"
        );
    }
}
