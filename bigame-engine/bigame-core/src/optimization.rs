//! One model for what Tuning, a game's profile and the profile wizard set.
//!
//! The three pages show the same settings; only the scope changes. Tuning is
//! the *general* configuration every game gets, a profile is one game's,
//! and the wizard builds exactly the object the profile editor edits. What
//! they share lives here, so a page never decides a rule on its own:
//!
//! * the fixed choices (scheduler modes, 3D V-Cache modes, falcond's profile
//!   sets), with the explanation each `(i)` shows;
//! * where an effective value comes from — falcond's own rules, read in its
//!   source: the global `scx_sched`/`vcache_mode` are loaded when falcond
//!   starts, and a profile's `none` keeps them (it does not mean "off");
//! * which technologies must not run together, answered by the one
//!   compatibility matrix, [`crate::graphics::rules`];
//! * [`GameOptimization`], one game's settings read from each owner and saved
//!   back to each owner in one call.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::config::FalcondConfig;
use crate::graphics::config::AiGraphicsConfig;
use crate::graphics::rules::{self, Tech, Verdict};
use crate::models::{FrameGenBackend, UpscalingSettings};
use crate::profiles::{Agreed, Deleted, GameProfile, ProfileFile};
use crate::text::N_;
use crate::video_config::VideoConfig;

// ── Choices ─────────────────────────────────────────────────────────────────

/// One fixed value: what is written, its name and what it does. `label` and
/// `help` are marked for translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// The value in falcond's files.
    pub id: &'static str,
    /// Its name.
    pub label: &'static str,
    /// What choosing it does, in a sentence or two.
    pub help: &'static str,
}

const fn choice(id: &'static str, label: &'static str, help: &'static str) -> Choice {
    Choice { id, label, help }
}

/// `scx_sched_props`: the mode `scx_loader` starts a scheduler in. Each
/// scheduler maps a mode to its own options.
pub const SCHEDULER_MODES: &[Choice] = &[
    choice(
        "default",
        N_("Default"),
        N_("The scheduler as its authors tuned it. The safe choice when in doubt."),
    ),
    choice(
        "gaming",
        N_("Gaming"),
        N_(
            "Favours the game's threads and steady frame pacing over background work. The usual choice for playing.",
        ),
    ),
    choice(
        "power",
        N_("Power saving"),
        N_(
            "Keeps fewer cores busy so the others can sleep: for laptops on battery and light games. It can lower the frame rate.",
        ),
    ),
    choice(
        "latency",
        N_("Low latency"),
        N_(
            "Answers input and audio first, at some cost in throughput. For competitive games and streaming.",
        ),
    ),
    choice(
        "server",
        N_("Server"),
        N_("Throughput for long batch work, not for games. Listed because falcond accepts it."),
    ),
];

/// `vcache_mode`: which CCD of a dual-CCD X3D processor games prefer.
pub const VCACHE_MODES: &[Choice] = &[
    choice(
        "none",
        N_("Unchanged"),
        N_("Big Game Mode and falcond leave the driver's current preference alone."),
    ),
    choice(
        "cache",
        N_("Cache CCD"),
        N_(
            "Games prefer the CCD with the stacked 3D V-Cache. Best for most games: they gain more from cache than from clock speed.",
        ),
    ),
    choice(
        "freq",
        N_("Frequency CCD"),
        N_(
            "Games prefer the CCD without the extra cache, which clocks higher. For the few games that gain from clock speed more than from cache.",
        ),
    ),
];

/// `profile_mode`: which set of falcond's shipped profiles is used.
pub const PROFILE_SETS: &[Choice] = &[
    choice(
        "none",
        N_("Desktop"),
        N_("falcond's profiles for desktops and laptops. The right choice for a PC at a desk."),
    ),
    choice(
        "handheld",
        N_("Handheld"),
        N_(
            "Profiles for handheld PCs such as the Steam Deck or the ROG Ally: they favour battery life, and some switch performance mode off.",
        ),
    ),
    choice(
        "htpc",
        N_("Living room (HTPC)"),
        N_("Profiles for a PC connected to a TV and played from the couch."),
    ),
];

/// The choice with `id`, if there is one.
#[must_use]
pub fn find(choices: &[Choice], id: &str) -> Option<Choice> {
    choices.iter().copied().find(|c| c.id == id)
}

// ── Where a value comes from ────────────────────────────────────────────────

/// Who decides an effective value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The game's profile.
    Game,
    /// The general configuration (Tuning).
    General,
    /// Nobody: the system as it is (the kernel's scheduler, the driver's
    /// preference).
    System,
}

/// Whether a profile's scheduler or 3D V-Cache value keeps the general one:
/// falcond switches only on a value other than `none`.
#[must_use]
pub fn inherits(value: &str) -> bool {
    value.is_empty() || value == "none"
}

/// The scheduler a game runs with, its mode, and who chose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    /// The value (`none` for the kernel's own scheduler / no preference).
    pub value: String,
    /// The mode, for the scheduler; empty otherwise.
    pub mode: String,
    /// Who chose it.
    pub source: Source,
}

/// The scheduler falcond runs a game with: the profile's when it names one,
/// the general one otherwise (falcond loaded it at start-up and a profile's
/// `none` keeps it), the kernel's when neither does.
#[must_use]
pub fn effective_scheduler(profile: Option<&GameProfile>, general: &FalcondConfig) -> Effective {
    if let Some(p) = profile.filter(|p| !inherits(&p.scx_sched)) {
        return Effective {
            value: p.scx_sched.clone(),
            mode: p.scx_sched_props.clone(),
            source: Source::Game,
        };
    }
    if !inherits(&general.scx_sched) {
        return Effective {
            value: general.scx_sched.clone(),
            mode: general.scx_sched_props.clone(),
            source: Source::General,
        };
    }
    Effective {
        value: "none".to_owned(),
        mode: String::new(),
        source: Source::System,
    }
}

/// The 3D V-Cache preference a game runs with, and who chose it.
#[must_use]
pub fn effective_vcache(profile: Option<&GameProfile>, general: &FalcondConfig) -> Effective {
    if let Some(p) = profile.filter(|p| !inherits(&p.vcache_mode)) {
        return Effective {
            value: p.vcache_mode.clone(),
            mode: String::new(),
            source: Source::Game,
        };
    }
    if !inherits(&general.vcache_mode) {
        return Effective {
            value: general.vcache_mode.clone(),
            mode: String::new(),
            source: Source::General,
        };
    }
    Effective {
        value: "none".to_owned(),
        mode: String::new(),
        source: Source::System,
    }
}

/// Whether a game gets the performance power profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Performance {
    /// Yes.
    On,
    /// Its profile does not ask for it.
    Off,
    /// Its profile asks, but performance mode is off in the general
    /// configuration, which falcond reads as off for every game.
    BlockedByGeneral,
}

/// See [`Performance`].
#[must_use]
pub fn performance(profile: &GameProfile, general: &FalcondConfig) -> Performance {
    match (profile.performance_mode, general.enable_performance_mode) {
        (false, _) => Performance::Off,
        (true, true) => Performance::On,
        (true, false) => Performance::BlockedByGeneral,
    }
}

// ── Conflicts ───────────────────────────────────────────────────────────────

/// A technology a setting switches on, where two of them can collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    /// Wine's fullscreen FSR (general).
    WineFsr,
    /// Gamescope rendering below its output size (general or per game).
    GamescopeUpscaling,
    /// `OptiScaler` upscaling (a game's AI Graphics).
    OptiScalerUpscaling,
    /// `OptiScaler` frame generation (a game's AI Graphics).
    OptiScalerFrameGen,
    /// lsfg-vk frame generation (a game's entry).
    LsfgVk,
}

impl Feature {
    /// The technology in the compatibility matrix.
    #[must_use]
    pub fn tech(self) -> Tech {
        match self {
            Self::WineFsr => Tech::WineFsr,
            Self::GamescopeUpscaling => Tech::GamescopeUpscaling,
            Self::OptiScalerUpscaling => Tech::OptiScalerUpscaler,
            Self::OptiScalerFrameGen => Tech::OptiScalerFrameGen,
            Self::LsfgVk => Tech::LsfgVk,
        }
    }

    /// A short name for a button ("Use …", "Keep …"), marked for
    /// translation.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::WineFsr => "Wine FSR",
            Self::GamescopeUpscaling => N_("Gamescope upscaling"),
            Self::OptiScalerUpscaling => N_("OptiScaler upscaling"),
            Self::OptiScalerFrameGen => N_("OptiScaler frame generation"),
            Self::LsfgVk => "lsfg-vk",
        }
    }

    /// Whether this is a frame generator (the other job is upscaling).
    #[must_use]
    pub fn generates_frames(self) -> bool {
        matches!(self, Self::OptiScalerFrameGen | Self::LsfgVk)
    }
}

/// Two technologies that must not both be on, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// What the user is switching on.
    pub requested: Feature,
    /// What is already on.
    pub active: Feature,
    /// The matrix's reason, marked for translation.
    pub why: &'static str,
}

/// The conflict between switching on `requested` while `active` is on, as
/// the compatibility matrix rules it; `None` when they may run together.
#[must_use]
pub fn conflict(requested: Feature, active: Feature) -> Option<Conflict> {
    if requested == active {
        return None;
    }
    let rule = rules::check(requested.tech(), active.tech());
    (rule.verdict == Verdict::Conflict).then_some(Conflict {
        requested,
        active,
        why: rule.why,
    })
}

/// Whether the general Gamescope settings upscale: Gamescope on, with a
/// render size below the output.
#[must_use]
pub fn gamescope_upscales(u: &UpscalingSettings) -> bool {
    u.gamescope_enabled && u.base_width > 0 && u.base_height > 0
}

/// The general features switched on in `video`.
#[must_use]
pub fn general_features(video: &VideoConfig) -> Vec<Feature> {
    let mut on = Vec::new();
    if video.upscaling.wine_fsr_enabled {
        on.push(Feature::WineFsr);
    }
    if gamescope_upscales(&video.upscaling) {
        on.push(Feature::GamescopeUpscaling);
    }
    on
}

/// Conflicts already in the general configuration — a file from an older
/// version, or edited by hand — to be named on the page with a way out.
#[must_use]
pub fn general_conflicts(video: &VideoConfig) -> Vec<Conflict> {
    let on = general_features(video);
    let mut out = Vec::new();
    for (i, &a) in on.iter().enumerate() {
        for &b in &on[i + 1..] {
            if let Some(c) = conflict(a, b) {
                out.push(c);
            }
        }
    }
    out
}

/// Switch a general feature off in `video`. Gamescope upscaling goes by
/// dropping the render size: Gamescope keeps running if it was on for
/// anything else (a frame limit, a stable fullscreen).
pub fn turn_off_general(video: &mut VideoConfig, feature: Feature) {
    match feature {
        Feature::WineFsr => video.upscaling.wine_fsr_enabled = false,
        Feature::GamescopeUpscaling => {
            video.upscaling.base_width = 0;
            video.upscaling.base_height = 0;
        }
        // Per-game features: nothing general to change.
        Feature::OptiScalerUpscaling | Feature::OptiScalerFrameGen | Feature::LsfgVk => {}
    }
}

/// What `OptiScaler` does in a game Big Game Mode installed it into: the
/// upscaler, and whether it generates frames (chosen on its page, or later
/// from its own overlay).
#[must_use]
pub fn optiscaler_features(process: &str) -> Vec<Feature> {
    let off = crate::graphics::launch_disables(
        &crate::graphics::state_dir(),
        &crate::game_settings::dir(),
        process,
    );
    if off.is_empty() {
        return Vec::new();
    }
    let mut on = vec![Feature::OptiScalerUpscaling];
    if off.contains(&Tech::LsfgVk) {
        on.push(Feature::OptiScalerFrameGen);
    }
    on
}

// ── One game's settings ─────────────────────────────────────────────────────

/// lsfg-vk's values for one game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameGeneration {
    /// Frames shown per rendered frame; 1 is off.
    pub multiplier: u32,
    /// Motion estimation resolution, 25–100 %.
    pub flow_scale: u32,
    /// lsfg-vk's performance mode.
    pub performance: bool,
    /// HDR.
    pub hdr: bool,
    /// Present mode index (0 FIFO, 1 lsfg-vk's choice, 2 mailbox, 3 immediate).
    pub present_mode: u32,
}

impl Default for FrameGeneration {
    fn default() -> Self {
        Self {
            multiplier: 1,
            flow_scale: 100,
            performance: false,
            hdr: false,
            present_mode: 1,
        }
    }
}

impl FrameGeneration {
    /// Whether it generates frames.
    #[must_use]
    pub fn on(&self) -> bool {
        self.multiplier > 1
    }
}

/// One game's settings, whichever page made them: the falcond profile (with
/// Big Game Mode's Gamescope choice), the game's own launch settings, lsfg-vk's
/// entry and `MangoHud`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameOptimization {
    /// The falcond profile. Its `fg_*` fields are a copy of
    /// [`Self::frame_generation`], kept for exports. Its `gamescope` table is
    /// an older version's, read into [`Self::launch`] and never written.
    pub profile: GameProfile,
    /// The game's own Gamescope, Wine FSR and vkBasalt values over Tuning's,
    /// kept in the game's settings (`crate::game_settings`).
    pub launch: crate::game_launch::GameLaunch,
    /// lsfg-vk, as its own file holds it.
    pub frame_generation: FrameGeneration,
    /// `MangoHud`.
    pub mangohud: crate::mangohud::Mode,
    /// The file this was read from, or last saved to.
    opened: Option<Opened>,
    /// The launch settings as saved, to know whether they changed. `None`
    /// writes them whatever they are.
    saved_launch: Option<crate::game_launch::GameLaunch>,
    /// `MangoHud` as saved, to know whether it changed.
    saved_mangohud: crate::mangohud::Mode,
    /// lsfg-vk's values as read, to know whether they changed: an entry the
    /// user keeps in lsfg-vk-ui is theirs until this page changes it.
    saved_frame_generation: FrameGeneration,
    /// The process the `saved_` values are of; empty for none.
    read_for: String,
    /// The last save left a part kept outside the profile's file unwritten.
    is_partly_saved: bool,
    /// The processes the profile was for before saves renamed it, while parts
    /// kept outside its file are still theirs, the oldest first.
    left_behind: Vec<String>,
}

/// A profile's file, and the process it was for when it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Opened {
    file: ProfileFile,
    process: String,
    /// The user's file: a save writes over it, or moves it.
    users: bool,
}

/// What a save did beyond the profile, which is saved first and whose
/// failure is the save's error.
#[derive(Debug, Default)]
pub struct SaveReport {
    /// The game's process name, which the profile is saved under.
    pub process: String,
    /// The files this profile was read from, or replaces, that are still there.
    pub old_files: Vec<anyhow::Error>,
    /// What taking a renamed profile's old processes out of their launchers
    /// did.
    pub old_launchers: Vec<Deleted>,
    /// Where the game's settings file is now, when it was damaged and was
    /// set aside.
    pub settings_set_aside: Option<PathBuf>,
    /// lsfg-vk's entry could not be written.
    pub frame_generation: Option<anyhow::Error>,
    /// The game's own settings (its launch settings, an import's AI Graphics
    /// choices) could not be written.
    pub launch: Option<anyhow::Error>,
    /// falcond is not installed: the performance profile was not written,
    /// since nothing would read it; every other part was.
    pub falcond_missing: bool,
    /// `MangoHud` was written (or refused, or failed); `None` when it did
    /// not change.
    pub mangohud: Option<Result<crate::mangohud::Applied>>,
    /// Gamescope and the game's own variables in a Steam game's launch
    /// options.
    pub gamescope: Option<Result<crate::steam_gamescope::Applied>>,
    /// Gamescope, Wine FSR and the game's own variables in a Heroic game's
    /// settings in Heroic.
    pub heroic: Option<Result<crate::heroic_launch::Applied>>,
}

impl GameOptimization {
    /// A new profile for `process`: the defaults every page starts from, and
    /// what the game has already of the parts kept elsewhere.
    #[must_use]
    pub fn new(process: &str) -> Self {
        Self::without_a_file(GameProfile {
            name: process.to_owned(),
            ..GameProfile::default()
        })
    }

    /// The settings of the profile in file `stem`, each part read from its
    /// owner.
    ///
    /// # Errors
    /// Returns an error as [`crate::profiles::open`] does.
    pub fn open(stem: &str) -> Result<Self> {
        let (profile, file) = crate::profiles::open(stem)?;
        let opened = Opened {
            process: profile.name.clone(),
            users: crate::profiles::is_users(stem),
            file,
        };
        let mut me = Self::without_a_file(profile);
        me.opened = Some(opened);
        Ok(me)
    }

    /// What the game whose process is `process` runs with: its profile, or
    /// the defaults of one that has none.
    #[must_use]
    pub fn for_process(process: &str) -> Self {
        crate::profiles::for_process(process).map_or_else(
            || Self::new(process),
            |profile| {
                Self::without_a_file(GameProfile {
                    name: process.to_owned(),
                    ..profile
                })
            },
        )
    }

    /// The settings an imported profile asks for. It carries no launch
    /// settings of its own and no `MangoHud`, so the game keeps those it has,
    /// and its frame generation too unless the file `gives_frames`.
    #[must_use]
    pub fn imported(profile: GameProfile, gives_frames: bool) -> Self {
        let frame_generation = FrameGeneration {
            multiplier: profile.fg_multiplier,
            flow_scale: profile.fg_flow_scale,
            performance: profile.fg_perf_mode,
            hdr: profile.fg_hdr,
            present_mode: profile.fg_present_mode,
        };
        let mut me = Self::without_a_file(profile);
        if gives_frames {
            me.frame_generation = frame_generation;
            if !frame_generation.on() {
                me.saved_frame_generation = frame_generation;
            }
        }
        me.sync_copy();
        me
    }

    /// `profile`, with what its game has of the parts kept elsewhere.
    fn without_a_file(mut profile: GameProfile) -> Self {
        // A profile written before 2.4.0 gets them at its next save.
        crate::profiles::keep_proton_protections(&mut profile);
        let mut me = Self::from_profile(profile);
        if !me.profile.name.is_empty() {
            me.frame_generation = frame_generation_of(&me.profile.name);
            me.saved_frame_generation = me.frame_generation;
            me.read_settings();
        }
        me.sync_copy();
        me
    }

    /// Read what the game's settings file holds: `MangoHud` and the launch
    /// settings.
    fn read_settings(&mut self) {
        self.mangohud = crate::mangohud::mode_for(&self.profile.name);
        self.saved_mangohud = self.mangohud;
        self.launch = crate::game_settings::load(&self.profile.name)
            .map(|s| s.launch)
            .unwrap_or_default();
        self.saved_launch = Some(self.launch);
        self.take_legacy_gamescope();
    }

    /// The file this was read from, or last saved to, as
    /// [`crate::profiles::open`] takes it.
    #[must_use]
    pub fn stem(&self) -> Option<&str> {
        self.opened.as_ref().map(|o| o.file.stem.as_str())
    }

    /// Whether that file is the user's, which can be deleted, and not one
    /// falcond ships.
    #[must_use]
    pub fn is_users(&self) -> bool {
        self.own().is_some()
    }

    fn own(&self) -> Option<&Opened> {
        self.opened.as_ref().filter(|o| o.users)
    }

    /// The process the user's profile was for, when it is for another one
    /// now: a save then renames it.
    #[must_use]
    pub fn renamed_from(&self) -> Option<&str> {
        self.own()
            .map(|o| o.process.as_str())
            .filter(|old| !old.eq_ignore_ascii_case(&self.profile.name))
    }

    /// Make this a profile of its own, whose save leaves the one it was read
    /// from as it is.
    pub fn keep_original(&mut self) {
        self.opened = None;
        self.left_behind.clear();
    }

    /// Whether the last save left a part unwritten, which saving again tries
    /// once more: the launch settings, lsfg-vk's entry, `MangoHud` or what is
    /// still in the launchers of the process the profile was for.
    #[must_use]
    pub fn is_partly_saved(&self) -> bool {
        self.is_partly_saved
    }

    /// Take what is saved for the profile's process, another one than this
    /// was read for or one whose profile this replaces (`replaces`), as saved:
    /// a save then writes every part. Frame generation that is off leaves the
    /// entry the game may have alone, unless this replaces its profile.
    fn read_saved_again(&mut self, replaces: bool) {
        let name = &self.profile.name;
        self.saved_launch = None;
        self.saved_mangohud = crate::mangohud::mode_for(name);
        self.saved_frame_generation = if replaces || self.frame_generation.on() {
            frame_generation_of(name)
        } else {
            self.frame_generation
        };
    }

    /// Take what the game has already of the parts kept elsewhere, for a
    /// profile that began with no process: what the person left as the blank
    /// page had it stays as the game has it.
    fn keep_what_the_game_has(&mut self) {
        let has = Self::new(&self.profile.name);
        crate::profiles::keep_proton_protections(&mut self.profile);
        self.launch = self.launch.or(has.launch);
        self.saved_launch = has.saved_launch;
        if self.mangohud == crate::mangohud::Mode::default() {
            self.mangohud = has.mangohud;
        }
        self.saved_mangohud = has.saved_mangohud;
        if self.frame_generation == FrameGeneration::default() {
            self.frame_generation = has.frame_generation;
        }
        self.saved_frame_generation = has.saved_frame_generation;
        self.read_for = has.read_for;
        self.sync_copy();
    }

    /// A profile's `[gamescope]` table, from an older version, becomes the
    /// game's own values when it has none yet; the table itself goes, so
    /// there is one place they live.
    fn take_legacy_gamescope(&mut self) {
        if let Some(old) = self.profile.gamescope.take()
            && !self.launch.sets_gamescope()
        {
            let moved = crate::game_launch::GameLaunch::from_legacy(&old);
            self.launch = crate::game_launch::GameLaunch {
                wine_fsr: self.launch.wine_fsr,
                wine_fsr_mode: self.launch.wine_fsr_mode,
                vkbasalt: self.launch.vkbasalt,
                ..moved
            };
        }
    }

    fn from_profile(profile: GameProfile) -> Self {
        let mut me = Self {
            read_for: profile.name.clone(),
            profile,
            launch: crate::game_launch::GameLaunch::default(),
            frame_generation: FrameGeneration::default(),
            mangohud: crate::mangohud::Mode::Off,
            opened: None,
            saved_launch: Some(crate::game_launch::GameLaunch::default()),
            saved_mangohud: crate::mangohud::Mode::Off,
            saved_frame_generation: FrameGeneration::default(),
            is_partly_saved: false,
            left_behind: Vec::new(),
        };
        me.sync_copy();
        me
    }

    /// Keep the profile's copy of lsfg-vk's values in step.
    fn sync_copy(&mut self) {
        let f = self.frame_generation;
        self.profile.fg_multiplier = f.multiplier;
        self.profile.fg_flow_scale = f.flow_scale;
        self.profile.fg_perf_mode = f.performance;
        self.profile.fg_hdr = f.hdr;
        self.profile.fg_present_mode = f.present_mode;
        // Never read by anything: lsfg-vk takes the DLL from its [global].
        self.profile.fg_dll_path = None;
        // Older wizards wrote `scx_sched = ` (empty), which falcond does not
        // parse; it meant "keep the general one", which is `none`.
        for (value, default) in [
            (&mut self.profile.scx_sched, "none"),
            (&mut self.profile.vcache_mode, "none"),
            (&mut self.profile.scx_sched_props, "default"),
        ] {
            if value.trim().is_empty() {
                default.clone_into(value);
            }
        }
    }

    /// Whether the person set something here otherwise than in `other`: where
    /// each came from, or what is saved of it, is no difference.
    #[must_use]
    pub fn differs_from(&self, other: &Self) -> bool {
        self.profile != other.profile
            || self.launch != other.launch
            || self.frame_generation != other.frame_generation
            || self.mangohud != other.mangohud
    }

    /// Warnings a save should mention, and errors that stop it (marked for
    /// translation).
    #[must_use]
    pub fn problems(&self) -> (Vec<&'static str>, Vec<&'static str>) {
        let errors = crate::profiles::critical_errors(&self.profile);
        let warnings = crate::profiles::validate(&self.profile)
            .into_iter()
            .filter(|w| !errors.contains(w))
            .collect();
        (errors, warnings)
    }

    /// Save every part to its owner: the profile through the privileged
    /// helper (which reloads falcond), lsfg-vk's entry, then `MangoHud` if it
    /// changed. Blocking: it may wait on a Polkit prompt.
    ///
    /// Without falcond the profile is not written (nothing would read it, and
    /// its directory may not exist) and the rest is saved all the same.
    ///
    /// What the user has already and this would lose, a profile for the game
    /// other than the one this was read from included, goes only as `agreed`.
    ///
    /// # Errors
    /// Returns an error when the profile itself is not saved, as
    /// [`crate::profiles::save_file`] does; then nothing else is written.
    pub fn save(&mut self, agreed: Agreed) -> Result<SaveReport> {
        self.save_with_ai(None, agreed)
    }

    /// [`Self::save`], with an import's AI Graphics choices.
    pub(crate) fn save_with_ai(
        &mut self,
        ai: Option<AiGraphicsConfig>,
        agreed: Agreed,
    ) -> Result<SaveReport> {
        let falcond = crate::capabilities::which("falcond").is_some();
        self.sync_copy();
        if self.read_for != self.profile.name
            && let Some(key) = launchers_spelling(
                &self.profile.name,
                crate::games::detect_all()
                    .iter()
                    .filter(|g| g.has_real_executable())
                    .map(crate::games::DetectedGame::profile_key),
            )
        {
            self.profile.name = key;
        }
        let name = self.profile.name.clone();
        if self.read_for.is_empty() {
            self.keep_what_the_game_has();
        }
        let mut report = SaveReport {
            process: name.clone(),
            falcond_missing: !falcond,
            ..SaveReport::default()
        };
        let moved_from = self.save_file(&name, agreed, &mut report)?;
        self.left_behind.extend(moved_from);
        self.left_behind.retain(|old| *old != name);
        if agreed.replace || self.read_for != name {
            self.read_saved_again(agreed.replace);
        }
        self.read_for.clone_from(&name);
        report.frame_generation = self.save_frame_generation().err();
        if report.frame_generation.is_none() {
            for old in &self.left_behind {
                crate::profiles::forget_frame_generation(old);
            }
        }
        let carried: Vec<_> = self
            .left_behind
            .iter()
            .map(|old| crate::game_settings::load(old).unwrap_or_default())
            .collect();
        match save_settings(
            &crate::game_settings::dir(),
            &name,
            (self.saved_launch != Some(self.launch)).then_some(self.launch),
            ai,
            &carried,
        ) {
            Ok(aside) => {
                report.settings_set_aside = aside;
                self.saved_launch = Some(self.launch);
                // Before the new one's launch options are written: the two can
                // be the same game in Steam or Heroic.
                report.old_launchers = self
                    .left_behind
                    .iter()
                    .zip(&carried)
                    .map(|(old, had)| move_in_launchers(old, had, &name))
                    .collect();
            }
            Err(e) => report.launch = Some(e),
        }
        report.gamescope = Some(crate::steam_gamescope::apply(
            &self.profile.name,
            self.steam_wanted(),
        ));
        report.heroic = Some(self.apply_heroic());
        if self.mangohud != self.saved_mangohud {
            let applied = crate::mangohud::apply(&self.profile.name, self.mangohud);
            if matches!(
                applied,
                Ok(crate::mangohud::Applied::Launcher { .. }
                    | crate::mangohud::Applied::LaunchPlan
                    | crate::mangohud::Applied::SteamLaunchOptions(_))
            ) {
                self.saved_mangohud = self.mangohud;
            }
            report.mangohud = Some(applied);
        }
        if report.launch.is_none() && report.frame_generation.is_none() {
            let mut moved = report.old_launchers.iter().map(Deleted::complete);
            self.left_behind
                .retain(|_| !moved.next().is_some_and(|is_out| is_out));
        }
        self.is_partly_saved = report.launch.is_some()
            || !self.left_behind.is_empty()
            || self.frame_generation_changed()
            || self.mangohud != self.saved_mangohud;
        Ok(report)
    }

    /// Save the profile's file as `name`. Returns the process its profile was
    /// for, when it was another one and this moved it.
    fn save_file(
        &mut self,
        name: &str,
        agreed: Agreed,
        report: &mut SaveReport,
    ) -> Result<Option<String>> {
        let own = self.own().cloned();
        let own_file = own.as_ref().map(|o| &o.file);
        let is_renamed = own.as_ref().is_some_and(|o| o.process != name);
        if report.falcond_missing {
            if !agreed.replace {
                crate::profiles::ensure_new(name, own_file.map(|f| f.stem.as_str()))?;
            }
            if is_renamed {
                self.opened = None;
            }
            return Ok(None);
        }
        let written = crate::profiles::save_file(&mut self.profile, own_file, agreed)?;
        self.opened = Some(Opened {
            file: ProfileFile {
                stem: name.to_owned(),
                text: written.text,
            },
            process: name.to_owned(),
            users: true,
        });
        let is_moved = is_renamed && written.left.opened.is_none();
        report.old_files = written.left.replaced;
        report.old_files.extend(written.left.opened);
        Ok(own.filter(|_| is_moved).map(|o| o.process))
    }

    /// Write lsfg-vk's file only when this page changed its values: saving a
    /// profile for its scheduler must not take over, or set aside, an entry
    /// the user keeps in lsfg-vk-ui.
    fn save_frame_generation(&mut self) -> Result<()> {
        let f = self.frame_generation;
        if self.frame_generation_changed() {
            crate::fg::save_for_game(
                &self.profile.name,
                f.multiplier,
                f.flow_scale,
                f.performance,
                f.hdr,
                f.present_mode,
            )?;
            self.saved_frame_generation = f;
        }
        Ok(())
    }

    /// Whether lsfg-vk's values differ from those read from its file.
    fn frame_generation_changed(&self) -> bool {
        self.frame_generation != self.saved_frame_generation
    }
}

/// Take what Big Game Mode wrote for the process `old`, which `had` those
/// settings, out of its launchers. The game known as `name` now keeps the FSR 4
/// upgrade in its Steam launch options; another game does not get it, since AI
/// Graphics has not looked at that one (it can have anti-cheat).
fn move_in_launchers(old: &str, had: &crate::game_settings::GameSettings, name: &str) -> Deleted {
    let apps = crate::steam_gamescope::steam_apps(name);
    let is_old_known = !crate::steam_gamescope::steam_apps(old).is_empty();
    let mut unnamed = Ok(());
    if had.steam_gamescope.is_some() && had.steam_gamescope_apps.is_empty() {
        // Written before the apps were recorded: they are the renamed game's.
        unnamed = crate::game_settings::change(old, |settings| {
            settings.steam_gamescope_apps.clone_from(&apps);
        });
    }
    let kept = keep_fsr4_upgrade(old, had, name, &apps, is_old_known);
    // Not handed over, it stays for the page's next save to try again. It is
    // owed meanwhile, so that without one it does not stay for good.
    let mut owed = Ok(());
    if kept.is_err() {
        crate::turbo_preset::mark_launchers_owed();
        owed = crate::game_settings::change(old, |s| s.steam_owed_off.fsr4 = true);
    }
    let mut out = crate::profiles::remove_from_launchers(old, kept.is_err());
    out.settings = out.settings.or(unnamed.err()).or(kept.err()).or(owed.err());
    crate::profiles::owe_fsr4(old, &mut out);
    out
}

/// Hand the record of the FSR 4 upgrade in the launch options of `apps`, the
/// Steam games now known as `name`, over from `old`. The options stay as they
/// are, so an open Steam does not matter.
fn keep_fsr4_upgrade(
    old: &str,
    had: &crate::game_settings::GameSettings,
    name: &str,
    apps: &[String],
    is_old_known: bool,
) -> Result<()> {
    use crate::graphics::fsr4_upgrade::Added;

    let mut kept = had.steam_fsr4_upgrade.clone().unwrap_or_default();
    // An older record names no app: with no game known as `old`, it is the
    // renamed one's. `old` keeps it so named when it cannot be handed over.
    if !is_old_known && !apps.is_empty() && kept.iter().any(|added| added.app.is_none()) {
        crate::game_settings::change(old, |settings| {
            kept.clear();
            for added in settings.steam_fsr4_upgrade.iter().flatten() {
                if added.app.is_some() {
                    kept.push(added.clone());
                } else {
                    kept.extend(apps.iter().map(|app| Added {
                        app: Some(app.clone()),
                        ..added.clone()
                    }));
                }
            }
            if let Some(added) = &mut settings.steam_fsr4_upgrade {
                added.clone_from(&kept);
            }
        })?;
    }
    let is_kept = |added: &Added| added.app.as_ref().is_some_and(|app| apps.contains(app));
    kept.retain(is_kept);
    if kept.is_empty() {
        return Ok(());
    }
    crate::game_settings::change(name, |settings| {
        let own = settings.steam_fsr4_upgrade.get_or_insert_default();
        kept.retain(|added| {
            !own.iter()
                .any(|o| o.account == added.account && o.app == added.app)
        });
        own.append(&mut kept);
    })?;
    crate::game_settings::change(old, |settings| {
        if let Some(added) = &mut settings.steam_fsr4_upgrade {
            added.retain(|added| !is_kept(added));
        }
        settings.steam_owed_off.fsr4 = false;
    })
}

/// lsfg-vk's values for `process`, off when it has no entry.
fn frame_generation_of(process: &str) -> FrameGeneration {
    let (multiplier, flow_scale, performance, hdr, present_mode) =
        crate::fg::read_profile_any(process);
    FrameGeneration {
        multiplier,
        flow_scale,
        performance,
        hdr,
        present_mode,
    }
}

/// `name` as the launchers spell it in `processes`, when they spell it
/// otherwise: falcond ignores case, and what is written into a launcher does
/// not.
fn launchers_spelling<'a>(name: &str, processes: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut same = processes
        .filter(|process| process.eq_ignore_ascii_case(name))
        .peekable();
    let first = (*same.peek()?).to_owned();
    (!same.any(|process| process == name)).then_some(first)
}

/// Write what changed of the settings of the game `name` into its file in
/// `folder`, keeping everything else there. A damaged file is set aside first
/// ([`crate::game_settings::change_or_start_over`]), and where is returned.
///
/// `carried` are the settings of the processes the profile was for until now,
/// the oldest first: the game keeps the last AI Graphics choices and the FSR 4
/// upgrade it had there.
fn save_settings(
    folder: &Path,
    name: &str,
    launch: Option<crate::game_launch::GameLaunch>,
    ai: Option<AiGraphicsConfig>,
    carried: &[crate::game_settings::GameSettings],
) -> Result<Option<PathBuf>> {
    crate::game_settings::change_or_start_over(folder, name, |settings| {
        // The process has a profile again: what a deleted one left is its own.
        settings.steam_owed_off = crate::game_settings::SteamOwedOff::default();
        if let Some(launch) = launch {
            settings.launch = launch;
        }
        for had in carried.iter().rev() {
            if settings.ai_graphics == AiGraphicsConfig::default() {
                settings.ai_graphics = had.ai_graphics.clone();
            }
            settings.heroic_fsr4_upgrade |= had.heroic_fsr4_upgrade
                && !crate::heroic_launch::is_of_another_game(&had.heroic, name);
        }
        if let Some(ai) = ai {
            settings.ai_graphics = ai;
        }
    })
}

/// Bring every Steam game that has a Gamescope wrapper or variables from
/// Big Game Mode, or launch settings of its own, in line with Tuning: what a
/// game leaves to Tuning (the sizes and filter of Always, Wine FSR's mode)
/// must follow a change there into its launch options too. Other games are
/// left alone. Each result says what happened for that game.
#[must_use]
pub fn refresh_steam_gamescope() -> Vec<(String, anyhow::Result<crate::steam_gamescope::Applied>)> {
    let mut out = Vec::new();
    // Read once: a game with launch settings of its own and nothing written
    // yet is looked at only if Steam starts it.
    let mut steam_games: Option<std::collections::HashSet<String>> = None;
    let mut games: Vec<_> = crate::game_settings::names()
        .into_iter()
        .filter_map(|name| crate::game_settings::load(&name).ok().map(|s| (name, s)))
        .collect();
    // What is owed comes out first: a renamed game's new name would take a
    // variable the old one left for the user's own.
    games.sort_by_key(|(_, settings)| !settings.steam_owed_off.launch);
    for (name, settings) in games {
        if !settings.has_launch_options() {
            if settings.launch.is_empty() && !uncapped_for_frame_generation(&name) {
                continue;
            }
            let steam = steam_games.get_or_insert_with(|| {
                crate::games::detect_all()
                    .into_iter()
                    .filter(|g| g.source == crate::games::Source::Steam)
                    .map(|g| g.profile_key().to_owned())
                    .collect()
            });
            if !steam.contains(&name) {
                continue;
            }
        }
        let wanted = if settings.steam_owed_off.launch {
            crate::steam_gamescope::Wanted::default()
        } else {
            GameOptimization::for_process(&name).steam_wanted()
        };
        out.push((name.clone(), crate::steam_gamescope::apply(&name, wanted)));
    }
    out
}

/// What the Steam game whose process is `process` gets in its launch
/// options from Big Game Mode, as saved now; `wine_fsr_off` in place of the
/// saved choice to switch Wine FSR off for it, when given.
#[must_use]
pub fn steam_wanted(process: &str, wine_fsr_off: Option<bool>) -> crate::steam_gamescope::Wanted {
    let game = GameOptimization::for_process(process);
    let off = wine_fsr_off
        .unwrap_or_else(|| crate::game_settings::load(process).is_ok_and(|s| s.steam_wine_fsr_off));
    game.steam_wanted_with(off)
}

impl GameOptimization {
    /// What a Steam game's launch options get from Big Game Mode: the
    /// Gamescope wrapper and the variables for its own launch settings.
    fn steam_wanted(&self) -> crate::steam_gamescope::Wanted {
        let off =
            crate::game_settings::load(&self.profile.name).is_ok_and(|s| s.steam_wine_fsr_off);
        self.steam_wanted_with(off)
    }

    /// [`Self::steam_wanted`], with Wine FSR switched off for the game
    /// (`wine_fsr_off`) or not.
    fn steam_wanted_with(&self, wine_fsr_off: bool) -> crate::steam_gamescope::Wanted {
        let video = crate::video_config::load();
        let optiscaler =
            optiscaler_features(&self.profile.name).contains(&Feature::OptiScalerUpscaling);
        let gamescope = self.steam_gamescope_segment(&video, optiscaler);
        let upscales = !optiscaler
            && gamescope.is_some()
            && self
                .launch
                .upscales(&video.upscaling, self.profile.gamescope_mode, false);
        let mut words =
            self.launch
                .steam_env(&video.upscaling, upscales, optiscaler || wine_fsr_off);
        if self.launch.frame_limit == 0 && uncapped_for_frame_generation(&self.profile.name) {
            words.extend(UNCAPPED.map(|(k, v)| format!("{k}={v}")));
        }
        let env = words.join(" ");
        crate::steam_gamescope::Wanted {
            gamescope,
            env: (!env.is_empty()).then_some(env),
            wine_fsr_off,
            drop_their_wine_fsr_on: false,
        }
    }

    /// The Gamescope wrapper a Steam game's launch options get. Only what
    /// the game's own profile asks for: Always (with Tuning's settings for
    /// whatever the game leaves to them), or Automatic when the game's own
    /// values need Gamescope. The general switch is for games Big Game Mode
    /// starts itself and does not wrap every Steam game. Where `OptiScaler`
    /// already upscales, no render size. The Flatpak Steam runs Flathub's
    /// Gamescope, whose options are not the system's.
    fn steam_gamescope_segment(&self, video: &VideoConfig, optiscaler: bool) -> Option<String> {
        use crate::gamescope::Mode;
        let mode = self.profile.gamescope_mode;
        if mode == Mode::Disabled || (mode == Mode::Auto && !self.launch.sets_gamescope()) {
            return None;
        }
        let mut cfg = self
            .launch
            .config(&video.upscaling, mode)
            .with_screen_output(crate::screen::primary_size());
        if optiscaler {
            cfg.render_width = 0;
            cfg.render_height = 0;
        }
        let caps = if crate::steam::only_flatpak(&crate::steam::users(&crate::paths::home_dir())) {
            Some(crate::capabilities::GamescopeCaps::default())
        } else {
            crate::capabilities::gamescope_cached()
        };
        let segment = crate::steam_gamescope::segment(
            mode,
            &cfg,
            caps.as_ref(),
            crate::hardware::detect_session(),
        )?;
        Some(if self.vkbasalt_on(video) {
            crate::steam_gamescope::keeping_vkbasalt_in_the_game(&segment)
        } else {
            segment
        })
    }

    /// Whether vkBasalt is on for this game where its launcher starts it:
    /// its own choice, or the session's (a Turbo preset's over Tuning's).
    fn vkbasalt_on(&self, video: &VideoConfig) -> bool {
        crate::capabilities::vkbasalt_installed()
            && self.launch.vkbasalt.unwrap_or_else(|| {
                video.upscaling.vkbasalt_enabled || crate::turbo_preset::active_levers().vkbasalt
            })
    }
}

// ── Heroic ──────────────────────────────────────────────────────────────────

/// Proton's FSR 4 upgrade, for both flavors a Heroic game may run: GE-Proton
/// reads the first (and then fetches AMD's provider itself), Valve's Proton
/// the second (`crate::graphics::fsr4_upgrade`).
const HEROIC_FSR4: [(&str, &str); 2] = [("PROTON_FSR4_UPGRADE", "1"), ("FSR4_UPGRADE", "1")];

impl GameOptimization {
    /// Write this game's own launch settings into its settings in Heroic
    /// (`crate::heroic_launch`), taking out what Big Game Mode wrote there
    /// before. A game Heroic does not start is left alone.
    ///
    /// # Errors
    /// Returns an error when a settings file cannot be read, is not JSON,
    /// or cannot be written.
    pub fn apply_heroic(&self) -> Result<crate::heroic_launch::Applied> {
        let fsr4 =
            crate::game_settings::load(&self.profile.name).is_ok_and(|s| s.heroic_fsr4_upgrade);
        self.apply_heroic_with(fsr4, |_| {})
    }

    /// [`Self::apply_heroic`], with Proton's FSR 4 upgrade on or off and
    /// `choice` made in the game's saved settings.
    fn apply_heroic_with(
        &self,
        fsr4: bool,
        choice: impl FnOnce(&mut crate::game_settings::GameSettings),
    ) -> Result<crate::heroic_launch::Applied> {
        let video = crate::video_config::load();
        let optiscaler =
            optiscaler_features(&self.profile.name).contains(&Feature::OptiScalerUpscaling);
        crate::heroic_launch::apply(
            &self.profile.name,
            |target| self.heroic_wanted(&video, optiscaler, fsr4, target),
            choice,
        )
    }

    /// What a Heroic game's settings get from Big Game Mode. Gamescope only
    /// as a Steam game gets it — Always, or Automatic with values of the
    /// game's own — and only where that Heroic can run it: its Flatpak
    /// needs Flathub's Gamescope extension, a native one `gamescope`.
    fn heroic_wanted(
        &self,
        video: &VideoConfig,
        optiscaler: bool,
        fsr4: bool,
        target: &crate::heroic_launch::Target,
    ) -> crate::heroic_launch::Wanted {
        use crate::gamescope::Mode;
        let mode = self.profile.gamescope_mode;
        let caps = if target.flatpak() {
            crate::heroic_launch::flatpak_gamescope_missing()
                .is_none()
                .then(crate::capabilities::GamescopeCaps::default)
        } else {
            crate::capabilities::gamescope_cached()
        };
        let asks = mode == Mode::Enabled || (mode == Mode::Auto && self.launch.sets_gamescope());
        let gamescope = asks
            .then(|| {
                let mut cfg = self.launch.config(&video.upscaling, mode);
                if optiscaler {
                    cfg.render_width = 0;
                    cfg.render_height = 0;
                }
                cfg
            })
            .filter(|cfg| {
                crate::gamescope::decide(
                    mode,
                    cfg,
                    caps.as_ref(),
                    crate::hardware::detect_session(),
                )
                .use_gamescope
            })
            // After the decision: the screen's size is what Gamescope shows,
            // not a reason to wrap the game.
            .map(|cfg| cfg.with_screen_output(crate::screen::primary_size()));
        let upscales = !optiscaler
            && gamescope.is_some()
            && self.launch.upscales(&video.upscaling, mode, false);
        // Heroic's Flatpak does not see the user's configuration folder.
        let vkbasalt_config = (!target.flatpak())
            .then_some(video.upscaling.vkbasalt_config_path.as_deref())
            .flatten();
        let (wine_fsr, mut env) =
            self.launch
                .heroic_env(&video.upscaling, upscales, optiscaler, vkbasalt_config);
        if fsr4 {
            // AI Graphics' upgrade for this game, over a "kept out" of its
            // launch settings: one value per name.
            env.retain(|(k, _)| !HEROIC_FSR4.iter().any(|(h, _)| h == k));
            env.extend(HEROIC_FSR4.map(|(k, v)| (k.to_owned(), v.to_owned())));
        }
        if self.launch.frame_limit == 0 && uncapped_for_frame_generation(&self.profile.name) {
            env.extend(UNCAPPED.map(|(k, v)| (k.to_owned(), v.to_owned())));
        }
        // MangoHud as Heroic has it: its own switch for Forced, the layer's
        // variable for On.
        if self.mangohud == crate::mangohud::Mode::On {
            env.push(("MANGOHUD".to_owned(), "1".to_owned()));
        }
        let mut wanted = crate::heroic_launch::Wanted {
            gamescope: gamescope
                .as_ref()
                .map(crate::heroic_launch::Gamescope::from_config),
            wine_fsr,
            wine_fsr_off_where_on: upscales || optiscaler,
            env,
            show_mangohud: self.mangohud == crate::mangohud::Mode::Forced,
            wrapper: None,
        };
        if wanted.gamescope.is_some() && self.vkbasalt_on(video) {
            wanted.keep_vkbasalt_in_the_game();
        }
        wanted
    }
}

/// Write the game whose process is `process` into its settings in Heroic,
/// from what is saved for it now.
///
/// # Errors
/// As [`GameOptimization::apply_heroic`].
pub fn apply_heroic(process: &str) -> Result<crate::heroic_launch::Applied> {
    GameOptimization::for_process(process).apply_heroic()
}

/// Proton's FSR 4 upgrade (AI Graphics' Native action) on or off for the
/// Heroic game whose process is `process`, written into its settings in
/// Heroic. The choice is kept only when it was written.
///
/// # Errors
/// Returns an error when the game's settings or Heroic's cannot be read
/// or written.
pub fn set_heroic_fsr4_upgrade(process: &str, on: bool) -> Result<crate::heroic_launch::Applied> {
    GameOptimization::for_process(process).apply_heroic_with(on, |s| s.heroic_fsr4_upgrade = on)
}

/// `MangoHud` for the Heroic game whose process is `process`, written into
/// its settings in Heroic. The choice is kept only when it was written.
///
/// # Errors
/// As [`set_heroic_fsr4_upgrade`].
pub(crate) fn set_heroic_mangohud(
    process: &str,
    mode: crate::mangohud::Mode,
) -> Result<crate::heroic_launch::Applied> {
    let mut game = GameOptimization::for_process(process);
    game.mangohud = mode;
    let fsr4 = crate::game_settings::load(process)?.heroic_fsr4_upgrade;
    game.apply_heroic_with(fsr4, |s| s.mangohud = mode)
}

/// Bring every Heroic game that has settings from Big Game Mode, or launch
/// settings of its own, in line with Tuning, as
/// [`refresh_steam_gamescope`] does for Steam games. Each result says what
/// happened for that game.
#[must_use]
pub fn refresh_heroic() -> Vec<(String, anyhow::Result<crate::heroic_launch::Applied>)> {
    let mut heroic_games: Option<std::collections::HashSet<String>> = None;
    let mut out = Vec::new();
    for name in crate::game_settings::names() {
        let Ok(settings) = crate::game_settings::load(&name) else {
            continue;
        };
        if settings.heroic.is_empty() {
            if settings.launch.is_empty()
                && !settings.heroic_fsr4_upgrade
                && !uncapped_for_frame_generation(&name)
            {
                continue;
            }
            let heroic = heroic_games.get_or_insert_with(|| {
                crate::games::detect_all()
                    .into_iter()
                    .filter(|g| {
                        matches!(g.launcher, Some(crate::games::LauncherRef::Heroic { .. }))
                    })
                    .map(|g| g.profile_key().to_owned())
                    .collect()
            });
            if !heroic.contains(&name) {
                continue;
            }
        }
        out.push((name.clone(), apply_heroic(&name)));
    }
    out
}

/// Whether the general frame-generation switch is on.
#[must_use]
pub fn lsfg_general_on(video: &VideoConfig) -> bool {
    video.frame_gen.enabled && video.frame_gen.backend == FrameGenBackend::LsfgVk
}

/// What lifts the Turbo preset's frame cap from one game, as `(name,
/// value)`. DXVK reads its options only from `DXVK_CONFIG` now (2.7:
/// `dxvk.maxFrameRate`, else `dxgi.`/`d3d9.maxFrameRate`), so the game gets
/// one of its own that caps nothing in place of the session's; DXVK before
/// 2.3 reads `DXVK_FRAME_RATE`, VKD3D-Proton `VKD3D_FRAME_RATE`, and `0` is
/// no limit for both.
pub const UNCAPPED: [(&str, &str); 3] = [
    ("DXVK_CONFIG", "dxvk.maxFrameRate=0"),
    ("DXVK_FRAME_RATE", "0"),
    ("VKD3D_FRAME_RATE", "0"),
];

/// Whether the game whose process is `process` is left out of the Turbo
/// preset's frame cap: `OptiScaler`'s frame generation runs above the
/// limiter, so under a cap the game would render about half of it (Shadow
/// of the Tomb Raider under 60: 30.0). lsfg-vk sits under the limiter and
/// keeps the cap: it shows the cap multiplied.
#[must_use]
pub fn uncapped_for_frame_generation(process: &str) -> bool {
    crate::turbo_preset::active().caps() && capped_frames(process) == Some(CappedFrames::Shown)
}

/// Which frames a Turbo preset's frame cap holds in a game that generates
/// frames: that depends on the frame generator, not on the cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CappedFrames {
    /// The frames the game renders. lsfg-vk is a Vulkan layer under DXVK,
    /// VKD3D-Proton and `MangoHud`'s limiter, so it generates after the cap:
    /// the game shows `multiplier` times the cap.
    Rendered {
        /// lsfg-vk's multiplier for the game.
        multiplier: u32,
    },
    /// The frames shown, generated ones included. `OptiScaler`'s generation
    /// runs inside the game, above the cap: the game renders about half of
    /// it (Shadow of the Tomb Raider under 60: 30.0 rendered).
    Shown,
}

/// [`CappedFrames`] for the game whose process is `process`; `None` for a
/// game that generates no frames. `OptiScaler`'s generation switches
/// lsfg-vk off for the game, so it is the one that counts.
#[must_use]
pub fn capped_frames(process: &str) -> Option<CappedFrames> {
    if optiscaler_features(process).contains(&Feature::OptiScalerFrameGen) {
        return Some(CappedFrames::Shown);
    }
    let multiplier = crate::fg::read_profile_any(process).0;
    (multiplier > 1 && lsfg_general_on(&crate::video_config::load()))
        .then_some(CappedFrames::Rendered { multiplier })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn general(sched: &str, mode: &str, vcache: &str) -> FalcondConfig {
        FalcondConfig {
            scx_sched: sched.into(),
            scx_sched_props: mode.into(),
            vcache_mode: vcache.into(),
            ..FalcondConfig::default()
        }
    }

    fn profile(sched: &str, mode: &str, vcache: &str) -> GameProfile {
        GameProfile {
            name: "game.exe".into(),
            scx_sched: sched.into(),
            scx_sched_props: mode.into(),
            vcache_mode: vcache.into(),
            ..GameProfile::default()
        }
    }

    fn file(stem: &str) -> ProfileFile {
        ProfileFile {
            stem: stem.into(),
            text: String::new(),
        }
    }

    #[test]
    fn each_changed_part_is_a_difference() {
        type Change = fn(&mut GameOptimization);
        let opened = GameOptimization::new("game.exe");
        let mut saved = opened.clone();
        saved.opened = Some(Opened {
            file: file("game.exe"),
            process: "game.exe".into(),
            users: true,
        });
        saved.saved_launch = None;
        assert!(
            !saved.differs_from(&opened),
            "only what is known of its file"
        );
        let changes: [(&str, Change); 5] = [
            ("name", |g| g.profile.name = "other.exe".into()),
            ("switch", |g| g.profile.idle_inhibit = true),
            ("launch", |g| g.launch.vkbasalt = Some(true)),
            ("frames", |g| g.frame_generation.multiplier = 2),
            ("overlay", |g| g.mangohud = crate::mangohud::Mode::Forced),
        ];
        for (part, change) in changes {
            let mut edited = opened.clone();
            change(&mut edited);
            assert!(edited.differs_from(&opened), "{part}");
        }
    }

    #[test]
    fn a_profiles_none_keeps_the_general_scheduler_as_falcond_does() {
        let g = general("lavd", "gaming", "none");
        let e = effective_scheduler(Some(&profile("none", "default", "none")), &g);
        assert_eq!((e.value.as_str(), e.mode.as_str()), ("lavd", "gaming"));
        assert_eq!(e.source, Source::General);
        // The legacy empty value the wizard used to write reads the same.
        let e = effective_scheduler(Some(&profile("", "", "none")), &g);
        assert_eq!(e.source, Source::General);
    }

    #[test]
    fn a_profile_that_names_a_scheduler_wins() {
        let g = general("lavd", "gaming", "none");
        let e = effective_scheduler(Some(&profile("bpfland", "latency", "none")), &g);
        assert_eq!((e.value.as_str(), e.source), ("bpfland", Source::Game));
        assert_eq!(e.mode, "latency");
    }

    #[test]
    fn with_nothing_named_the_kernel_decides() {
        let g = general("none", "default", "none");
        let e = effective_scheduler(Some(&profile("none", "default", "none")), &g);
        assert_eq!((e.value.as_str(), e.source), ("none", Source::System));
        assert_eq!(effective_scheduler(None, &g).source, Source::System);
        assert_eq!(effective_vcache(None, &g).source, Source::System);
    }

    #[test]
    fn vcache_follows_the_same_rule() {
        let g = general("none", "default", "cache");
        let inherit = effective_vcache(Some(&profile("none", "default", "none")), &g);
        assert_eq!(
            (inherit.value.as_str(), inherit.source),
            ("cache", Source::General)
        );
        let own = effective_vcache(Some(&profile("none", "default", "freq")), &g);
        assert_eq!((own.value.as_str(), own.source), ("freq", Source::Game));
    }

    #[test]
    fn performance_mode_off_in_general_blocks_every_profile() {
        let mut g = FalcondConfig::default();
        let p = GameProfile::default();
        assert_eq!(performance(&p, &g), Performance::On);
        g.enable_performance_mode = false;
        assert_eq!(performance(&p, &g), Performance::BlockedByGeneral);
        let off = GameProfile {
            performance_mode: false,
            ..GameProfile::default()
        };
        assert_eq!(performance(&off, &g), Performance::Off);
    }

    #[test]
    fn the_required_pairs_are_conflicts_in_both_directions() {
        use Feature as F;
        for (a, b) in [
            (F::WineFsr, F::GamescopeUpscaling),
            (F::WineFsr, F::OptiScalerUpscaling),
            (F::GamescopeUpscaling, F::OptiScalerUpscaling),
            (F::LsfgVk, F::OptiScalerFrameGen),
        ] {
            assert!(conflict(a, b).is_some(), "{a:?} + {b:?}");
            assert!(conflict(b, a).is_some(), "{b:?} + {a:?}");
            assert!(!conflict(a, b).unwrap().why.is_empty());
        }
    }

    #[test]
    fn different_jobs_are_not_conflicts() {
        use Feature as F;
        assert!(conflict(F::OptiScalerUpscaling, F::LsfgVk).is_none());
        assert!(conflict(F::WineFsr, F::LsfgVk).is_none());
        assert!(conflict(F::OptiScalerUpscaling, F::OptiScalerFrameGen).is_none());
        assert!(conflict(F::WineFsr, F::WineFsr).is_none());
    }

    #[test]
    fn an_old_file_with_both_upscalers_is_named_and_can_be_fixed() {
        let mut v = VideoConfig::default();
        v.upscaling.wine_fsr_enabled = true;
        v.upscaling.gamescope_enabled = true;
        v.upscaling.base_width = 1280;
        v.upscaling.base_height = 720;
        let found = general_conflicts(&v);
        assert_eq!(found.len(), 1);
        turn_off_general(&mut v, Feature::GamescopeUpscaling);
        assert!(general_conflicts(&v).is_empty());
        assert!(v.upscaling.gamescope_enabled, "Gamescope itself stays on");
        assert!(v.upscaling.wine_fsr_enabled);

        v.upscaling.base_width = 1280;
        v.upscaling.base_height = 720;
        turn_off_general(&mut v, Feature::WineFsr);
        assert!(general_conflicts(&v).is_empty());
        assert!(!v.upscaling.wine_fsr_enabled);
    }

    #[test]
    fn gamescope_without_a_render_size_does_not_upscale() {
        let mut u = UpscalingSettings {
            gamescope_enabled: true,
            ..UpscalingSettings::default()
        };
        assert!(!gamescope_upscales(&u));
        u.base_width = 1280;
        u.base_height = 720;
        assert!(gamescope_upscales(&u));
        u.gamescope_enabled = false;
        assert!(!gamescope_upscales(&u));
    }

    #[test]
    fn an_older_profiles_gamescope_table_becomes_the_games_own_values() {
        let mut g = GameOptimization::from_profile(GameProfile {
            name: "x".into(),
            gamescope: Some(crate::gamescope::Config {
                render_width: 1280,
                render_height: 720,
                ..crate::gamescope::Config::default()
            }),
            ..GameProfile::default()
        });
        g.launch.vkbasalt = Some(true);
        g.take_legacy_gamescope();
        assert_eq!(g.launch.render, Some((1280, 720)));
        assert_eq!(g.launch.vkbasalt, Some(true), "its other values stay");
        assert!(g.profile.gamescope.is_none(), "one place for them");
        // A game that already has its own values keeps them.
        let mut g = GameOptimization::from_profile(GameProfile {
            name: "x".into(),
            gamescope: Some(crate::gamescope::Config::default()),
            ..GameProfile::default()
        });
        g.launch.render = Some((1920, 1080));
        g.take_legacy_gamescope();
        assert_eq!(g.launch.render, Some((1920, 1080)));
    }

    #[test]
    fn choices_cover_what_falcond_accepts() {
        let ids = |c: &[Choice]| c.iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(
            ids(SCHEDULER_MODES),
            ["default", "gaming", "power", "latency", "server"]
        );
        assert_eq!(ids(VCACHE_MODES), ["none", "cache", "freq"]);
        assert_eq!(ids(PROFILE_SETS), ["none", "handheld", "htpc"]);
        for c in SCHEDULER_MODES
            .iter()
            .chain(VCACHE_MODES)
            .chain(PROFILE_SETS)
        {
            assert!(!c.label.is_empty() && !c.help.is_empty(), "{}", c.id);
        }
        assert_eq!(find(VCACHE_MODES, "freq").map(|c| c.id), Some("freq"));
    }

    #[test]
    fn a_new_games_settings_are_the_same_whichever_page_starts_them() {
        let a = GameOptimization::new("SOTTR.exe");
        let b = GameOptimization::new("SOTTR.exe");
        assert_eq!(a, b);
        assert_eq!(a.profile.scx_sched, "none", "never the empty value");
        assert_eq!(a.profile.scx_sched_props, "default");
        assert_eq!(a.profile.fg_multiplier, 1);
        assert!(a.profile.fg_dll_path.is_none());
        assert!(!a.frame_generation.on());
    }

    #[test]
    fn saving_a_profile_leaves_lsfg_vks_entry_alone_unless_it_changed() {
        // As loaded with a user's entry at x2: changing the scheduler alone
        // must not write lsfg-vk's file (with the general switch off that
        // would set the entry aside).
        let mut g = GameOptimization::new("Game.exe");
        g.frame_generation.multiplier = 2;
        g.saved_frame_generation = g.frame_generation;
        g.profile.scx_sched = "scx_lavd".into();
        assert!(!g.frame_generation_changed());
        g.frame_generation.flow_scale = 50;
        assert!(g.frame_generation_changed());
    }

    #[test]
    fn an_import_without_frames_leaves_lsfg_vk() {
        let mut profile = GameProfile {
            name: "bgm-test-no-such-game.exe".into(),
            scx_sched: String::new(),
            ..GameProfile::default()
        };
        let g = GameOptimization::imported(profile.clone(), false);
        assert!(!g.frame_generation_changed());
        assert_eq!(g.profile.scx_sched, "none", "falcond takes no empty value");
        profile.fg_multiplier = 2;
        assert!(!GameOptimization::imported(profile.clone(), false).frame_generation_changed());
        assert!(GameOptimization::imported(profile, true).frame_generation_changed());
    }

    #[test]
    fn settings_save_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("a.toml"), "mangohud = \"forced\"\n").unwrap();
        let launch = crate::game_launch::GameLaunch {
            frame_limit: 60,
            ..crate::game_launch::GameLaunch::default()
        };
        let read = || crate::game_settings::load_from(d, "a").unwrap();
        let mangohud = read().mangohud;
        assert_ne!(mangohud, crate::mangohud::Mode::Off);
        assert!(
            save_settings(d, "a", Some(launch), None, &[])
                .unwrap()
                .is_none()
        );
        assert_eq!((read().launch, read().mangohud), (launch, mangohud));
        // Unchanged on the page: what another page wrote since stays.
        save_settings(d, "a", None, None, &[]).unwrap();
        assert_eq!(read().launch, launch);
        std::fs::write(d.join("a.toml"), "damaged").unwrap();
        let aside = save_settings(d, "a", None, None, &[]).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(aside).unwrap(), "damaged");
    }

    #[test]
    fn a_typed_name_takes_the_launchers_case() {
        let spelled = |name, games: &[&str]| launchers_spelling(name, games.iter().copied());
        assert_eq!(
            spelled("game.EXE", &["Game.exe"]).as_deref(),
            Some("Game.exe")
        );
        assert_eq!(spelled("Game.exe", &["game.exe", "Game.exe"]), None);
        assert_eq!(spelled("other.exe", &["Game.exe"]), None);
    }

    #[test]
    fn a_renamed_game_keeps_its_other_choices() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let had = crate::game_settings::GameSettings {
            ai_graphics: AiGraphicsConfig {
                skipped_update: Some("0.9".into()),
                ..AiGraphicsConfig::default()
            },
            heroic_fsr4_upgrade: true,
            ..crate::game_settings::GameSettings::default()
        };
        // Of two names it went through, the last one's choices.
        let first = crate::game_settings::GameSettings {
            ai_graphics: AiGraphicsConfig {
                skipped_update: Some("0.8".into()),
                ..AiGraphicsConfig::default()
            },
            ..crate::game_settings::GameSettings::default()
        };
        save_settings(d, "new.exe", None, None, &[first, had.clone()]).unwrap();
        let read = crate::game_settings::load_from(d, "new.exe").unwrap();
        assert_eq!(read.ai_graphics, had.ai_graphics);
        assert!(read.heroic_fsr4_upgrade);
        // Choices the new name has already are its own.
        let own = AiGraphicsConfig {
            skipped_update: Some("1.0".into()),
            ..AiGraphicsConfig::default()
        };
        save_settings(d, "own.exe", None, Some(own.clone()), &[]).unwrap();
        save_settings(d, "own.exe", None, None, &[had]).unwrap();
        let read = crate::game_settings::load_from(d, "own.exe").unwrap();
        assert_eq!(read.ai_graphics, own);
    }

    /// Runs `body` in a run of this test alone, with a home of its own where
    /// Steam has the game 7, its program `New.exe`, with `options`, and no
    /// falcond. Not while a Steam runs: nothing is written then.
    fn with_a_steam_game(test: &str, options: &str, body: impl FnOnce(&Path)) {
        if crate::steam::is_running() {
            return;
        }
        if std::env::var_os("BIGAME_TEST_HOME").is_some() {
            return body(&crate::paths::home_dir());
        }
        let home = tempfile::tempdir().unwrap();
        let steam = home.path().join(".local/share/Steam");
        let write = |file: &str, bytes: &[u8]| {
            let file = steam.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, bytes).unwrap();
        };
        write(
            "steamapps/appmanifest_7.acf",
            br#""AppState" { "appid" "7" "name" "Game" "StateFlags" "4" "installdir" "Game" }"#,
        );
        write("steamapps/common/Game/New.exe", &vec![0; 4 << 20]);
        write(
            "userdata/5/config/localconfig.vdf",
            format!(
                "\"UserLocalConfigStore\"\n{{\n\t\"Software\"\n\t{{\n\t\t\"Valve\"\n\t\t{{\n\t\t\t\"Steam\"\n\t\t\t{{\n\t\t\t\t\"apps\"\n\t\t\t\t{{\n\t\t\t\t\t\"7\"\n\t\t\t\t\t{{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"{options}\"\n\t\t\t\t\t}}\n\t\t\t\t}}\n\t\t\t}}\n\t\t}}\n\t}}\n}}\n"
            )
            .as_bytes(),
        );
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("optimization::tests::{test}")])
            .env_clear()
            .env("BIGAME_TEST_HOME", "1")
            .env("HOME", home.path())
            .env("PATH", "")
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stdout)
        );
    }

    fn options_of_the_game(home: &Path) -> String {
        let user = &crate::steam::users(home)[0];
        crate::steam::launch_options(&user.config, "7").unwrap_or_default()
    }

    /// What an older run wrote for the game when its program was `Old.exe`.
    fn write_as_old_exe(home: &Path) {
        let account = crate::steam::users(home)[0].config.display().to_string();
        let state = home.join(".local/state/bigame-mode");
        let record = |file: &str, word: &str| {
            let file = state.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let text = format!("[\"Old.exe\".\"{account}\"]\n7 = \"{word}\"\n");
            std::fs::write(file, text).unwrap();
        };
        record("steam/env-added.toml", "DXVK_FRAME_RATE=60");
        record("mangohud/steam-added.toml", "MANGOHUD=1");
        crate::game_settings::change("Old.exe", |settings| {
            settings.mangohud = crate::mangohud::Mode::On;
            settings.launch.frame_limit = 60;
            settings.steam_env = Some("DXVK_FRAME_RATE=60".into());
            settings.steam_gamescope = Some("gamescope -f --".into());
            settings.steam_fsr4_upgrade = Some(vec![crate::graphics::fsr4_upgrade::Added {
                account,
                app: None,
                command: false,
            }]);
        })
        .unwrap();
    }

    const WRITTEN_AS_OLD: &str =
        "MANGOHUD=1 DXVK_FRAME_RATE=60 FSR4_UPGRADE=1 MINE=1 gamescope -f -- %command% -skip";

    #[test]
    fn a_renamed_programs_options_come_out() {
        with_a_steam_game(
            "a_renamed_programs_options_come_out",
            WRITTEN_AS_OLD,
            |home| {
                write_as_old_exe(home);
                let had = crate::game_settings::load("Old.exe").unwrap();
                let moved = move_in_launchers("Old.exe", &had, "New.exe");
                assert!(moved.complete(), "{moved:?}");
                assert_eq!(
                    options_of_the_game(home),
                    "FSR4_UPGRADE=1 MINE=1 %command% -skip"
                );
                let new = crate::game_settings::load("New.exe").unwrap();
                assert!(new.steam_fsr4_upgrade.is_some_and(|added| added.len() == 1));
                // The record came along, so what the old name wrote still
                // comes out with the new one's profile.
                let left = crate::game_settings::load("Old.exe").unwrap();
                assert!(left.steam_fsr4_upgrade.unwrap_or_default().is_empty());
                assert!(crate::profiles::delete_from_launchers("New.exe").complete());
                assert_eq!(options_of_the_game(home), "MINE=1 %command% -skip");
            },
        );
    }

    #[test]
    fn an_fsr4_upgrade_not_handed_over_is_owed() {
        with_a_steam_game(
            "an_fsr4_upgrade_not_handed_over_is_owed",
            WRITTEN_AS_OLD,
            |home| {
                let fails = |home: &Path| {
                    write_as_old_exe(home);
                    let had = crate::game_settings::load("Old.exe").unwrap();
                    let settings = crate::game_settings::path("New.exe").unwrap();
                    std::fs::create_dir_all(&settings).unwrap();
                    let moved = move_in_launchers("Old.exe", &had, "New.exe");
                    assert!(moved.settings.is_some() && !moved.complete(), "{moved:?}");
                    assert!(options_of_the_game(home).contains("FSR4_UPGRADE=1"));
                    std::fs::remove_dir(&settings).unwrap();
                    crate::game_settings::load("Old.exe").unwrap()
                };
                // Saved again: handed over, and no longer owed.
                let had = fails(home);
                assert!(had.steam_owed_off.fsr4);
                assert!(move_in_launchers("Old.exe", &had, "New.exe").complete());
                assert!(crate::graphics::fsr4_upgrade::sync_deleted().is_empty());
                let kept = "FSR4_UPGRADE=1 MINE=1 %command% -skip";
                assert_eq!(options_of_the_game(home), kept);
                // Not saved again: it does not stay in Steam for good.
                std::fs::remove_file(crate::game_settings::path("New.exe").unwrap()).unwrap();
                fails(home);
                assert_eq!(crate::graphics::fsr4_upgrade::sync_deleted().len(), 1);
                assert_eq!(options_of_the_game(home), "MINE=1 %command% -skip");
            },
        );
    }

    #[test]
    fn an_owed_fsr4_upgrade_knows_its_game() {
        with_a_steam_game(
            "an_owed_fsr4_upgrade_knows_its_game",
            WRITTEN_AS_OLD,
            |home| {
                use std::os::unix::fs::PermissionsExt as _;
                write_as_old_exe(home);
                let had = crate::game_settings::load("Old.exe").unwrap();
                // Read as empty, and not written.
                let shut = home.join("shut");
                std::fs::create_dir(&shut).unwrap();
                std::fs::write(shut.join("New.toml"), "").unwrap();
                let settings = crate::game_settings::path("New.exe").unwrap();
                std::os::unix::fs::symlink(shut.join("New.toml"), settings).unwrap();
                let mode = |mode| std::fs::Permissions::from_mode(mode);
                std::fs::set_permissions(&shut, mode(0o555)).unwrap();
                let moved = move_in_launchers("Old.exe", &had, "New.exe");
                std::fs::set_permissions(&shut, mode(0o755)).unwrap();
                assert!(moved.settings.is_some(), "{moved:?}");
                let kept = "FSR4_UPGRADE=1 MINE=1 %command% -skip";
                assert_eq!(options_of_the_game(home), kept);
                assert_eq!(crate::graphics::fsr4_upgrade::sync_deleted().len(), 1);
                assert_eq!(options_of_the_game(home), "MINE=1 %command% -skip");
            },
        );
    }

    #[test]
    fn an_fsr4_upgrade_stays_with_its_record() {
        with_a_steam_game(
            "an_fsr4_upgrade_stays_with_its_record",
            WRITTEN_AS_OLD,
            |home| {
                write_as_old_exe(home);
                crate::profiles::remove_from_launchers("Old.exe", true);
                let kept = "FSR4_UPGRADE=1 MINE=1 %command% -skip";
                assert_eq!(options_of_the_game(home), kept);
                let had = crate::game_settings::load("Old.exe").unwrap();
                assert!(had.steam_fsr4_upgrade.is_some_and(|added| added.len() == 1));
            },
        );
    }

    #[test]
    fn mangohud_refused_leaves_the_launchers_as_they_were() {
        use crate::mangohud::Mode;
        with_a_steam_game(
            "mangohud_refused_leaves_the_launchers_as_they_were",
            "MINE=1 %command%",
            |home| {
                let exe = home.join("one/New.exe");
                let games = home.join(".config/lutris/games");
                std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
                std::fs::create_dir_all(&games).unwrap();
                std::fs::write(&exe, "one").unwrap();
                let file = games.join("one-1700000000.yml");
                let read = || std::fs::read_to_string(&file).unwrap();
                let saved = || crate::game_settings::load("New.exe").unwrap().mangohud;
                let had = format!("game:\n  exe: {}\nname: one\n", exe.display());
                std::fs::write(&file, &had).unwrap();
                let state = home.join(".local/state/bigame-mode");
                let before = state.join("mangohud/lutris-before.toml");
                // Steam's turn comes after Lutris's, and is refused.
                let account = crate::steam::users(home)[0].config.clone();
                let account = account.parent().unwrap();
                let lock = |dir: &Path, on: bool| {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = std::fs::Permissions::from_mode(if on { 0o555 } else { 0o755 });
                    std::fs::set_permissions(dir, mode).unwrap();
                };
                lock(account, true);
                crate::mangohud::apply("New.exe", Mode::On).unwrap_err();
                lock(account, false);
                assert_eq!((read(), saved()), (had, Mode::Off));
                assert!(!before.exists());
                assert_eq!(options_of_the_game(home), "MINE=1 %command%");

                // Switched off in Lutris since: a refused Off leaves that.
                crate::mangohud::apply("New.exe", Mode::On).unwrap();
                let theirs = read().replace("mangohud: true", "mangohud: false");
                std::fs::write(&file, &theirs).unwrap();
                let recorded = std::fs::read_to_string(&before).unwrap();
                lock(account, true);
                crate::mangohud::apply("New.exe", Mode::Off).unwrap_err();
                lock(account, false);
                assert_eq!((read(), saved()), (theirs, Mode::On));
                assert_eq!(std::fs::read_to_string(&before).unwrap(), recorded);

                // Refused by Lutris's own record, after its file was written.
                let ours = read().replace("mangohud: false", "mangohud: true");
                std::fs::write(&file, &ours).unwrap();
                lock(before.parent().unwrap(), true);
                crate::mangohud::apply("New.exe", Mode::Off).unwrap_err();
                lock(before.parent().unwrap(), false);
                assert_eq!((read(), saved()), (ours, Mode::On));
            },
        );
    }

    #[test]
    fn mangohud_reaches_every_launcher_of_the_game() {
        use crate::mangohud::{Applied, Mode};
        with_a_steam_game(
            "mangohud_reaches_every_launcher_of_the_game",
            "MINE=1 %command%",
            |home| {
                let games = home.join(".config/lutris/games");
                std::fs::create_dir_all(&games).unwrap();
                let entries: Vec<_> = ["one", "two"]
                    .map(|slug| {
                        let exe = home.join(slug).join("New.exe");
                        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
                        std::fs::write(&exe, slug).unwrap();
                        let file = games.join(format!("{slug}-1700000000.yml"));
                        let text = format!("game:\n  exe: {}\nname: {slug}\n", exe.display());
                        std::fs::write(&file, &text).unwrap();
                        (file, text)
                    })
                    .into();
                let applied = crate::mangohud::apply("New.exe", Mode::On).unwrap();
                assert!(
                    matches!(applied, Applied::SteamLaunchOptions(_)),
                    "{applied:?}"
                );
                assert!(options_of_the_game(home).contains("MANGOHUD=1"));
                for (file, _) in &entries {
                    let text = std::fs::read_to_string(file).unwrap();
                    assert!(text.contains("mangohud: true"), "{text}");
                }
                crate::mangohud::apply("New.exe", Mode::Off).unwrap();
                assert_eq!(options_of_the_game(home), "MINE=1 %command%");
                for (file, _) in &entries {
                    let text = std::fs::read_to_string(file).unwrap();
                    assert!(!text.contains("mangohud: true"), "{text}");
                }
                let kept = crate::game_settings::load("New.exe").unwrap();
                assert_eq!(kept.mangohud, Mode::Off);
            },
        );
    }

    #[test]
    fn typed_mangohud_outlives_the_choice() {
        use crate::mangohud::Mode;
        with_a_steam_game(
            "typed_mangohud_outlives_the_choice",
            "MANGOHUD=1 %command%",
            |home| {
                let games = home.join(".config/lutris/games");
                std::fs::create_dir_all(&games).unwrap();
                let entry = |slug: &str, system: &str| {
                    let exe = home.join(slug).join("New.exe");
                    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
                    std::fs::write(&exe, slug).unwrap();
                    let file = games.join(format!("{slug}-1700000000.yml"));
                    let text = format!("game:\n  exe: {}\nname: {slug}\n{system}", exe.display());
                    std::fs::write(&file, &text).unwrap();
                    (file, text)
                };
                let read = |file: &Path| std::fs::read_to_string(file).unwrap();
                // On chosen before Lutris had the game, where it was then set.
                let (zero, set) = entry("zero", "system:\n  mangohud: true\n");
                crate::game_settings::change("New.exe", |s| s.mangohud = Mode::On).unwrap();
                crate::mangohud::apply("New.exe", Mode::Off).unwrap();
                assert_eq!(read(&zero), set);
                assert_eq!(options_of_the_game(home), "MANGOHUD=1 %command%");
                let (one, had) = entry("one", "");

                crate::mangohud::apply("New.exe", Mode::On).unwrap();
                // Installed since, with the user's own choice in Lutris.
                let (two, theirs) = entry("two", "system:\n  mangohud: true\n");
                crate::mangohud::apply("New.exe", Mode::Off).unwrap();
                assert_eq!((read(&one), read(&two)), (had.clone(), theirs));

                // One entry that is refused leaves the other as it was.
                let (three, by_hand) = entry("three", "system: {gamemode: true}\n");
                crate::mangohud::apply("New.exe", Mode::On).unwrap_err();
                assert_eq!((read(&one), read(&three)), (had, by_hand));
                assert_eq!(options_of_the_game(home), "MANGOHUD=1 %command%");
                let kept = crate::game_settings::load("New.exe").unwrap();
                assert_eq!(kept.mangohud, Mode::Off);

                // On, chosen when no word went into Steam: the one there is
                // the user's, beside the wrapper.
                std::fs::write(&three, read(&one)).unwrap();
                let record = home.join(".local/state/bigame-mode/mangohud/steam-added.toml");
                std::fs::remove_file(record).unwrap();
                crate::game_settings::change("New.exe", |s| s.mangohud = Mode::On).unwrap();
                crate::mangohud::apply("New.exe", Mode::Forced).unwrap();
                assert_eq!(options_of_the_game(home), "MANGOHUD=1 mangohud %command%");
            },
        );
    }

    #[test]
    fn another_profiles_options_stay() {
        with_a_steam_game("another_profiles_options_stay", WRITTEN_AS_OLD, |home| {
            write_as_old_exe(home);
            crate::game_settings::change("New.exe", |settings| {
                settings.steam_env = Some("DXVK_FRAME_RATE=60".into());
            })
            .unwrap();
            crate::profiles::remove_from_launchers("Old.exe", false);
            assert_eq!(options_of_the_game(home), WRITTEN_AS_OLD);
        });
    }

    const GAMESCOPE_AND_FSR4: &str = "MANGOHUD=1 FSR4_UPGRADE=1 gamescope -f -- %command%";

    /// Records Gamescope and the FSR 4 upgrade as written for `Gone.exe`, a
    /// program no game has now, into `app` when the record names one.
    fn record_for_gone_exe(home: &Path, app: Option<&str>) {
        let account = crate::steam::users(home)[0].config.display().to_string();
        crate::game_settings::change("Gone.exe", |settings| {
            settings.steam_gamescope = Some("gamescope -f --".into());
            settings.steam_gamescope_apps = app.iter().map(ToString::to_string).collect();
            settings.steam_fsr4_upgrade = Some(vec![crate::graphics::fsr4_upgrade::Added {
                account,
                app: app.map(str::to_owned),
                command: false,
            }]);
        })
        .unwrap();
    }

    #[test]
    fn a_gone_programs_options_come_out() {
        with_a_steam_game(
            "a_gone_programs_options_come_out",
            GAMESCOPE_AND_FSR4,
            |home| {
                record_for_gone_exe(home, Some("7"));
                let deleted = crate::profiles::delete_from_launchers("Gone.exe");
                assert!(deleted.complete(), "{deleted:?}");
                assert_eq!(options_of_the_game(home), "MANGOHUD=1 %command%");
            },
        );
    }

    #[test]
    fn typed_options_outlive_another_games_profile() {
        with_a_steam_game(
            "typed_options_outlive_another_games_profile",
            GAMESCOPE_AND_FSR4,
            |home| {
                record_for_gone_exe(home, None);
                crate::game_settings::change("Gone.exe", |settings| {
                    settings.mangohud = crate::mangohud::Mode::On;
                })
                .unwrap();
                let deleted = crate::profiles::delete_from_launchers("Gone.exe");
                assert_eq!(options_of_the_game(home), GAMESCOPE_AND_FSR4);
                assert_eq!(deleted.errors().len(), 1, "{deleted:?}");
            },
        );
    }

    #[test]
    fn an_owed_fsr4_upgrade_comes_out() {
        with_a_steam_game(
            "an_owed_fsr4_upgrade_comes_out",
            GAMESCOPE_AND_FSR4,
            |home| {
                record_for_gone_exe(home, Some("7"));
                assert!(crate::graphics::fsr4_upgrade::sync_deleted().is_empty());
                crate::game_settings::change("Gone.exe", |s| s.steam_owed_off.fsr4 = true).unwrap();
                assert_eq!(crate::graphics::fsr4_upgrade::sync_deleted().len(), 1);
                assert_eq!(
                    options_of_the_game(home),
                    "MANGOHUD=1 gamescope -f -- %command%"
                );
                assert!(crate::graphics::fsr4_upgrade::sync_deleted().is_empty());
            },
        );
    }

    #[test]
    fn an_owed_fsr4_upgrade_leaves_a_renamed_game() {
        with_a_steam_game(
            "an_owed_fsr4_upgrade_leaves_a_renamed_game",
            GAMESCOPE_AND_FSR4,
            |home| {
                let sync = crate::graphics::fsr4_upgrade::sync_deleted;
                record_for_gone_exe(home, Some("7"));
                let gone = crate::game_settings::load("Gone.exe").unwrap();
                crate::game_settings::change("Gone.exe", |s| s.steam_owed_off.fsr4 = true).unwrap();
                // With an upgrade of its own, the option is that one's.
                crate::game_settings::change("New.exe", |s| {
                    s.launch.frame_limit = 60;
                    s.steam_fsr4_upgrade = gone.steam_fsr4_upgrade;
                })
                .unwrap();
                assert!(sync().is_empty());
                assert_eq!(options_of_the_game(home), GAMESCOPE_AND_FSR4);
                crate::game_settings::change("New.exe", |s| s.steam_fsr4_upgrade = None).unwrap();
                assert_eq!(sync().len(), 1);
                assert_eq!(
                    options_of_the_game(home),
                    "MANGOHUD=1 gamescope -f -- %command%"
                );
            },
        );
    }

    #[test]
    fn another_game_does_not_get_the_fsr4_upgrade() {
        with_a_steam_game(
            "another_game_does_not_get_the_fsr4_upgrade",
            "MINE=1 %command%",
            |home| {
                record_for_gone_exe(home, Some("9"));
                let had = crate::game_settings::load("Gone.exe").unwrap();
                move_in_launchers("Gone.exe", &had, "New.exe");
                assert_eq!(options_of_the_game(home), "MINE=1 %command%");
                let new = crate::game_settings::load("New.exe").unwrap();
                assert!(new.steam_fsr4_upgrade.is_none());
            },
        );
    }

    #[test]
    fn owed_launch_options_come_out() {
        with_a_steam_game(
            "owed_launch_options_come_out",
            "WINE_FULLSCREEN_FSR=0 MINE=1 %command%",
            |home| {
                let write = |is_owed| {
                    crate::game_settings::change("New.exe", |settings| {
                        settings.steam_env = Some("WINE_FULLSCREEN_FSR=0".into());
                        settings.steam_wine_fsr_off = true;
                        settings.steam_owed_off.launch = is_owed;
                    })
                    .unwrap();
                };
                write(false);
                let _ = refresh_steam_gamescope();
                assert_eq!(
                    options_of_the_game(home),
                    "WINE_FULLSCREEN_FSR=0 MINE=1 %command%"
                );
                write(true);
                let _ = refresh_steam_gamescope();
                assert_eq!(options_of_the_game(home), "MINE=1 %command%");
                assert_eq!(
                    crate::game_settings::load("New.exe").unwrap(),
                    crate::game_settings::GameSettings::default()
                );
            },
        );
    }

    #[test]
    fn owed_options_come_out_before_the_new_names_go_in() {
        with_a_steam_game(
            "owed_options_come_out_before_the_new_names_go_in",
            "DXVK_FRAME_RATE=60 MINE=1 %command%",
            |home| {
                write_as_old_exe(home);
                crate::game_settings::change("Old.exe", |s| s.steam_owed_off.launch = true)
                    .unwrap();
                crate::game_settings::change("New.exe", |s| s.launch.frame_limit = 60).unwrap();
                let _ = refresh_steam_gamescope();
                assert!(options_of_the_game(home).contains("DXVK_FRAME_RATE=60"));
                crate::profiles::remove_from_launchers("New.exe", false);
                assert_eq!(options_of_the_game(home), "MINE=1 %command%");
            },
        );
    }

    #[test]
    fn a_choice_made_again_is_not_owed() {
        with_a_steam_game(
            "a_choice_made_again_is_not_owed",
            "WINE_FULLSCREEN_FSR=0 %command%",
            |_| {
                crate::game_settings::change("New.exe", |settings| {
                    settings.steam_env = Some("WINE_FULLSCREEN_FSR=0".into());
                    settings.steam_wine_fsr_off = true;
                    settings.steam_owed_off.launch = true;
                })
                .unwrap();
                crate::steam_gamescope::apply("New.exe", steam_wanted("New.exe", Some(true)))
                    .unwrap();
                let kept = crate::game_settings::load("New.exe").unwrap();
                assert!(kept.steam_wine_fsr_off && !kept.steam_owed_off.launch);
            },
        );
    }

    #[test]
    fn a_new_profile_owes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        crate::game_settings::change_or_start_over(d, "a.exe", |settings| {
            settings.steam_owed_off.launch = true;
            settings.steam_owed_off.fsr4 = true;
        })
        .unwrap();
        save_settings(d, "a.exe", None, None, &[]).unwrap();
        assert_eq!(
            crate::game_settings::load_from(d, "a.exe").unwrap(),
            crate::game_settings::GameSettings::default()
        );
    }

    #[test]
    fn names_left_behind_are_tried_again() {
        with_a_steam_game(
            "names_left_behind_are_tried_again",
            WRITTEN_AS_OLD,
            |home| {
                write_as_old_exe(home);
                crate::game_settings::change("Older.exe", |s| s.heroic_fsr4_upgrade = true)
                    .unwrap();
                let mut game = GameOptimization::new("New.exe");
                game.left_behind = vec!["Older.exe".into(), "Old.exe".into(), "New.exe".into()];
                let report = game.save(Agreed::default()).unwrap();
                assert_eq!(report.old_launchers.len(), 2);
                assert!(game.left_behind.is_empty() && !game.is_partly_saved());
                let new = crate::game_settings::load("New.exe").unwrap();
                assert!(new.heroic_fsr4_upgrade);
                assert_eq!(
                    options_of_the_game(home),
                    "FSR4_UPGRADE=1 MINE=1 %command% -skip"
                );
            },
        );
    }

    #[test]
    fn a_typed_name_keeps_what_its_game_has() {
        with_a_steam_game("a_typed_name_keeps_what_its_game_has", "", |_| {
            crate::game_settings::change("New.exe", |settings| {
                settings.mangohud = crate::mangohud::Mode::On;
                settings.launch.frame_limit = 60;
                settings.launch.vkbasalt = Some(false);
            })
            .unwrap();
            let mut game = GameOptimization::new("");
            game.profile.name = "new.exe".into();
            game.launch.vkbasalt = Some(true);
            game.save(Agreed::default()).unwrap();
            assert_eq!(game.profile.name, "New.exe");
            for key in crate::profiles::PROTON_PROTECTIONS {
                assert_eq!(
                    game.profile.extra.get(key).map(String::as_str),
                    Some("true")
                );
            }
            let kept = crate::game_settings::load("New.exe").unwrap();
            assert_eq!(kept.mangohud, crate::mangohud::Mode::On);
            assert_eq!(game.mangohud, crate::mangohud::Mode::On);
            assert_eq!(kept.launch.frame_limit, 60);
            assert_eq!(kept.launch.vkbasalt, Some(true), "the person's own choice");
        });
    }

    #[test]
    fn a_new_process_name_is_a_rename() {
        let mut g = GameOptimization::new("Game.exe");
        assert!(g.renamed_from().is_none(), "a new one renames nothing");
        g.opened = Some(Opened {
            file: file("The Game"),
            process: "Game.exe".into(),
            users: true,
        });
        assert!(g.renamed_from().is_none());
        g.profile.name = "other.exe".into();
        assert_eq!(g.renamed_from(), Some("Game.exe"));
        g.left_behind = vec!["Older.exe".into()];
        g.keep_original();
        assert!(g.renamed_from().is_none() && g.stem().is_none());
        assert!(g.left_behind.is_empty(), "they are the other profile's");
        // One falcond ships stays as it is: the save makes the user's own.
        g.opened = Some(Opened {
            file: file("Game.exe"),
            process: "Game.exe".into(),
            users: false,
        });
        assert!(g.renamed_from().is_none() && !g.is_users());
    }

    #[test]
    fn the_empty_values_older_wizards_wrote_are_normalized() {
        let mut g = GameOptimization::from_profile(GameProfile {
            name: "x".into(),
            scx_sched: String::new(),
            scx_sched_props: String::new(),
            vcache_mode: " ".into(),
            ..GameProfile::default()
        });
        g.sync_copy();
        assert_eq!(g.profile.scx_sched, "none");
        assert_eq!(g.profile.scx_sched_props, "default");
        assert_eq!(g.profile.vcache_mode, "none");
    }
}
