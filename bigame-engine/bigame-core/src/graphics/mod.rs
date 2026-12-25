//! AI Graphics: upscaling, frame generation and the files a game needs for
//! them — detected, planned, applied, verified and undone.
//!
//! This is not a performance daemon. CPU, scheduler and power policy belong to
//! falcond (see [`crate::turbo`]); this module owns what happens *inside the
//! game*: which upscaler and frame generator it uses, and any DLL or config
//! file Big Game Mode places in its folder to get there.

pub mod backend;
pub mod config;
pub mod diagnose;
pub mod external;
pub mod fsr4_upgrade;
pub mod gamedb;
pub mod ingame;
pub mod manifest;
pub mod optiscaler;
pub mod pe;
pub mod plan;
pub mod report;
pub mod rules;
pub mod runtime;
pub mod scan;
pub mod support;
pub use crate::text;
pub mod transaction;
pub mod versions;

use std::path::{Path, PathBuf};

use anyhow::Context as _;

use crate::error::UserError;
use crate::text::N_;
pub use transaction::{Changed, Repaired};

/// Where AI Graphics keeps its manifests and backups:
/// `$XDG_STATE_HOME/bigame-mode/graphics`.
#[must_use]
pub fn state_dir() -> PathBuf {
    crate::paths::state_home().join("bigame-mode/graphics")
}

/// What the state holds for the game that runs as `process`.
enum ForProcess {
    /// Files installed. A manifest that only keeps the game's own settings
    /// placed nothing in the game, and is not this.
    Files(Box<manifest::Manifest>),
    /// A manifest that names that process and does not load (damaged, or
    /// from a newer Big Game Mode).
    Unreadable,
}

/// The record of the game that runs as `process`: by the name it was recorded
/// under, or by that of the game its Unreal Engine bootstrap starts.
fn record_for_process(state: &Path, process: &str) -> Option<ForProcess> {
    let ours = |p: Option<&str>, root: &Path| p.is_some_and(|p| goes_by(root, p, process));
    std::fs::read_dir(state).ok()?.flatten().find_map(|d| {
        let key = d.file_name().to_string_lossy().into_owned();
        match manifest::Manifest::load(state, &key) {
            Ok(Some(m)) => (m.state == manifest::State::Installed
                && !m.entries.is_empty()
                && ours(m.process.as_deref(), &m.install_root))
            .then(|| ForProcess::Files(Box::new(m))),
            Ok(None) => None,
            Err(_) => manifest::Manifest::peek(state, &key)
                .filter(|(p, root)| ours(p.as_deref(), root))
                .map(|_| ForProcess::Unreadable),
        }
    })
}

/// The process names, in lower case, of every game Big Game Mode has files
/// installed in: every manifest read once, for a whole library. A manifest
/// that does not load counts, by the process its text names: it is still a
/// game Restore has to be offered for.
#[must_use]
pub fn installed_processes(state: &Path) -> std::collections::HashSet<String> {
    let Ok(dir) = std::fs::read_dir(state) else {
        return std::collections::HashSet::new();
    };
    dir.flatten()
        .filter_map(|d| {
            let key = d.file_name().to_string_lossy().into_owned();
            match manifest::Manifest::load(state, &key) {
                Ok(m) => m
                    .filter(|m| m.state == manifest::State::Installed)
                    .and_then(|m| m.process),
                Err(_) => manifest::Manifest::peek(state, &key).and_then(|(p, _)| p),
            }
        })
        .map(|p| p.to_lowercase())
        .collect()
}

/// What a launch of `process` must turn off: with `OptiScaler` upscaling in the
/// game, Gamescope upscaling and Wine FSR would be second upscalers in series,
/// and with its frame generation on, lsfg-vk a second frame generator.
///
/// `state` holds the manifests, `settings` the per-game settings
/// ([`crate::game_settings::dir`]). The settings are read under the name the
/// manifest records, which is the name AI Graphics saved them under, whatever
/// the case of `process`. A manifest that does not load still names a game
/// with `OptiScaler` in it: its upscalers are turned off all the same.
#[must_use]
pub fn launch_disables(state: &Path, settings: &Path, process: &str) -> Vec<rules::Tech> {
    let installed = match record_for_process(state, process) {
        None => return Vec::new(),
        Some(ForProcess::Files(m)) => Some(m),
        Some(ForProcess::Unreadable) => None,
    };
    let mut off = vec![rules::Tech::GamescopeUpscaling, rules::Tech::WineFsr];
    // Frame generation is on when it was chosen, or when it was switched on
    // later from OptiScaler's overlay, which writes the ini in the game.
    let name = installed
        .as_ref()
        .and_then(|m| m.process.as_deref())
        .unwrap_or(process);
    let chosen = crate::game_settings::load_from(settings, name)
        .is_ok_and(|s| s.ai_graphics.optiscaler_frame_generation());
    if chosen || installed.as_deref().is_some_and(optiscaler_frame_gen_on) {
        off.push(rules::Tech::LsfgVk);
    }
    off
}

/// Whether the `OptiScaler.ini` in the game has frame generation on — the
/// file in the game, not what was planned: `OptiScaler`'s overlay writes its
/// changes there.
fn optiscaler_frame_gen_on(m: &manifest::Manifest) -> bool {
    m.entries
        .iter()
        .find(|e| {
            e.path
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("OptiScaler.ini"))
        })
        .and_then(|e| manifest::resolve_inside(&m.install_root, &e.path).ok())
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| optiscaler::get_ini(&t, "FrameGen", "Enabled"))
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// Every game Big Game Mode has placed files in, as targets — a game whose
/// manifest does not load included, by what its text says, so Restore is
/// still offered for it.
#[must_use]
pub fn installed() -> Vec<Target> {
    installed_in(&state_dir())
}

fn installed_in(state: &Path) -> Vec<Target> {
    let Ok(dirs) = std::fs::read_dir(state) else {
        return Vec::new();
    };
    let mut out: Vec<Target> = dirs
        .flatten()
        .filter_map(|d| {
            let key = d.file_name().to_string_lossy().into_owned();
            let (title, process, root) = if let Ok(m) = manifest::Manifest::load(state, &key) {
                let m = m?;
                (m.title, m.process?, m.install_root)
            } else {
                let (process, root) = manifest::Manifest::peek(state, &key)?;
                (None, process?, root)
            };
            Some(Target {
                name: title.unwrap_or_else(|| process.clone()),
                app_id: key.strip_prefix("steam-").map(str::to_owned),
                process,
                install_root: root,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// A game AI Graphics works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Title.
    pub name: String,
    /// The process name it runs as — the profile's key.
    pub process: String,
    /// Steam app id.
    pub app_id: Option<String>,
    /// Install folder.
    pub install_root: PathBuf,
}

impl Target {
    /// The key a new record of the game gets. The one it has may be another
    /// ([`record_key`]).
    #[must_use]
    pub fn key(&self) -> String {
        manifest::game_key(self.app_id.as_deref(), &self.process, &self.install_root)
    }
}

/// The key of `target`'s record under `state`: [`Target::key`], or the one it
/// was recorded under with no Steam id, or with one it is not known by here,
/// or before it was moved. A key with no Steam id holds the process name, which
/// can be that of an Unreal bootstrap or of the game it starts, and a hash of
/// the old folder. The record is the game's when its folder is this one, the
/// one that names either process first, or, with no Steam id, when that folder
/// is gone, it has the same title and process, and this folder holds a file
/// that was placed; of two such records neither is taken.
#[must_use]
pub fn record_key(state: &Path, target: &Target) -> String {
    let key = target.key();
    if manifest::Manifest::path(state, &key).exists() {
        return key;
    }
    let steam = key.starts_with("steam-");
    let (mut here, mut moved) = (Vec::new(), Vec::new());
    for d in std::fs::read_dir(state).into_iter().flatten().flatten() {
        let other = d.file_name().to_string_lossy().into_owned();
        let other_steam = other.starts_with("steam-");
        if steam && other_steam {
            continue;
        }
        let Ok(Some(m)) = manifest::Manifest::load(state, &other) else {
            continue;
        };
        let root = &target.install_root;
        let same_game = || {
            m.process.as_deref().is_some_and(|p| {
                goes_by(root, p, &target.process) || goes_by(root, &target.process, p)
            })
        };
        if m.is_for(root) {
            if same_game() {
                return other;
            }
            here.push(other);
            continue;
        }
        let same_title = m.title.as_ref().is_none_or(|t| *t == target.name);
        if !steam
            && !other_steam
            && same_title
            && followed(&m, root).is_some_and(|m| has_placed_file(&m))
            && same_game()
        {
            moved.push(other);
        }
    }
    // The same folder under another of the game's executables holds the same
    // files.
    match <[String; 1]>::try_from(if here.is_empty() { moved } else { here }) {
        Ok([only]) => only,
        Err(_) => key,
    }
}

/// What the state holds for one game, as checked against the game's folder.
#[derive(Debug)]
enum Record {
    /// Nothing installed.
    Nothing,
    /// Installed in the game's folder. `true` when the record followed the
    /// game to its new folder ([`followed`]) and is not saved so yet.
    Installed(Box<manifest::Manifest>, bool),
    /// Installed into another folder, which is not the game's.
    Elsewhere(PathBuf),
    /// The record does not load.
    Unreadable(anyhow::Error),
}

/// The record for `key`, checked against the game's folder `root`.
fn record_in(state: &Path, key: &str, root: &Path) -> Record {
    match manifest::Manifest::load(state, key) {
        Ok(None) => Record::Nothing,
        Err(e) => Record::Unreadable(e),
        Ok(Some(m)) if m.is_for(root) => Record::Installed(Box::new(m), false),
        // Only the game's own settings are left: they are in its prefix,
        // not in its folder.
        Ok(Some(m)) if m.settings_only() => Record::Installed(
            Box::new(manifest::Manifest {
                install_root: root.to_path_buf(),
                ..m
            }),
            true,
        ),
        Ok(Some(m)) => match followed(&m, root) {
            Some(moved) => Record::Installed(Box::new(moved), true),
            None => Record::Elsewhere(m.install_root),
        },
    }
}

/// `m` for the game's folder `root`, when the game was moved there (Steam's
/// "Move install folder"): the folder the record names is gone, and the
/// game's is there. Its paths are relative, so they are looked for in the
/// game's folder, where removal still goes by the hashes. While the folder
/// the record names is there (a copy of the game, or a record that is not
/// this game's), it is not taken: only the game's folder as its launcher
/// records it is trusted, and which copy holds Big Game Mode's files is not
/// guessed. Nor is it while the whole library is gone, unless a file that was
/// placed is in the game's folder: the library's drive may not be mounted, and
/// the files still be in the game there.
fn followed(m: &manifest::Manifest, root: &Path) -> Option<manifest::Manifest> {
    if m.install_root.exists() || !root.is_dir() {
        return None;
    }
    let moved = manifest::Manifest {
        install_root: root.to_path_buf(),
        ..m.clone()
    };
    let library_there = m.install_root.parent().is_some_and(Path::is_dir);
    (library_there || has_placed_file(&moved)).then_some(moved)
}

/// Whether a file `m` records is in its folder just as it was placed.
fn has_placed_file(m: &manifest::Manifest) -> bool {
    transaction::verify(m)
        .iter()
        .any(|(_, s)| *s == transaction::FileState::Intact)
}

/// The status a record that cannot be used reads as.
fn unusable_status(r: &Record) -> Option<runtime::Status> {
    match r {
        Record::Elsewhere(dir) => Some(runtime::Status::Moved {
            installed_in: dir.clone(),
        }),
        Record::Unreadable(e) => Some(runtime::Status::Unreadable {
            error: crate::error::describe(e),
        }),
        Record::Nothing | Record::Installed(..) => None,
    }
}

/// The manifest of what is installed in `target`, for a change to it: a
/// record that followed the game to a new folder is saved so; one for
/// another folder, or one that does not load, is refused.
fn installed_manifest(state: &Path, target: &Target) -> anyhow::Result<manifest::Manifest> {
    match record_in(state, &record_key(state, target), &target.install_root) {
        Record::Nothing => Err(UserError::with(
            N_("Big Game Mode has installed nothing in %s"),
            [&target.name],
        )
        .into()),
        Record::Unreadable(e) => Err(e),
        Record::Elsewhere(dir) => Err(UserError::with(
            N_("Big Game Mode installed into %s, which is not this game's folder (%s): the game was moved without its files, or the record is another game's. Nothing was changed"),
            [dir.display().to_string(), target.install_root.display().to_string()],
        )
        .into()),
        Record::Installed(m, false) => Ok(*m),
        Record::Installed(m, true) => {
            m.save(state)?;
            tracing::info!(target: "graphics", game = %target.process,
                root = %m.install_root.display(), "the record follows the game to its new folder");
            Ok(*m)
        }
    }
}

/// The installed game whose process is `process`, as a target — from the
/// launchers' own records (Steam libraries, Lutris, Heroic).
#[must_use]
pub fn target_for_process(process: &str) -> Option<Target> {
    crate::games::detect_all().into_iter().find_map(|g| {
        let hit = g
            .executables
            .iter()
            .any(|e| e.eq_ignore_ascii_case(process));
        match (hit, g.install_path) {
            (true, Some(root)) => Some(Target {
                name: g.name,
                process: process.to_owned(),
                app_id: g.app_id,
                install_root: root,
            }),
            _ => None,
        }
    })
}

/// Everything the AI Graphics page shows for a game.
#[derive(Debug, Clone)]
pub struct Analysis {
    /// What was found.
    pub report: report::Report,
    /// What would be done.
    pub plan: plan::Plan,
    /// What `OptiScaler` is doing now.
    pub status: runtime::Status,
    /// What the game's own graphics path is doing now.
    pub native: runtime::NativeRuntime,
    /// Where neural rendering stands.
    pub neural: external::Status,
    /// What is installed differs from what the plan would install now: a
    /// choice changed since Apply ([`pending_changes`]).
    pub pending_changes: bool,
    /// `OptiScaler`'s frame generation is on in the game's own ini — what
    /// is installed, including a change made in its overlay. `None` when
    /// Big Game Mode installed nothing.
    pub installed_frame_generation: Option<bool>,
    /// The Steam launch option `FSR4_UPGRADE=1` is set for this game.
    pub fsr4_upgrade_set: bool,
    /// Apply switched the game's upscaler on in its settings, and it has
    /// been turned off again since (in its menu): `OptiScaler` then has
    /// nothing to take over.
    pub game_setting_off: bool,
}

/// Where the user's choice stands. Selected, configured, loaded and active
/// are different things, and the page says which one it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceState {
    /// The choice needs no file and no launch option: nothing to apply.
    NothingToApply,
    /// Chosen and not applied yet: Apply does it.
    Selected,
    /// The choice needs nothing Big Game Mode installed here: Restore puts
    /// the game's own files back.
    NeedsRestore,
    /// Applied; it takes effect when the game starts.
    Configured,
    /// The game runs and loaded it, and it has not started working yet.
    Loaded,
    /// Working in the running game.
    Active,
    /// Applied, and the game shows it failed or did not load it, or files
    /// changed since: Diagnose says why.
    Failed,
    /// Not offered for this game (anti-cheat, or no way to do it).
    Blocked,
}

/// The facts [`choice_state`] reads, so the rule can be tested alone.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one analysis, read in one place"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChoiceFacts {
    blocked: bool,
    pending_changes: bool,
    installed: Option<RuntimeStage>,
    /// The plan installs files.
    needs_files: bool,
    /// The plan's only action is the FSR 4 launch option.
    launch_option_only: bool,
    launch_option_set: bool,
    /// The running game has the FSR 4 provider mapped (`None`: not running).
    provider_loaded: Option<bool>,
    /// The running game has `FSR4_UPGRADE=1` in its environment (`None`:
    /// not running, or its environment cannot be read).
    upgrade_env: Option<bool>,
}

/// The runtime status of what Big Game Mode installed, in [`ChoiceState`]'s
/// terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimeStage {
    Waiting,
    Loaded,
    Active,
    Failed,
}

fn choice_state_of(f: ChoiceFacts) -> ChoiceState {
    if f.blocked {
        return ChoiceState::Blocked;
    }
    if f.pending_changes {
        return ChoiceState::Selected;
    }
    if let Some(stage) = f.installed {
        if !f.needs_files {
            return ChoiceState::NeedsRestore;
        }
        return match stage {
            RuntimeStage::Waiting => ChoiceState::Configured,
            RuntimeStage::Loaded => ChoiceState::Loaded,
            RuntimeStage::Active => ChoiceState::Active,
            RuntimeStage::Failed => ChoiceState::Failed,
        };
    }
    if f.launch_option_only {
        // Active needs both halves the evidence table names: the variable
        // in the game's environment and the provider mapped. The provider
        // alone is not the upgrade (it has been seen running the FSR 3
        // model).
        return match (f.launch_option_set, f.provider_loaded, f.upgrade_env) {
            (false, _, _) => ChoiceState::Selected,
            (true, None, _) => ChoiceState::Configured,
            (true, Some(true), Some(true)) => ChoiceState::Active,
            (true, Some(true), None) => ChoiceState::Loaded,
            (true, Some(true), Some(false)) | (true, Some(false), _) => ChoiceState::Failed,
        };
    }
    if f.needs_files {
        ChoiceState::Selected
    } else {
        ChoiceState::NothingToApply
    }
}

/// Where the choice in `a` stands.
#[must_use]
pub fn choice_state(a: &Analysis) -> ChoiceState {
    choice_state_of(choice_facts(a))
}

/// Where what is installed stands, leaving a pending change aside: for a
/// page that knows which part of the choice changed.
#[must_use]
pub fn installed_state(a: &Analysis) -> ChoiceState {
    choice_state_of(ChoiceFacts {
        pending_changes: false,
        needs_files: true,
        ..choice_facts(a)
    })
}

fn choice_facts(a: &Analysis) -> ChoiceFacts {
    use runtime::Status as S;
    let installed = a.report.installed.as_ref().map(|_| match &a.status {
        S::NotInstalled | S::Configured | S::Starting => RuntimeStage::Waiting,
        S::Loaded { .. } => RuntimeStage::Loaded,
        S::Active { .. } => RuntimeStage::Active,
        S::FilesChanged { .. }
        | S::NotDetected
        | S::Failed { .. }
        | S::SettingsLeft
        | S::Moved { .. }
        | S::Unreadable { .. } => RuntimeStage::Failed,
    });
    ChoiceFacts {
        // A record that cannot be used stops every change until it is
        // settled: an Apply over it would take Big Game Mode's own files for
        // the game's originals.
        blocked: a.plan.standing == plan::Standing::Blocked
            || matches!(a.status, S::Moved { .. } | S::Unreadable { .. }),
        pending_changes: a.pending_changes,
        installed,
        needs_files: a.plan.optiscaler.is_some(),
        launch_option_only: a.plan.optiscaler.is_none() && a.plan.native_action.is_some(),
        launch_option_set: a.fsr4_upgrade_set,
        provider_loaded: a.native.fsr4_provider_loaded,
        upgrade_env: a.native.fsr4_upgrade_env,
    }
}

/// The running game, when it is `target` — by the name its launcher
/// records, or by the game an Unreal Engine bootstrap of that name starts
/// (The Outer Worlds: Spacer's Choice Edition runs as
/// `IndianaEpicGameStore-Win64-Shipping.exe`, not as the `.exe` Heroic
/// starts). Without the second, a running game would read as closed, and
/// its files would not be protected from a change while in use.
fn running_as(target: &Target) -> Option<crate::running::GameIdentity> {
    crate::running::detect()
        .filter(|g| goes_by(&target.install_root, &target.process, &g.process_name))
}

/// Whether the game in `root` recorded as `recorded` runs as `process`.
fn goes_by(root: &Path, recorded: &str, process: &str) -> bool {
    recorded.eq_ignore_ascii_case(process)
        || scan::runs_as(root, recorded)
            .iter()
            .any(|n| n.eq_ignore_ascii_case(process))
}

/// What else is configured that the plan has to reconcile.
fn launch_context(target: &Target, cfg: &config::AiGraphicsConfig) -> plan::Context {
    let video = crate::video_config::load();
    let cache = optiscaler::cache_dir();
    plan::Context {
        fsr4_upgrade: fsr4_upgrade::is_enabled(&target.process, target.app_id.as_deref()),
        gamescope_upscaling: video.upscaling.gamescope_enabled && video.upscaling.base_width > 0,
        wine_fsr: video.upscaling.wine_fsr_enabled,
        lsfg: crate::fg::is_active_for_game(&target.process),
        mangohud: crate::game_settings::load(&target.process)
            .is_ok_and(|settings| settings.mangohud != crate::mangohud::Mode::Off),
        heroic: target.app_id.is_none()
            && !crate::heroic_launch::targets(&target.process).is_empty(),
        // From what is known, no network: a plan is a dry run.
        optiscaler_version: versions::resolve(&cache, &cfg.version, &versions::load(&cache))
            .ok()
            .map(|r| r.version),
    }
}

/// The Proton prefix of a Steam game: `compatdata/<appid>/pfx` in the
/// library that holds its install folder (a stale prefix in another library
/// is not the one the game writes to).
#[must_use]
pub fn proton_prefix(target: &Target) -> Option<PathBuf> {
    let id = target.app_id.as_deref()?;
    let steamapps = target
        .install_root
        .ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == "steamapps"))?;
    let prefix = steamapps.join("compatdata").join(id).join("pfx");
    prefix.is_dir().then_some(prefix)
}

/// Scan, report, plan and status for `target` — reads only.
///
/// Scanning is bounded ([`scan`]) and takes milliseconds, but it reads the
/// game folder: call it off the UI thread.
#[must_use]
pub fn analyze(target: &Target, cfg: &config::AiGraphicsConfig) -> Analysis {
    tracing::info!(target: "graphics", game = %target.process, "graphics detection started");
    let running = running_as(target);
    let scanned = scan::scan(&target.install_root, Some(&target.process));
    let state = state_dir();
    let key = record_key(&state, target);
    let record = record_in(&state, &key, &target.install_root);
    let unusable = unusable_status(&record);
    let installed = match record {
        Record::Installed(m, _) => Some(*m),
        Record::Nothing | Record::Elsewhere(_) | Record::Unreadable(_) => None,
    };
    let hw = crate::hardware::Hardware::detect();
    // The running game's prefix first; a prefix the launcher's records name
    // that is not a real prefix (stale, or the wrong library) falls through.
    let proton = running
        .as_ref()
        .and_then(|g| g.compatdata_path.as_deref())
        .and_then(report::proton_info)
        .or_else(|| proton_prefix(target).and_then(|p| report::proton_info(&p)));
    let report = report::build(
        &target.name,
        target.app_id.as_deref(),
        &scanned,
        running.as_ref(),
        &hw,
        installed.clone(),
        proton,
    )
    .with_listing(
        gamedb::GameDb::load()
            .lookup(target.app_id.as_deref(), &target.process)
            .cloned(),
    );
    let gpu = report.gpu().map(|g| g.name.clone());
    let context = launch_context(target, cfg);
    let plan = plan::plan(&report, cfg, &context);
    let status =
        unusable.unwrap_or_else(|| status_of(installed.as_ref(), running.as_ref(), &scanned));
    let live_maps = running
        .as_ref()
        .and_then(|g| std::fs::read_to_string(format!("/proc/{}/maps", g.pid)).ok());
    let mut native = runtime::native_runtime(live_maps.as_deref());
    native.fsr4_upgrade_env = running
        .as_ref()
        .and_then(|g| fsr4_upgrade::in_environment(g.pid));
    let exe_dir = scanned
        .executable_dir()
        .unwrap_or_else(|| scanned.root.clone());
    let live = running
        .as_ref()
        .and_then(|g| runtime::process_age(g.pid).map(|age| (g.pid, exe_dir.as_path(), age)));
    let neural = external::status(&report, live, &runtime::has_mapped, &external::fresh_log);
    tracing::info!(target: "graphics", game = %target.process, backend = plan.backend.id(),
        standing = ?plan.standing, summary = %plan.summary,
        frame_generation = ?plan.frame_generation, "graphics plan generated");
    tracing::info!(target: "graphics", game = %target.process, gpu = gpu.as_deref().unwrap_or("?"),
        api = ?report.api.api, translation = report.api.translation.unwrap_or("-"),
        native_fsr4 = report.native_fsr4_path(), neural = ?std::mem::discriminant(&neural),
        "graphics backend selection");
    let pending_changes = installed
        .as_ref()
        .is_some_and(|m| pending_in(&state, &key, m, &plan));
    let installed_frame_generation = installed.as_ref().map(optiscaler_frame_gen_on);
    let game_setting_off = installed
        .as_ref()
        .is_some_and(|m| !ingame::switched_off_again(&m.settings).is_empty());
    Analysis {
        report,
        plan,
        status,
        native,
        neural,
        pending_changes,
        installed_frame_generation,
        fsr4_upgrade_set: context.fsr4_upgrade,
        game_setting_off,
    }
}

/// Switch the game's upscaler back on in its settings, as Apply did, after
/// it was turned off in the game's menu (`Analysis::game_setting_off`).
/// Not while the game runs: Wine writes its copy of the registry back when
/// the prefix exits.
///
/// # Errors
/// Returns an error when the game runs, nothing is installed, or the
/// registry cannot be written.
pub fn switch_game_setting_on_again(target: &Target) -> anyhow::Result<usize> {
    let state = state_dir();
    locked(&state, target, || {
        switch_game_setting_on_again_in(&state, &is_running, target)
    })
}

fn switch_game_setting_on_again_in(
    state: &Path,
    running: Running<'_>,
    target: &Target,
) -> anyhow::Result<usize> {
    ensure_closed(running, target)?;
    let m = installed_manifest(state, target)?;
    ingame::switch_on_again(&m.settings)
}

/// Run `change` to `target`'s files or record under the game's lock
/// ([`transaction::lock`]), so a second change to the game — a double click,
/// the page and the Profiles menu at once — waits for the first and then
/// finds what it left, instead of backing up its files as the originals.
/// The lock of the key a new record gets is always taken; that of the record
/// the game has under another key ([`record_key`]) after it.
fn locked<R>(
    state: &Path,
    target: &Target,
    change: impl FnOnce() -> anyhow::Result<R>,
) -> anyhow::Result<R> {
    let key = target.key();
    let _lock = transaction::lock(state, &key)?;
    let recorded = record_key(state, target);
    let _recorded_lock = (recorded != key)
        .then(|| transaction::lock(state, &recorded))
        .transpose()?;
    change()
}

fn status_of(
    installed: Option<&manifest::Manifest>,
    running: Option<&crate::running::GameIdentity>,
    scanned: &scan::GameScan,
) -> runtime::Status {
    let exe_dir = scanned
        .executable_dir()
        .unwrap_or_else(|| scanned.root.clone());
    let live = running.and_then(|g| runtime::process_age(g.pid).map(|age| (g.pid, age)));
    runtime::status(
        installed,
        live.map(|(pid, age)| (pid, exe_dir.as_path(), age)),
        &runtime::has_mapped,
        &runtime::fresh_log,
    )
}

/// The status of AI Graphics for `target` now — cheap enough for a
/// once-every-few-seconds refresh while a game runs.
#[must_use]
pub fn status(target: &Target) -> runtime::Status {
    status_in(&state_dir(), target, || running_as(target).map(|g| g.pid))
}

/// [`status`], from the records under `state` and the process `pid` gives for
/// the running game, asked only when there is something installed.
fn status_in(state: &Path, target: &Target, pid: impl FnOnce() -> Option<u32>) -> runtime::Status {
    let record = record_in(state, &record_key(state, target), &target.install_root);
    if let Some(s) = unusable_status(&record) {
        return s;
    }
    let Record::Installed(installed, _) = record else {
        return runtime::Status::NotInstalled;
    };
    let exe_dir = installed
        .entries
        .iter()
        .find(|e| {
            e.path
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("OptiScaler.ini"))
        })
        .map_or_else(
            || target.install_root.clone(),
            |e| {
                installed
                    .install_root
                    .join(e.path.parent().unwrap_or_else(|| Path::new("")))
            },
        );
    let live = pid().and_then(|pid| runtime::process_age(pid).map(|age| (pid, age)));
    runtime::status(
        Some(&installed),
        live.map(|(pid, age)| (pid, exe_dir.as_path(), age)),
        &runtime::has_mapped,
        &runtime::fresh_log,
    )
}

/// The status for a game that is running, from its identity — no process
/// scan. `None` when Big Game Mode has installed nothing in it.
#[must_use]
pub fn status_running(game: &crate::running::GameIdentity) -> Option<runtime::Status> {
    status_running_in(&state_dir(), game, &target_for_process)
}

fn status_running_in(
    state: &Path,
    game: &crate::running::GameIdentity,
    library: &dyn Fn(&str) -> Option<Target>,
) -> Option<runtime::Status> {
    let target = recorded_target(state, game, library)?;
    match status_in(state, &target, || Some(game.pid)) {
        runtime::Status::NotInstalled => None,
        status => Some(status),
    }
}

/// The running game as its record knows it. A Steam game is found by its id;
/// any other by the name it was recorded under, since its identity has no
/// folder, and in the folder `library` gives when the recorded one is gone.
/// Many games run as `Game.exe`, so it is the recorded one only when the
/// process has a file of its folder mapped.
fn recorded_target(
    state: &Path,
    game: &crate::running::GameIdentity,
    library: &dyn Fn(&str) -> Option<Target>,
) -> Option<Target> {
    if let (Some(id), Some(root)) = (&game.steam_app_id, &game.install_path) {
        return Some(Target {
            name: game.display_name.clone(),
            process: game.process_name.clone(),
            app_id: Some(id.clone()),
            install_root: root.clone(),
        });
    }
    let found: Vec<Target> = installed_in(state)
        .into_iter()
        .filter(|t| t.app_id.is_none())
        .filter_map(|t| {
            if t.install_root.is_dir() {
                Some(t)
            } else {
                library(&t.process)
            }
        })
        .filter(|t| goes_by(&t.install_root, &t.process, &game.process_name))
        .filter(|t| runtime::has_mapped(game.pid, &t.install_root))
        .collect();
    <[Target; 1]>::try_from(found).ok().map(|[only]| only)
}

/// Whether the running game's own FSR path can reach FSR 4 on this machine:
/// the game ships AMD's `FidelityFX` API and renders on an RDNA 4 card. It
/// reads the game library, the install folder and the hardware, none of which
/// change while the game runs, so a caller asks once per game and then
/// follows [`native_fsr4_loaded`].
#[must_use]
pub fn native_fsr4_applies(game: &crate::running::GameIdentity) -> bool {
    let Some(root) = game.install_path.as_ref() else {
        return false;
    };
    // Only a library game's folder is scanned (an Unreal game keeps its FSR
    // in a plugin folder, not beside the executable); anything else is
    // looked at where it runs from.
    let library_game = crate::games::detect_all()
        .into_iter()
        .any(|g| g.install_path.as_deref() == Some(root.as_path()));
    let ffx_api = if library_game {
        scan::scan(root, Some(&game.process_name)).has(scan::ComponentKind::FfxApi)
    } else {
        std::fs::read_dir(root).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                scan::component_kind(&entry.file_name().to_string_lossy().to_ascii_lowercase())
                    == Some(scan::ComponentKind::FfxApi)
            })
        })
    };
    if !ffx_api {
        return false;
    }
    let hw = crate::hardware::Hardware::detect();
    game.render_card
        .as_deref()
        .and_then(|c| hw.gpus.iter().find(|g| g.card == c))
        .or_else(|| hw.render_gpu())
        .is_some_and(|g| {
            g.vendor == crate::hardware::GpuVendor::Amd
                && report::rdna_of(&g.card, &report::device_name(&g.pci_id).unwrap_or_default())
                    == Some(4)
        })
}

/// For a game where [`native_fsr4_applies`]: `Some(true)` when it runs with
/// `FSR4_UPGRADE=1` and Proton's FSR 4 provider mapped — the provider is
/// active; which model it runs only the game shows — `Some(false)` when
/// either is missing, `None` when its maps or environment cannot be read.
#[must_use]
pub fn native_fsr4_loaded(pid: u32) -> Option<bool> {
    let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).ok()?;
    let provider = runtime::native_runtime(Some(&maps)).fsr4_provider_loaded?;
    let env = fsr4_upgrade::in_environment(pid)?;
    Some(provider && env)
}

/// Whether `target` is running now: identified as the running game, or
/// any process of this user with a file of its folder mapped.
#[must_use]
pub fn is_running(target: &Target) -> bool {
    running_as(target).is_some()
        || mapping_process(Path::new("/proc"), &target.install_root).is_some()
}

/// A process listed under `proc` (`/proc`) that has a file under `root`
/// mapped. The running game Big Game Mode identifies is only the busiest one,
/// and only by the names its launcher records; a game also counts when it
/// runs under another name, or beside a busier one. Another user's maps
/// cannot be read, and are not this user's game.
///
/// Only Windows programs are read: AI Graphics installs into nothing else,
/// and under Wine every one has its `.exe` in its command line. Reading the
/// maps of every process would take a second with a browser open.
fn mapping_process(proc: &Path, root: &Path) -> Option<u32> {
    let me = std::process::id();
    std::fs::read_dir(proc).ok()?.flatten().find_map(|p| {
        let pid: u32 = p.file_name().to_str()?.parse().ok()?;
        if pid == me {
            return None;
        }
        let cmdline = std::fs::read(p.path().join("cmdline")).ok()?;
        memchr::memmem::find(&cmdline.to_ascii_lowercase(), b".exe")?;
        runtime::process_has_mapped(&p.path(), root).then_some(pid)
    })
}

/// The release `policy` means, fetching the release list first if the
/// policy names a release not known yet.
fn release_for(
    cache: &Path,
    policy: &config::VersionPolicy,
) -> anyhow::Result<optiscaler::Release> {
    let known = versions::load(cache);
    versions::resolve(cache, policy, &known).or_else(|first| {
        if matches!(policy, config::VersionPolicy::Recommended) {
            return Err(first);
        }
        let known = versions::refresh(cache).map_err(|e| first.context(e))?;
        versions::resolve(cache, policy, &known)
    })
}

/// Tells whether a game is running: [`is_running`], or a test's answer.
type Running<'a> = &'a dyn Fn(&Target) -> bool;

/// What a change to a game's files works with.
struct Env<'a> {
    state: &'a Path,
    cache: &'a Path,
    db: &'a gamedb::GameDb,
    running: Running<'a>,
}

/// Run `change` to `target`'s files under its lock, with the cache kept as it
/// is, then drop from the cache the releases it leaves unused.
fn change<R>(target: &Target, change: impl FnOnce(&Env) -> anyhow::Result<R>) -> anyhow::Result<R> {
    let (state, cache) = (state_dir(), optiscaler::cache_dir());
    let held = optiscaler::hold(&cache)?;
    let done = locked(&state, target, || {
        change(&Env {
            state: &state,
            cache: &cache,
            db: &gamedb::GameDb::load(),
            running: &is_running,
        })
    });
    drop(held);
    tidy_cache(&state, &cache);
    done
}

fn ensure_closed(running: Running<'_>, target: &Target) -> anyhow::Result<()> {
    anyhow::ensure!(
        !running(target),
        UserError::with(
            N_("%s is running; close it before changing its files"),
            [&target.name]
        )
    );
    Ok(())
}

/// Refuse to place anything in a game whose files show anti-cheat now, that
/// the game list blocks, or whose folder could not be read whole — checked
/// at the moment of the change, not taken from a plan made earlier: a game
/// update can bring anti-cheat with it.
fn injection_veto(target: &Target, db: &gamedb::GameDb) -> Option<UserError> {
    let scanned = scan::scan(&target.install_root, Some(&target.process));
    if let Some(ac) = scanned.anti_cheat.first() {
        return Some(UserError::with(
            N_(
                "%s protects this game (%s): external graphics injection is disabled to avoid compatibility problems or account penalties",
            ),
            [ac.name.clone(), ac.evidence.display().to_string()],
        ));
    }
    if let Some(reason) = db
        .lookup(target.app_id.as_deref(), &target.process)
        .and_then(|e| e.block.clone())
    {
        return Some(UserError::with(
            N_("the game list blocks graphics injection for this game: %s"),
            [reason],
        ));
    }
    if let Some(folder) = &scanned.unreadable {
        return Some(UserError::with(
            plan::FOLDER_NOT_READ,
            [target.install_root.join(folder).display().to_string()],
        ));
    }
    scanned
        .truncated
        .then(|| UserError::plain(plan::TOO_LARGE_TO_CHECK))
}

/// The folder of the game's executable, relative to its install folder.
fn exe_dir(target: &Target) -> anyhow::Result<PathBuf> {
    let scanned = scan::scan(&target.install_root, Some(&target.process));
    let exe = scanned
        .executable
        .ok_or_else(|| UserError::plain(N_("the game's executable was not found")))?;
    Ok(exe.parent().map(Path::to_path_buf).unwrap_or_default())
}

/// Place `cached` in `target` as one transaction, with `carry` — what the
/// user changed in the `OptiScaler.ini` being replaced — kept in the new
/// ini.
///
/// The ini is configured in the folder that keeps the staged copy
/// ([`pending_changes`] and Repair read it), so it is there from the moment
/// the files are recorded. Refused before that while something is installed,
/// whose staged copy it is.
fn apply_release(
    state: &Path,
    target: &Target,
    o: &optiscaler::Options,
    cached: &optiscaler::Cached,
    exe_dir: &Path,
    carry: &[optiscaler::IniValue],
) -> anyhow::Result<manifest::Manifest> {
    let key = record_key(state, target);
    transaction::ensure_free(state, &key)?;
    let staging = state.join(&key).join("staging");
    remove_dir_if_there(&staging)?;
    let applied = optiscaler::payload(cached, o, exe_dir, &staging, carry).and_then(|files| {
        transaction::apply(
            state,
            &transaction::Game {
                key: &key,
                root: &target.install_root,
                process: Some(&target.process),
                title: Some(&target.name),
            },
            cached.source(),
            &files,
            &[exe_dir.join("OptiScaler.log")],
        )
    });
    if applied.is_err() {
        if let Err(cleanup) = remove_dir_if_there(&staging) {
            tracing::warn!(target: "graphics", error = %format!("{cleanup:#}"),
                "an unused staging folder was left");
        }
        transaction::remove_empty_folder(state, &key);
    }
    applied
}

fn remove_dir_if_there(dir: &Path) -> anyhow::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("remove {}", dir.display())),
    }
}

/// What [`install`] did.
#[derive(Debug, Clone)]
pub struct Installed {
    /// The record of what was placed.
    pub manifest: manifest::Manifest,
    /// What was done with the game's own switch for the upscaler
    /// `OptiScaler` takes over, when the game list says where it is.
    pub game_setting: Option<ingame::Applied>,
    /// Settings the user had changed in the `OptiScaler.ini` that was
    /// replaced, kept in the new one (Apply changes, Update).
    pub kept_settings: usize,
    /// What became of each file of the install this one replaced.
    pub taken_out: Vec<transaction::FileOutcome>,
}

/// Carry out `plan` for `target`: download (or reuse) the `OptiScaler`
/// release `version` names, build the payload and apply it as a
/// transaction. Then, when the game list says where the game keeps the
/// switch for the upscaler `OptiScaler` takes over, switch it on if it is
/// off — without it `OptiScaler` has nothing to replace — and record the
/// change for Restore.
///
/// Refuses while the game is running: its DLLs are loaded, and the change
/// would only take effect at the next start anyway.
///
/// # Errors
/// Returns an error if the plan installs nothing, the game is running or
/// shows anti-cheat now, the download or the transaction fails (the game
/// folder is then as it was).
pub fn install(
    target: &Target,
    plan: &plan::Plan,
    version: &config::VersionPolicy,
) -> anyhow::Result<Installed> {
    change(target, |env| install_in(env, target, plan, version, &[]))
}

fn install_in(
    env: &Env,
    target: &Target,
    plan: &plan::Plan,
    version: &config::VersionPolicy,
    carry: &[optiscaler::IniValue],
) -> anyhow::Result<Installed> {
    let o = plan
        .optiscaler
        .as_ref()
        .ok_or_else(|| UserError::plain(N_("this plan installs nothing")))?;
    ensure_closed(env.running, target)?;
    if let Some(veto) = injection_veto(target, env.db) {
        return Err(veto.into());
    }
    let exe_dir = exe_dir(target)?;
    let cached = optiscaler::fetch(env.cache, &release_for(env.cache, version)?)?;
    // The download takes a while, and the game may have been started since.
    ensure_closed(env.running, target)?;
    let mut m = apply_release(env.state, target, o, &cached, &exe_dir, carry)?;
    tracing::info!(target: "graphics", game = %target.process, version = %m.source.version,
        "graphics enhancement installed; active from the next start");
    let game_setting = match input_setting(env.db, target, o.input) {
        Some(s) => {
            let (applied, changes) = ingame::switch_on(proton_prefix(target).as_deref(), &s);
            if !changes.is_empty() {
                // Added to what an earlier removal could not put back yet.
                m.settings.extend(changes.iter().cloned());
                if let Err(e) = m.save(env.state) {
                    // Unrecorded, Restore could not put it back: undo it now.
                    return Err(match ingame::restore(&changes) {
                        Ok(_) => UserError::plain(N_(
                            "the game's setting could not be recorded; it was put back",
                        ))
                        .caused_by(e),
                        Err(undo) => UserError::plain(N_(
                            "the game's setting could not be recorded, nor put back: it stays switched on in the game's settings",
                        ))
                        .caused_by(e.context(format!("{undo:#}"))),
                    }
                    .into());
                }
            }
            Some(applied)
        }
        None => None,
    };
    Ok(Installed {
        manifest: m,
        game_setting,
        kept_settings: carry.len(),
        taken_out: Vec::new(),
    })
}

/// Whether what is installed in `target` differs from what `plan` would
/// install: another file set (frame generation adds one), or another
/// setting Big Game Mode writes in `OptiScaler.ini` (the output, the input,
/// frame generation). The ini compared is Big Game Mode's own staged copy,
/// not the one in the game, which `OptiScaler` rewrites on every start and
/// whose overlay changes are the user's.
///
/// `false` when nothing is installed or the plan installs nothing (the page
/// then offers Restore).
#[must_use]
pub fn pending_changes(target: &Target, plan: &plan::Plan) -> bool {
    let state = state_dir();
    let key = record_key(&state, target);
    match record_in(&state, &key, &target.install_root) {
        Record::Installed(m, _) => pending_in(&state, &key, &m, plan),
        Record::Nothing | Record::Elsewhere(_) | Record::Unreadable(_) => false,
    }
}

fn pending_in(state: &Path, key: &str, m: &manifest::Manifest, plan: &plan::Plan) -> bool {
    let Some(o) = plan.optiscaler.as_ref() else {
        return false;
    };
    // Only the game's own settings are left: Restore, not Apply, is next.
    if m.settings_only() {
        return false;
    }
    let staged = std::fs::read_to_string(state.join(key).join("staging").join("OptiScaler.ini"))
        .unwrap_or_default();
    differs(m, &staged, o)
}

/// [`pending_changes`], from the manifest, the staged ini and the options.
fn differs(m: &manifest::Manifest, staged_ini: &str, o: &optiscaler::Options) -> bool {
    let name = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let mut installed: Vec<String> = m.entries.iter().map(|e| name(&e.path)).collect();
    let mut wanted: Vec<String> = [o.proxy.as_str(), "OptiScaler.ini"]
        .into_iter()
        .chain(optiscaler::release_files(o))
        .map(|f| name(Path::new(f)))
        .collect();
    installed.sort();
    installed.dedup();
    wanted.sort();
    wanted.dedup();
    if installed != wanted {
        return true;
    }
    optiscaler::ini_settings(o)
        .into_iter()
        .any(|(section, key, value)| {
            optiscaler::get_ini(staged_ini, section, key)
                .is_none_or(|v| !v.eq_ignore_ascii_case(&value))
        })
}

/// What the user changed in `OptiScaler.ini` since it was installed: the
/// copy a removal kept of the edited ini ([`transaction::FileOutcome::EditedCopyKept`]),
/// against the ini Big Game Mode staged for it.
fn user_ini_edits(
    staged: Option<&str>,
    removed: &[transaction::FileOutcome],
) -> Vec<optiscaler::IniValue> {
    let Some(staged) = staged else {
        return Vec::new();
    };
    let copy = removed.iter().find_map(|o| match o {
        transaction::FileOutcome::EditedCopyKept(p, copy)
            if p.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("OptiScaler.ini")) =>
        {
            Some(copy)
        }
        _ => None,
    });
    let Some(copy) = copy else {
        return Vec::new();
    };
    match std::fs::read_to_string(copy) {
        Ok(edited) => optiscaler::ini_edits(staged, &edited),
        Err(e) => {
            // The copy stays where it is; the new ini starts from the release.
            tracing::warn!(target: "graphics", copy = %copy.display(), error = %e,
                "the edited OptiScaler.ini could not be read to carry its settings over");
            Vec::new()
        }
    }
}

/// Big Game Mode's staged copy of the installed ini, read before a removal
/// deletes it.
fn staged_ini(state: &Path, key: &str) -> Option<String> {
    std::fs::read_to_string(state.join(key).join("staging").join("OptiScaler.ini")).ok()
}

/// The binaries in `target` that are not the ones placed there any more and
/// that installing `plan` in their place would replace: what Apply changes,
/// Update and Go back ask about first. None when that cannot be told; the
/// change itself then says why.
#[must_use]
pub fn files_to_replace(target: &Target, plan: &plan::Plan) -> Vec<PathBuf> {
    let Some(o) = &plan.optiscaler else {
        return Vec::new();
    };
    let state = state_dir();
    installed_manifest(&state, target)
        .and_then(|m| transaction::replaced_by(&m, &wanted_files(o, &exe_dir(target)?)))
        .unwrap_or_default()
}

/// The files `o` places, relative to the install folder.
fn wanted_files(o: &optiscaler::Options, exe_dir: &Path) -> Vec<PathBuf> {
    [o.proxy.as_str(), "OptiScaler.ini"]
        .into_iter()
        .chain(optiscaler::release_files(o))
        .map(|name| exe_dir.join(name))
        .collect()
}

/// Refuse to install `next` in place of `m` when it would replace a file
/// another program changed and the user has not agreed to it.
fn ensure_agreed(m: &manifest::Manifest, next: &[PathBuf], changed: Changed) -> anyhow::Result<()> {
    let files = transaction::replaced_by(m, next)?;
    if changed == Changed::Leave && !files.is_empty() {
        let names: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
        return Err(UserError::with(
            N_("a game update or another program changed %s; nothing was changed"),
            [names.join(", ")],
        )
        .into());
    }
    Ok(())
}

/// Replace what is installed in `target` with what `plan` installs now —
/// the page's *Apply changes*, after a different choice. Everything placed
/// is removed first (originals and the game's own settings put back), then
/// the plan is installed as a new transaction, with the settings the user
/// changed in `OptiScaler`'s overlay kept. A file another program changed
/// ([`files_to_replace`]) is replaced only with [`Changed::Replace`], and is
/// then what Restore puts back.
///
/// # Errors
/// Returns an error if the game is running, the removal fails (nothing was
/// installed anew), or the install fails — the game then has its own files,
/// as after Restore, and the error says so.
pub fn reinstall(
    target: &Target,
    plan: &plan::Plan,
    version: &config::VersionPolicy,
    changed: Changed,
) -> anyhow::Result<Installed> {
    change(target, |env| {
        reinstall_in(env, target, plan, version, changed)
    })
}

fn reinstall_in(
    env: &Env,
    target: &Target,
    plan: &plan::Plan,
    version: &config::VersionPolicy,
    changed: Changed,
) -> anyhow::Result<Installed> {
    let o = plan
        .optiscaler
        .as_ref()
        .ok_or_else(|| UserError::plain(N_("this plan installs nothing")))?;
    ensure_closed(env.running, target)?;
    if let Some(veto) = injection_veto(target, env.db) {
        return Err(veto.into());
    }
    // Everything that can fail without touching the game first: the
    // executable found, and the release downloaded and checked.
    let exe_dir = exe_dir(target)?;
    optiscaler::fetch(env.cache, &release_for(env.cache, version)?)?;
    let old = installed_manifest(env.state, target)?;
    ensure_agreed(&old, &wanted_files(o, &exe_dir), changed)?;
    let staged = staged_ini(env.state, &record_key(env.state, target));
    let removed = remove_in(env.state, env.running, target)?;
    let carry = user_ini_edits(staged.as_deref(), &removed);
    let installed = install_in(env, target, plan, version, &carry);
    let mut done = installed.map_err(|e| -> anyhow::Error {
        let why = text::Text::plain(N_(
            "the new choice could not be installed; the game has its own files, as after Restore",
        ));
        transaction::with_copies(why, kept_copies(&removed))
            .caused_by(e)
            .into()
    })?;
    done.taken_out = removed;
    done.manifest.previous = if done.manifest.source.version == old.source.version {
        old.previous
    } else {
        Some(old.source)
    };
    if let Err(e) = done.manifest.save(env.state) {
        // Only the version to go back to is lost with it.
        tracing::warn!(target: "graphics", game = %target.process,
            error = %format!("{e:#}"), "the version to go back to was not recorded");
        done.manifest.previous = None;
    }
    Ok(done)
}

/// Where `target` keeps the switch for its `input` upscaler, from the game
/// list.
fn input_setting(
    db: &gamedb::GameDb,
    target: &Target,
    input: optiscaler::Input,
) -> Option<ingame::InputSetting> {
    db.lookup(target.app_id.as_deref(), &target.process)
        .and_then(|e| e.input_setting.clone())
        .filter(|s| s.input == input)
}

/// Replace the installed `OptiScaler` with `to`, keeping the one that was
/// there as the version to go back to.
///
/// Everything that can fail without touching the game happens first: the
/// installed release is found in the cache (so it can be put back), and `to`
/// is downloaded and checked. Then the installed files are removed —
/// originals restored — and `to` is applied as a new transaction, with the
/// settings the user changed in `OptiScaler`'s overlay kept. If that fails,
/// the previous version is applied again, so the game is left with the
/// version that worked, not with nothing. The game's own settings Apply
/// changed stay recorded throughout ([`transaction::rollback`] keeps them).
/// A file another program changed goes as [`reinstall`] says.
///
/// # Errors
/// Returns an error if nothing is installed, the game is running, `to` is
/// what is installed, a download fails (nothing changed), or the update
/// failed — the error then says whether the previous version was put back.
pub fn update(
    target: &Target,
    plan: &plan::Plan,
    to: &optiscaler::Release,
    changed: Changed,
) -> anyhow::Result<Installed> {
    change(target, |env| update_in(env, target, plan, to, changed))
}

fn update_in(
    env: &Env,
    target: &Target,
    plan: &plan::Plan,
    to: &optiscaler::Release,
    changed: Changed,
) -> anyhow::Result<Installed> {
    let o = plan
        .optiscaler
        .as_ref()
        .ok_or_else(|| UserError::plain(N_("this plan installs nothing")))?;
    let (state, cache) = (env.state, env.cache);
    ensure_closed(env.running, target)?;
    let old = installed_manifest(state, target)?;
    let key = old.game_key.clone();
    anyhow::ensure!(
        old.state == manifest::State::Installed && !old.entries.is_empty(),
        UserError::with(N_("the last change to %s did not finish"), [&target.name])
    );
    anyhow::ensure!(
        old.source.archive_sha256.as_deref() != Some(to.sha256.as_str()),
        UserError::with(N_("OptiScaler %s is already installed"), [&to.version])
    );
    if let Some(veto) = injection_veto(target, env.db) {
        return Err(veto.into());
    }
    // Both releases in hand before the game folder changes.
    let old_cached = optiscaler::fetch(cache, &versions::for_installed(cache, &old.source)?)?;
    let new_cached = optiscaler::fetch(cache, to)?;
    let exe_dir = exe_dir(target)?;
    ensure_agreed(&old, &wanted_files(o, &exe_dir), changed)?;
    // The downloads take a while, and the game may have been started since.
    ensure_closed(env.running, target)?;

    tracing::info!(target: "graphics", game = %target.process, from = %old.source.version,
        to = %to.version, "OptiScaler update started");
    let staged = staged_ini(state, &key);
    let removed = nothing_left(Restoration {
        files: transaction::remove(state, &key)?,
        ..Restoration::default()
    })?
    .files;
    let carry = user_ini_edits(staged.as_deref(), &removed);
    match apply_release(state, target, o, &new_cached, &exe_dir, &carry) {
        Ok(mut m) => {
            m.previous = Some(old.source);
            if let Err(e) = m.save(state) {
                // Only the version to go back to is lost with it.
                tracing::warn!(target: "graphics", game = %target.process,
                    error = %format!("{e:#}"), "the previous version was not recorded");
                m.previous = None;
            }
            tracing::info!(target: "graphics", game = %target.process, version = %to.version,
                "OptiScaler updated");
            Ok(Installed {
                manifest: m,
                game_setting: None,
                kept_settings: carry.len(),
                taken_out: removed,
            })
        }
        Err(e) => {
            tracing::warn!(target: "graphics", game = %target.process, error = %e,
                "OptiScaler update failed; putting the previous version back");
            match apply_release(state, target, o, &old_cached, &exe_dir, &carry) {
                Ok(mut back) => {
                    back.previous.clone_from(&old.previous);
                    if let Err(e) = back.save(state) {
                        // Only the version to go back to is lost with it.
                        tracing::warn!(target: "graphics", game = %target.process,
                            error = %format!("{e:#}"), "the earlier version to go back to was not recorded");
                    }
                    let why = text::Text::with(
                        N_("the update failed; OptiScaler %s was put back"),
                        [&old.source.version],
                    );
                    Err(transaction::with_copies(why, kept_copies(&removed))
                        .caused_by(e)
                        .into())
                }
                Err(e2) => {
                    let why = text::Text::with(
                        N_(
                            "the update failed, and putting OptiScaler %s back failed too (%s); the game has its own files",
                        ),
                        [
                            text::Arg::Raw(old.source.version.clone()),
                            text::Arg::Text(crate::error::describe(&e2)),
                        ],
                    );
                    Err(transaction::with_copies(why, kept_copies(&removed))
                        .caused_by(e)
                        .into())
                }
            }
        }
    }
}

/// Go back to the version installed before the last update.
///
/// # Errors
/// Returns an error if there was no update to go back from, or as
/// [`update`].
pub fn go_back(target: &Target, plan: &plan::Plan, changed: Changed) -> anyhow::Result<Installed> {
    let state = state_dir();
    let m = locked(&state, target, || installed_manifest(&state, target))?;
    let previous = m
        .previous
        .ok_or_else(|| UserError::plain(N_("there is no earlier version to go back to")))?;
    let release = versions::for_installed(&optiscaler::cache_dir(), &previous)?;
    update(target, plan, &release, changed)
}

/// The update offer for `target`: the version installed, a newer one if
/// one is offered under `cfg`, and the version before the last update.
/// Refreshes the release list when it is a day old — call it off the UI
/// thread. `None` when Big Game Mode has installed nothing.
#[must_use]
pub fn update_offer(target: &Target, cfg: &config::AiGraphicsConfig) -> Option<versions::Offer> {
    let state = state_dir();
    let key = record_key(&state, target);
    let Record::Installed(m, _) = record_in(&state, &key, &target.install_root) else {
        return None;
    };
    let usable = m.state == manifest::State::Installed
        && !m.entries.is_empty()
        && m.source.component == optiscaler::COMPONENT;
    usable.then(|| {
        let known = versions::load_fresh(&optiscaler::cache_dir());
        // Never offered: a version the game list records as broken here.
        let bad = gamedb::GameDb::load()
            .lookup(target.app_id.as_deref(), &target.process)
            .map(|e| e.bad_optiscaler.clone())
            .unwrap_or_default();
        versions::Offer {
            available: versions::offer(
                &m.source.version,
                &cfg.version,
                cfg.skipped_update.as_deref(),
                &bad,
                &known,
            ),
            installed: m.source.version.clone(),
            previous: m.previous.map(|p| p.version),
        }
    })
}

/// What [`restore`] did.
#[derive(Debug, Clone, Default)]
pub struct Restoration {
    /// What happened to each file.
    pub files: Vec<transaction::FileOutcome>,
    /// What happened to each of the game's own settings Apply changed.
    pub settings: Vec<ingame::Restored>,
    /// Why the game's own settings could not be put back. The files were;
    /// the record keeps the settings, and Restore tries them again.
    pub settings_error: Option<text::Text>,
}

/// What is said of [`Restoration::behind_links`].
pub const BEHIND_LINKS: &str = N_(
    "these files stayed in the game, as their folder is a link now; Restore finishes once it is a folder again: %s",
);

impl Restoration {
    /// Whether nothing is left for another Restore.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.settings_error.is_none() && self.behind_links().is_empty()
    }

    /// The files left behind a folder that is a link now, as a list to read;
    /// empty when there are none.
    #[must_use]
    pub fn behind_links(&self) -> String {
        self.files
            .iter()
            .filter_map(|o| match o {
                transaction::FileOutcome::Unreachable(path) => Some(path.display().to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Remove everything Big Game Mode placed in `target`, restoring originals —
/// files, and the game's own settings Apply switched on — then the cached
/// releases no game uses any more. The files are put back even when the
/// settings cannot be (the prefix stays in use): that is said apart, and the
/// settings stay recorded for the next Restore. A prefix that is gone has no
/// settings to put back.
///
/// Big Game Mode's `WINE_FULLSCREEN_FSR=0` in the game's Steam launch options
/// went in with `OptiScaler` (Apply), and goes with it — whichever Restore
/// runs, the page's or the Profiles menu's. With Steam open nothing is
/// written: the switch stays, harmless, until the next Restore.
///
/// # Errors
/// Returns an error if the game is running, nothing is installed, the record
/// is not this game's folder's, or a file cannot be restored.
pub fn restore(target: &Target, changed: Changed) -> anyhow::Result<Restoration> {
    let state = state_dir();
    let done = locked(&state, target, || {
        restore_in(&state, &is_running, target, changed)
    });
    tidy_cache(&state, &optiscaler::cache_dir());
    if done.is_ok()
        && crate::game_settings::load(&target.process).is_ok_and(|s| s.steam_wine_fsr_off)
        && let Err(e) = crate::steam_gamescope::set_wine_fsr_off(&target.process, false)
    {
        tracing::warn!(target: "graphics", game = %target.process, error = %format!("{e:#}"),
            "Big Game Mode's Wine FSR switch could not be taken out of the launch options");
    }
    done
}

/// The `OptiScaler` versions some game needs from the cache: the one installed
/// and the one Go back returns to, from every manifest, finished or not.
fn versions_in_use(state: &Path) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir(state) else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|d| manifest::Manifest::load(state, &d.file_name().to_string_lossy()).ok()?)
        .flat_map(|m| [Some(m.source), m.previous])
        .flatten()
        .filter(|s| s.component == optiscaler::COMPONENT)
        .map(|s| s.version)
        .collect()
}

/// Drop from the download cache what no game needs (see
/// [`optiscaler::prune_cache`]). Run after every change to what is
/// installed; a release fetched in the last day stays for the next Apply. While
/// another change uses the cache nothing goes: that one tidies after itself.
fn tidy_cache(state: &Path, cache: &Path) {
    let Some(_alone) = optiscaler::hold_alone(cache) else {
        return;
    };
    let freed = optiscaler::prune_cache(
        cache,
        &versions_in_use(state),
        std::time::Duration::from_secs(24 * 3600),
    );
    if freed > 0 {
        tracing::info!(target: "graphics", freed_bytes = freed,
            "OptiScaler releases no game uses removed from the cache");
    }
}

fn restore_in(
    state: &Path,
    running: Running<'_>,
    target: &Target,
    changed: Changed,
) -> anyhow::Result<Restoration> {
    ensure_closed(running, target)?;
    let mut m = installed_manifest(state, target)?;
    let mut done = Restoration::default();
    if !m.settings.is_empty() {
        match ingame::restore(&m.settings) {
            Ok(r) => {
                for outcome in &r {
                    tracing::info!(target: "graphics", game = %target.process, ?outcome,
                        "the game's setting restored");
                }
                done.settings = r;
                m.settings.clear();
            }
            Err(e) => {
                tracing::warn!(target: "graphics", game = %target.process,
                    error = %format!("{e:#}"), "the game's setting could not be put back; kept for the next Restore");
                done.settings_error = Some(crate::error::describe(&e));
            }
        }
    }
    done.files = transaction::rollback(state, &m, changed)?;
    Ok(done)
}

/// Games with `OptiScaler` installed whose folder shows anti-cheat now, as
/// `(title, anti-cheat)`: an update can add it after Apply, and the checks
/// at Apply and Repair do not run again by themselves. Playing such a game
/// online with an injected DLL risks the account. Each game's folder is
/// walked, so this runs off the main thread and not while a game runs.
#[must_use]
pub fn installed_with_anti_cheat() -> Vec<(String, String)> {
    let state = state_dir();
    let Ok(dir) = std::fs::read_dir(&state) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for d in dir.flatten().filter(|d| d.path().is_dir()) {
        let key = d.file_name().to_string_lossy().into_owned();
        let Ok(Some(m)) = manifest::Manifest::load(&state, &key) else {
            continue;
        };
        if m.state != manifest::State::Installed || m.entries.is_empty() || !m.install_root.is_dir()
        {
            continue;
        }
        let scanned = scan::scan(&m.install_root, m.process.as_deref());
        if let Some(ac) = scanned.anti_cheat.first() {
            let title = m.title.or(m.process).unwrap_or(key);
            found.push((title, ac.name.clone()));
        }
    }
    found.sort();
    found
}

/// Restore every game AI Graphics changed ([`restore`]), as before removing
/// Big Game Mode: each game's title and how it went, an error when anything
/// of Big Game Mode's is left, a file behind a link and the game's own setting
/// included. An apply that
/// did not finish is undone too. A game that runs is left as it is (and
/// said), and so is a record that does not load, or does not name its game's
/// process and folder the way its key does. Empty only when no game has a
/// record.
#[must_use]
pub fn restore_all() -> Vec<(String, anyhow::Result<Restoration>)> {
    restore_all_in(&state_dir(), &|target| restore(target, Changed::Leave))
}

/// The manifest of `key`, read again after any change under way when there is
/// none: an update takes the files out and records the new ones a moment
/// later.
fn settled_manifest(state: &Path, key: &str) -> anyhow::Result<Option<manifest::Manifest>> {
    if let Some(m) = manifest::Manifest::load(state, key)? {
        return Ok(Some(m));
    }
    let _lock = transaction::lock(state, key)?;
    manifest::Manifest::load(state, key)
}

fn restore_all_in(
    state: &Path,
    restore: &dyn Fn(&Target) -> anyhow::Result<Restoration>,
) -> Vec<(String, anyhow::Result<Restoration>)> {
    let keys = || -> std::io::Result<std::collections::BTreeSet<String>> {
        Ok(std::fs::read_dir(state)?
            .flatten()
            .filter(|d| d.path().is_dir())
            .map(|d| d.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect())
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    // Listed again after each game: an update under way records a moved game
    // under its new folder's key.
    loop {
        let key = match keys() {
            Ok(keys) => match keys.difference(&seen).next() {
                Some(key) => key.clone(),
                None => return out,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return out,
            Err(e) => {
                out.push((state.display().to_string(), Err(e.into())));
                return out;
            }
        };
        seen.insert(key.clone());
        let m = match settled_manifest(state, &key) {
            Ok(Some(m)) => m,
            Ok(None) => continue,
            Err(e) => {
                let process = manifest::Manifest::peek(state, &key).and_then(|(p, _)| p);
                out.push((process.unwrap_or(key), Err(e)));
                continue;
            }
        };
        let not_named = |key: &str| {
            UserError::with(
                N_(
                    "its record (%s) does not name the game's process and folder; restore it from the game's AI Graphics page",
                ),
                [key],
            )
        };
        let Some(process) = m.process else {
            out.push((
                m.title.unwrap_or_else(|| key.clone()),
                Err(not_named(&key).into()),
            ));
            continue;
        };
        let target = Target {
            name: m.title.unwrap_or_else(|| process.clone()),
            process,
            app_id: key.strip_prefix("steam-").map(str::to_owned),
            install_root: m.install_root,
        };
        if record_key(state, &target) != key {
            out.push((target.name, Err(not_named(&key).into())));
            continue;
        }
        let done = restore(&target).and_then(nothing_left);
        out.push((target.name, done));
    }
}

/// [`restore`], as one result: the files' outcomes, or an error that also
/// says when the files were put back and only the game's own setting was
/// not.
///
/// # Errors
/// As [`restore`], and when a file behind a link or the game's own settings
/// are left.
pub fn remove(target: &Target) -> anyhow::Result<Vec<transaction::FileOutcome>> {
    let state = state_dir();
    let done = locked(&state, target, || remove_in(&state, &is_running, target));
    tidy_cache(&state, &optiscaler::cache_dir());
    done
}

fn remove_in(
    state: &Path,
    running: Running<'_>,
    target: &Target,
) -> anyhow::Result<Vec<transaction::FileOutcome>> {
    Ok(nothing_left(restore_in(state, running, target, Changed::Leave)?)?.files)
}

/// `done`, or an error when a file or the game's own settings are still to put
/// back.
fn nothing_left(done: Restoration) -> anyhow::Result<Restoration> {
    let behind_links = done.behind_links();
    let why = if !behind_links.is_empty() {
        text::Text::with(BEHIND_LINKS, [behind_links])
    } else if let Some(why) = done.settings_error {
        text::Text::with(
            N_(
                "the game's files were put back, but its own setting could not be (%s); Restore tries it again",
            ),
            [why],
        )
    } else {
        return Ok(done);
    };
    Err(transaction::with_copies(why, kept_copies(&done.files)).into())
}

/// The copies kept of `files`.
fn kept_copies(files: &[transaction::FileOutcome]) -> impl Iterator<Item = &Path> {
    use transaction::FileOutcome;
    files.iter().filter_map(|o| match o {
        FileOutcome::KeptChanged(_, copy) => copy.as_deref(),
        FileOutcome::EditedCopyKept(_, copy)
        | FileOutcome::ChangedCopyKept(_, copy)
        | FileOutcome::OriginalKept(_, copy) => Some(copy),
        FileOutcome::Removed(_)
        | FileOutcome::Restored(_)
        | FileOutcome::WasMissing(_)
        | FileOutcome::Unreachable(_) => None,
    })
}

/// Put back files that are missing (a game update, a file check by Steam), and
/// with [`Changed::Replace`] those another program changed,
/// from the cache and the configured copy kept while installed — not in a
/// game that shows anti-cheat now, or that the game list blocks: there,
/// Restore is what is left to do.
///
/// # Errors
/// Returns an error if nothing is installed, the game is running or may not
/// be injected into now, or a file cannot be restored.
pub fn repair(target: &Target, changed: Changed) -> anyhow::Result<Repaired> {
    change(target, |env| repair_in(env, target, changed))
}

/// The binaries installed in `target` that are neither the ones placed there
/// nor the ones those replaced: what a Restore or a Repair asks about before
/// it replaces them.
#[must_use]
pub fn changed_files(target: &Target) -> Vec<PathBuf> {
    let state = state_dir();
    installed_manifest(&state, target).map_or_else(|_| Vec::new(), |m| transaction::replaceable(&m))
}

fn repair_in(env: &Env, target: &Target, changed: Changed) -> anyhow::Result<Repaired> {
    let (state, cache) = (env.state, env.cache);
    ensure_closed(env.running, target)?;
    let m = installed_manifest(state, target)?;
    if let Some(veto) = injection_veto(target, env.db) {
        return Err(UserError::plain(N_(
            "Repair puts nothing back in this game now; Restore Game Graphics removes what Big Game Mode placed",
        ))
        .caused_by(veto)
        .into());
    }
    // The files of the version that is installed, not of whatever version a
    // profile would get today: their hashes are what the manifest checks.
    let cached = optiscaler::fetch(cache, &versions::for_installed(cache, &m.source)?)?;
    ensure_closed(env.running, target)?;
    let staging = state.join(&m.game_key).join("staging");
    // Every entry's source: the configured ini from staging, the proxy from
    // OptiScaler.dll, the rest by name from the release. The hashes in the
    // manifest decide whether each is the right file.
    let payload: Vec<transaction::PlannedFile> = m
        .entries
        .iter()
        .map(|e| {
            let name = e
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let source = if name.eq_ignore_ascii_case("OptiScaler.ini") {
                staging.join("OptiScaler.ini")
            } else if scan::PROXY_SLOTS.contains(&name.to_ascii_lowercase().as_str()) {
                cached.dir.join("OptiScaler.dll")
            } else {
                // The release spells its files its own way; the game's copy
                // may be in another case.
                cached
                    .files
                    .keys()
                    .find(|f| f.eq_ignore_ascii_case(&name))
                    .map_or_else(|| cached.dir.join(&name), |f| cached.dir.join(f))
            };
            transaction::PlannedFile {
                path: e.path.clone(),
                source,
                kind: e.kind,
            }
        })
        .collect();
    transaction::repair_files(state, &m, &payload, changed)
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "moves what the tests move")]
mod tests {
    use super::*;

    #[test]
    fn selected_configured_loaded_and_active_are_told_apart() {
        let base = ChoiceFacts {
            blocked: false,
            pending_changes: false,
            installed: None,
            needs_files: true,
            launch_option_only: false,
            launch_option_set: false,
            provider_loaded: None,
            upgrade_env: None,
        };
        assert_eq!(choice_state_of(base), ChoiceState::Selected);
        let installed = |stage| ChoiceFacts {
            installed: Some(stage),
            ..base
        };
        assert_eq!(
            choice_state_of(installed(RuntimeStage::Waiting)),
            ChoiceState::Configured
        );
        assert_eq!(
            choice_state_of(installed(RuntimeStage::Loaded)),
            ChoiceState::Loaded
        );
        assert_eq!(
            choice_state_of(installed(RuntimeStage::Active)),
            ChoiceState::Active
        );
        assert_eq!(
            choice_state_of(installed(RuntimeStage::Failed)),
            ChoiceState::Failed
        );
        // A changed choice over an install is pending, whatever runs.
        let pending = ChoiceFacts {
            pending_changes: true,
            ..installed(RuntimeStage::Active)
        };
        assert_eq!(choice_state_of(pending), ChoiceState::Selected);
        // Installed, and the choice needs none of it: Restore, not Apply.
        let not_needed = ChoiceFacts {
            needs_files: false,
            ..installed(RuntimeStage::Active)
        };
        assert_eq!(choice_state_of(not_needed), ChoiceState::NeedsRestore);
        let nothing = ChoiceFacts {
            needs_files: false,
            ..base
        };
        assert_eq!(choice_state_of(nothing), ChoiceState::NothingToApply);
        let blocked = ChoiceFacts {
            blocked: true,
            ..pending
        };
        assert_eq!(choice_state_of(blocked), ChoiceState::Blocked);
    }

    #[test]
    fn the_fsr4_launch_option_is_active_only_when_the_game_shows_it() {
        let option = ChoiceFacts {
            blocked: false,
            pending_changes: false,
            installed: None,
            needs_files: false,
            launch_option_only: true,
            launch_option_set: false,
            provider_loaded: None,
            upgrade_env: None,
        };
        assert_eq!(choice_state_of(option), ChoiceState::Selected);
        let set = ChoiceFacts {
            launch_option_set: true,
            ..option
        };
        assert_eq!(choice_state_of(set), ChoiceState::Configured);
        let running = |loaded, env| ChoiceFacts {
            provider_loaded: Some(loaded),
            upgrade_env: env,
            ..set
        };
        // Both halves of the evidence, or not active.
        assert_eq!(
            choice_state_of(running(true, Some(true))),
            ChoiceState::Active
        );
        assert_eq!(choice_state_of(running(true, None)), ChoiceState::Loaded);
        assert_eq!(
            choice_state_of(running(true, Some(false))),
            ChoiceState::Failed
        );
        assert_eq!(
            choice_state_of(running(false, Some(true))),
            ChoiceState::Failed
        );
    }
    use crate::graphics::manifest::FileKind;
    use crate::graphics::transaction::{Game, PlannedFile, apply};

    #[test]
    fn a_game_with_optiscaler_installed_gets_no_second_upscaler() {
        let dir = tempfile::tempdir().unwrap();
        let (state, game) = (dir.path().join("state"), dir.path().join("game"));
        std::fs::create_dir_all(&game).unwrap();
        let settings = dir.path().join("settings");
        assert!(launch_disables(&state, &settings, "SOTTR.exe").is_empty());
        let src = dir.path().join("dxgi");
        std::fs::write(&src, b"x").unwrap();
        apply(
            &state,
            &Game {
                key: "steam-750920",
                root: &game,
                process: Some("SOTTR.exe"),
                title: None,
            },
            manifest::Source::default(),
            &[PlannedFile {
                path: "dxgi.dll".into(),
                source: src,
                kind: FileKind::Binary,
            }],
            &[],
        )
        .unwrap();
        assert_eq!(
            launch_disables(&state, &settings, "sottr.exe"),
            [rules::Tech::GamescopeUpscaling, rules::Tech::WineFsr]
        );
        assert!(launch_disables(&state, &settings, "other.exe").is_empty());

        // OptiScaler's frame generation chosen: lsfg-vk goes too, found under
        // the name the game was saved as whatever the launch spells it.
        let mut chosen = crate::game_settings::GameSettings::default();
        chosen.ai_graphics.mode = config::Mode::Advanced;
        chosen.ai_graphics.frame_generation = config::FrameGeneration::OptiScaler;
        chosen.ai_graphics.experimental = true;
        crate::game_settings::save_to(&settings, "SOTTR.exe", &chosen).unwrap();
        assert!(launch_disables(&state, &settings, "sottr.exe").contains(&rules::Tech::LsfgVk));
    }

    #[test]
    fn a_different_choice_is_a_pending_change_and_the_same_one_is_not() {
        use crate::graphics::optiscaler::{Api, FrameGen, Input, Options, Output};
        let o = Options {
            proxy: "dxgi.dll".into(),
            api: Api::Dx12,
            input: Input::Xess,
            output: Output::Fsr,
            frame_gen: FrameGen::Off,
            nvidia: false,
            dlss: false,
            game_xess: false,
        };
        let entry = |p: &str| manifest::Entry {
            path: p.into(),
            sha256: String::new(),
            kind: manifest::FileKind::Binary,
            replaced: None,
        };
        let mut m = manifest::Manifest {
            schema: manifest::SCHEMA,
            game_key: "steam-1".into(),
            process: None,
            title: None,
            install_root: "/g".into(),
            source: manifest::Source::default(),
            started_at: 0,
            state: manifest::State::Installed,
            entries: [
                "dxgi.dll",
                "OptiScaler.ini",
                "amd_fidelityfx_dx12.dll",
                "amd_fidelityfx_upscaler_dx12.dll",
            ]
            .into_iter()
            .map(entry)
            .collect(),
            created_dirs: vec![],
            generated: vec![],
            previous: None,
            settings: vec![],
        };
        let staged = optiscaler::ini_settings(&o)
            .into_iter()
            .fold(String::new(), |t, (s, k, v)| {
                optiscaler::set_ini(&t, s, k, &v)
            });
        assert!(!differs(&m, &staged, &o), "what is installed");

        // Frame generation chosen: one more file, other settings.
        let fg = Options {
            frame_gen: FrameGen::OptiFgFsr,
            ..o.clone()
        };
        assert!(differs(&m, &staged, &fg));
        m.entries
            .push(entry("amd_fidelityfx_framegeneration_dx12.dll"));
        assert!(
            differs(&m, &staged, &fg),
            "same files, the ini still says off"
        );

        // XeSS as the output instead of FSR: other files.
        m.entries.pop();
        let xess = Options {
            output: Output::Xess,
            ..o
        };
        assert!(differs(&m, &staged, &xess));
    }

    #[test]
    fn optiscaler_frame_generation_on_in_the_game_turns_lsfg_off_for_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let (state, game) = (dir.path().join("state"), dir.path().join("game"));
        std::fs::create_dir_all(&game).unwrap();
        let ini = dir.path().join("OptiScaler.ini");
        std::fs::write(&ini, "[FrameGen]\nEnabled=false\n").unwrap();
        apply(
            &state,
            &Game {
                key: "steam-1",
                root: &game,
                process: Some("Game.exe"),
                title: None,
            },
            manifest::Source::default(),
            &[PlannedFile {
                path: "OptiScaler.ini".into(),
                source: ini,
                kind: FileKind::Config,
            }],
            &[],
        )
        .unwrap();
        // Not chosen in the settings (there are none)…
        let settings = dir.path().join("settings");
        assert!(!launch_disables(&state, &settings, "Game.exe").contains(&rules::Tech::LsfgVk));
        // …but switched on later from OptiScaler's overlay, which writes the ini.
        std::fs::write(game.join("OptiScaler.ini"), "[FrameGen]\nEnabled=true\n").unwrap();
        assert!(launch_disables(&state, &settings, "Game.exe").contains(&rules::Tech::LsfgVk));
    }

    /// A release in `cache`, unpacked and recorded as `fetch` leaves it:
    /// what install, update and repair read, with no network.
    fn cached_release(cache: &Path, version: &str) -> optiscaler::Release {
        let release = optiscaler::Release {
            tag: format!("v{version}"),
            version: version.into(),
            asset: format!("Optiscaler_{version}.7z"),
            sha256: manifest::sha256_bytes(version.as_bytes()),
            size: 1,
            published: String::new(),
        };
        let dir = cache.join(version).join("files");
        std::fs::create_dir_all(&dir).unwrap();
        let mut files = std::collections::BTreeMap::new();
        for (name, bytes) in [
            ("OptiScaler.dll", format!("MZ optiscaler {version}")),
            (
                "OptiScaler.ini",
                "[Upscalers]\nDx12Upscaler=auto\n\n[Menu]\nScale=auto\n".to_owned(),
            ),
            ("amd_fidelityfx_dx12.dll", format!("MZ ffx {version}")),
            (
                "amd_fidelityfx_upscaler_dx12.dll",
                format!("MZ upscaler {version}"),
            ),
        ] {
            std::fs::write(dir.join(name), &bytes).unwrap();
            files.insert(name.to_owned(), manifest::sha256_bytes(bytes.as_bytes()));
        }
        let c = optiscaler::Cached {
            release: release.clone(),
            dir,
            url: release.url(),
            downloaded_at: 0,
            files,
        };
        std::fs::write(
            cache.join(version).join("release.json"),
            serde_json::to_string(&c).unwrap(),
        )
        .unwrap();
        release
    }

    /// A Steam game in `dir`, with its executable.
    fn steam_game(dir: &Path, folder: &str) -> Target {
        let root = dir.join(folder);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Game.exe"), b"MZ game").unwrap();
        Target {
            name: "Game".into(),
            process: "Game.exe".into(),
            app_id: Some("4242".into()),
            install_root: root,
        }
    }

    fn optiscaler_plan() -> plan::Plan {
        use crate::graphics::optiscaler::{Api, FrameGen, Input, Options, Output};
        plan::Plan {
            standing: plan::Standing::Recommended,
            backend: backend::Backend::OptiScaler,
            frame_generation: plan::FrameGenPlan::Off,
            native_action: None,
            summary: text::Text::raw(""),
            steps: vec![],
            optiscaler: Some(Options {
                proxy: "dxgi.dll".into(),
                api: Api::Dx12,
                input: Input::Xess,
                output: Output::Fsr,
                frame_gen: FrameGen::Off,
                nvidia: false,
                dlss: false,
                game_xess: false,
            }),
            files: vec![],
            disable: vec![],
            problems: vec![],
        }
    }

    struct Setup {
        _dir: tempfile::TempDir,
        state: PathBuf,
        cache: PathBuf,
        db: gamedb::GameDb,
        game: Target,
        v1: optiscaler::Release,
    }

    /// A game with release 1.0.0 installed in it.
    fn installed_game() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let (state, cache) = (dir.path().join("state"), dir.path().join("cache"));
        let v1 = cached_release(&cache, "1.0.0");
        let game = steam_game(dir.path(), "library/Game");
        let db = gamedb::GameDb::from_texts(None);
        let s = Setup {
            _dir: dir,
            state,
            cache,
            db,
            game,
            v1,
        };
        s.install(&s.game).unwrap();
        assert!(s.game.install_root.join("dxgi.dll").is_file());
        s
    }

    fn closed(_: &Target) -> bool {
        false
    }

    fn pinned() -> config::VersionPolicy {
        config::VersionPolicy::Pinned("1.0.0".into())
    }

    impl Setup {
        /// A change to a game that is not running.
        fn env(&self) -> Env<'_> {
            Env {
                state: &self.state,
                cache: &self.cache,
                db: &self.db,
                running: &closed,
            }
        }

        fn install(&self, game: &Target) -> anyhow::Result<Installed> {
            install_in(&self.env(), game, &optiscaler_plan(), &pinned(), &[])
        }

        /// Each change that puts files in the game, tried with `env`, as its
        /// name and what it answered.
        fn placing(&self, env: &Env) -> Vec<(&'static str, anyhow::Result<()>)> {
            let (plan, version) = (optiscaler_plan(), pinned());
            let v2 = cached_release(&self.cache, "2.0.0");
            let install = install_in(env, &self.game, &plan, &version, &[]).map(drop);
            let leave = Changed::Leave;
            let reinstall = reinstall_in(env, &self.game, &plan, &version, leave).map(drop);
            let update = update_in(env, &self.game, &plan, &v2, leave).map(drop);
            let repair = repair_in(env, &self.game, Changed::Leave).map(drop);
            vec![
                ("install", install),
                ("reinstall", reinstall),
                ("update", update),
                ("repair", repair),
            ]
        }

        /// Every file in the game's folder, with what is in it.
        fn files(&self) -> std::collections::BTreeMap<String, Vec<u8>> {
            std::fs::read_dir(&self.game.install_root)
                .unwrap()
                .flatten()
                .filter(|e| e.path().is_file())
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    (name, std::fs::read(e.path()).unwrap())
                })
                .collect()
        }
    }

    #[test]
    fn a_running_game_is_not_changed() {
        let s = installed_game();
        let before = s.files();
        let running = |_: &Target| true;
        let env = Env {
            running: &running,
            ..s.env()
        };
        let mut done = s.placing(&env);
        done.push((
            "restore",
            restore_in(&s.state, &running, &s.game, Changed::Leave).map(drop),
        ));
        done.push((
            "the game's setting",
            switch_game_setting_on_again_in(&s.state, &running, &s.game).map(drop),
        ));
        for (name, result) in done {
            let err = result.expect_err(name);
            assert!(format!("{err:#}").contains("running"), "{name}: {err:#}");
        }
        assert_eq!(s.files(), before);
        // Nothing installed yet: the same.
        restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        let before = s.files();
        let plan = optiscaler_plan();
        assert!(install_in(&env, &s.game, &plan, &pinned(), &[]).is_err());
        assert_eq!(s.files(), before);
    }

    #[test]
    fn a_game_started_during_the_download_is_not_changed() {
        let s = installed_game();
        let v2 = cached_release(&s.cache, "2.0.0");
        std::fs::remove_file(s.game.install_root.join("dxgi.dll")).unwrap();
        let before = s.files();
        // Closed when first asked, running after that.
        let asked = std::cell::Cell::new(false);
        let started = |_: &Target| asked.replace(true);
        let env = Env {
            running: &started,
            ..s.env()
        };
        let plan = optiscaler_plan();
        assert!(update_in(&env, &s.game, &plan, &v2, Changed::Leave).is_err());
        asked.set(false);
        assert!(repair_in(&env, &s.game, Changed::Leave).is_err());
        asked.set(false);
        assert!(reinstall_in(&env, &s.game, &plan, &pinned(), Changed::Leave).is_err());
        assert_eq!(s.files(), before);
        restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        let before = s.files();
        asked.set(false);
        assert!(install_in(&env, &s.game, &plan, &pinned(), &[]).is_err());
        assert_eq!(s.files(), before);
    }

    #[test]
    fn nothing_is_placed_in_a_protected_game() {
        use std::os::unix::fs::PermissionsExt;
        let s = installed_game();
        // What a repair would put back.
        std::fs::remove_file(s.game.install_root.join("dxgi.dll")).unwrap();
        let before = s.files();
        let refused = |s: &Setup, why: &str| {
            for (name, result) in s.placing(&s.env()) {
                let err = result.expect_err(name);
                assert!(format!("{err:#}").contains(why), "{name}: {err:#}");
            }
            assert_eq!(s.files(), before, "{why}");
        };
        let anti_cheat = s.game.install_root.join("EasyAntiCheat");
        std::fs::create_dir(&anti_cheat).unwrap();
        refused(&s, "Easy Anti-Cheat");
        std::fs::remove_dir(&anti_cheat).unwrap();
        // A folder that cannot be looked into.
        let shut = s.game.install_root.join("shut");
        std::fs::create_dir(&shut).unwrap();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        refused(&s, "cannot be read");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();
        // None of it left: the game was only ever refused for those.
        repair_in(&s.env(), &s.game, Changed::Leave).unwrap();
    }

    #[test]
    fn a_folder_too_large_to_read_whole_gets_nothing() {
        let s = installed_game();
        restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        for n in 0..=scan::MAX_ENTRIES {
            std::fs::File::create(s.game.install_root.join(format!("{n}.pak"))).unwrap();
        }
        let err = s.install(&s.game).unwrap_err();
        assert!(format!("{err:#}").contains("too many files"), "{err:#}");
        assert!(!s.game.install_root.join("dxgi.dll").exists());
    }

    #[test]
    fn an_empty_plan_leaves_the_installed_files() {
        let s = installed_game();
        let before = s.files();
        let empty = plan::Plan {
            optiscaler: None,
            ..optiscaler_plan()
        };
        assert!(reinstall_in(&s.env(), &s.game, &empty, &pinned(), Changed::Leave).is_err());
        assert_eq!(s.files(), before);
    }

    /// A game of another launcher, with its executable, in a new `folder`.
    fn other_game(s: &Setup, folder: &str) -> Target {
        Target {
            app_id: None,
            ..steam_game(s.state.parent().unwrap(), folder)
        }
    }

    #[test]
    fn a_moved_game_of_another_launcher_keeps_its_record() {
        let s = installed_game();
        let game = other_game(&s, "heroic/Game");
        std::fs::write(game.install_root.join("dxgi.dll"), b"the game's own").unwrap();
        s.install(&game).unwrap();
        let moved = Target {
            install_root: game.install_root.with_file_name("Moved"),
            ..game.clone()
        };
        std::fs::rename(&game.install_root, &moved.install_root).unwrap();
        assert_ne!(game.key(), moved.key());
        assert_eq!(record_key(&s.state, &moved), game.key());
        // Another game of that process, or a new copy without the files, does
        // not take the record.
        let other = Target {
            name: "Another".into(),
            ..moved.clone()
        };
        assert_eq!(record_key(&s.state, &other), other.key());
        let fresh = other_game(&s, "fresh/Game");
        assert_eq!(record_key(&s.state, &fresh), fresh.key());
        // Nor does one left with a gone game's settings alone.
        let mut settings_only = manifest::Manifest::load(&s.state, &s.game.key())
            .unwrap()
            .unwrap();
        settings_only.game_key = "gone".into();
        settings_only.install_root = game.install_root.with_file_name("Gone");
        settings_only.entries.clear();
        settings_only.save(&s.state).unwrap();
        assert_eq!(record_key(&s.state, &fresh), fresh.key());

        // A second Apply finds what is installed, and does not take it for
        // the game's own.
        assert!(s.install(&moved).is_err());
        std::fs::remove_file(moved.install_root.join("OptiScaler.ini")).unwrap();
        repair_in(&s.env(), &moved, Changed::Leave).unwrap();
        // Followed and saved so, it is still found, by restore_all too.
        let m = manifest::Manifest::load(&s.state, &game.key())
            .unwrap()
            .unwrap();
        assert!(m.is_for(&moved.install_root));
        assert_eq!(record_key(&s.state, &moved), game.key());
        let plan = optiscaler_plan();
        reinstall_in(&s.env(), &moved, &plan, &pinned(), Changed::Leave).unwrap();
        let done = locked(&s.state, &moved, || {
            restore_in(&s.state, &closed, &moved, Changed::Leave)
        })
        .unwrap();
        assert!(done.settings_error.is_none());
        assert_eq!(
            std::fs::read(moved.install_root.join("dxgi.dll")).unwrap(),
            b"the game's own"
        );
        for key in [game.key(), moved.key()] {
            assert!(manifest::Manifest::load(&s.state, &key).unwrap().is_none());
        }
    }

    #[test]
    fn one_folder_with_and_without_a_steam_id_has_one_record() {
        for recorded_with_id in [true, false] {
            let s = installed_game();
            let with_id = Target {
                app_id: Some("77".into()),
                ..steam_game(s.state.parent().unwrap(), "library/Other")
            };
            let without = Target {
                app_id: None,
                ..with_id.clone()
            };
            let (first, second) = if recorded_with_id {
                (&with_id, &without)
            } else {
                (&without, &with_id)
            };
            std::fs::write(first.install_root.join("dxgi.dll"), b"the game's own").unwrap();
            assert_eq!(record_key(&s.state, second), second.key());
            s.install(first).unwrap();
            assert_eq!(record_key(&s.state, second), first.key());
            assert!(s.install(second).is_err());
            restore_in(&s.state, &closed, second, Changed::Leave).unwrap();
            assert_eq!(
                std::fs::read(first.install_root.join("dxgi.dll")).unwrap(),
                b"the game's own"
            );
            // The Steam game beside it is another one.
            assert_eq!(record_key(&s.state, &s.game), s.game.key());
        }
    }

    #[test]
    fn a_library_not_mounted_keeps_its_record() {
        let s = installed_game();
        let base = s.state.parent().unwrap();
        let game = Target {
            app_id: Some("77".into()),
            ..steam_game(base, "drive/common/Game")
        };
        s.install(&game).unwrap();
        let copy = Target {
            install_root: steam_game(base, "library/Copy").install_root,
            ..game.clone()
        };
        std::fs::rename(base.join("drive"), base.join("unmounted")).unwrap();
        assert!(restore_in(&s.state, &closed, &copy, Changed::Leave).is_err());
        std::fs::rename(base.join("unmounted"), base.join("drive")).unwrap();
        restore_in(&s.state, &closed, &game, Changed::Leave).unwrap();
        assert!(!game.install_root.join("dxgi.dll").exists());

        // Moved there with its files, and the old library gone since.
        s.install(&game).unwrap();
        std::fs::remove_dir_all(&copy.install_root).unwrap();
        std::fs::rename(&game.install_root, &copy.install_root).unwrap();
        std::fs::remove_dir_all(base.join("drive")).unwrap();
        restore_in(&s.state, &closed, &copy, Changed::Leave).unwrap();
        assert!(!copy.install_root.join("dxgi.dll").exists());
    }

    /// Map `file` into this process, as Wine maps a program, for as long as
    /// the tests run.
    fn map_here(file: &Path) {
        use std::os::fd::AsRawFd;
        let f = std::fs::File::open(file).unwrap();
        // SAFETY: a new read-only mapping of an open file, at an address the
        // kernel chooses; nothing reads it.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                1,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                f.as_raw_fd(),
                0,
            )
        };
        assert_ne!(at, libc::MAP_FAILED);
    }

    fn identity(process: &str) -> crate::running::GameIdentity {
        crate::running::GameIdentity {
            display_name: process.into(),
            steam_app_id: None,
            install_path: None,
            compatdata_path: None,
            pid: std::process::id(),
            process_name: process.into(),
            executable: process.into(),
            runtime: crate::running::Runtime::Wine,
            graphics: crate::running::Graphics::Unknown,
            render_card: None,
            tree: vec![],
        }
    }

    #[test]
    fn a_running_game_of_another_launcher_is_known_by_its_record() {
        let s = installed_game();
        let nowhere = |_: &str| None;
        let game = other_game(&s, "heroic/Game");
        // The launcher records an Unreal bootstrap; the game runs as another.
        let mut stub = b"BootstrapPackagedGame\0\0".to_vec();
        stub.extend(
            "Proj\\Binaries\\Win64\\Proj-Win64-Shipping.exe\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        std::fs::write(game.install_root.join("Game.exe"), stub).unwrap();
        let bin = game.install_root.join("Proj/Binaries/Win64");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("Proj-Win64-Shipping.exe"), b"MZ").unwrap();
        for name in ["Game.exe", "Proj-Win64-Shipping.exe"] {
            assert_eq!(status_running_in(&s.state, &identity(name), &nowhere), None);
        }
        s.install(&game).unwrap();
        assert!(bin.join("dxgi.dll").is_file());
        // The launcher's record of it can name either.
        let by_the_other = Target {
            process: "Proj-Win64-Shipping.exe".into(),
            ..game.clone()
        };
        assert_eq!(record_key(&s.state, &by_the_other), game.key());
        // Or another program of the same folder.
        let by_a_selector = Target {
            process: "Launcher.exe".into(),
            ..game.clone()
        };
        assert_eq!(record_key(&s.state, &by_a_selector), game.key());
        // A game of that name with no file of this one's is another game.
        assert_eq!(
            status_running_in(&s.state, &identity("Game.exe"), &nowhere),
            None
        );
        map_here(&bin.join("Proj-Win64-Shipping.exe"));
        let settings = s.state.with_file_name("settings");
        for name in ["Game.exe", "proj-win64-shipping.exe"] {
            // This process has not mapped OptiScaler's file.
            assert!(
                matches!(
                    status_running_in(&s.state, &identity(name), &nowhere),
                    Some(runtime::Status::NotDetected | runtime::Status::Starting)
                ),
                "{name}"
            );
            assert!(
                launch_disables(&s.state, &settings, name).contains(&rules::Tech::WineFsr),
                "{name}"
            );
        }
        assert_eq!(
            status_running_in(&s.state, &identity("Else.exe"), &nowhere),
            None
        );
        // Moved since: found in the folder its launcher has now.
        let moved = Target {
            install_root: game.install_root.with_file_name("Moved"),
            ..game.clone()
        };
        std::fs::rename(&game.install_root, &moved.install_root).unwrap();
        let library = |_: &str| Some(moved.clone());
        assert!(
            status_running_in(&s.state, &identity("Proj-Win64-Shipping.exe"), &library).is_some()
        );
    }

    #[test]
    fn restore_all_says_what_it_could_not_put_back() {
        let s = installed_game();
        // An apply cut short, which Restore undoes like any other.
        let key = s.game.key();
        let mut m = manifest::Manifest::load(&s.state, &key).unwrap().unwrap();
        m.state = manifest::State::Applying;
        m.save(&s.state).unwrap();
        // One of a newer format, and one that names no process.
        for (key, extra) in [
            ("steam-7", r#""schema":99,"process":"New.exe""#),
            ("steam-8", r#""schema":1,"title":"Nameless""#),
        ] {
            let p = manifest::Manifest::path(&s.state, key);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(
                p,
                format!(
                    r#"{{{extra},"game_key":"{key}","install_root":"/g","source":{{"component":"optiscaler","version":"1","url":null,"archive_sha256":null}},"started_at":0,"state":"installed","entries":[]}}"#
                ),
            )
            .unwrap();
        }
        // One whose game's own setting cannot be put back: its registry is a
        // folder.
        let stuck = Target {
            app_id: Some("5".into()),
            name: "Stuck".into(),
            ..steam_game(s.state.parent().unwrap(), "library/Stuck")
        };
        let mut m = s.install(&stuck).unwrap().manifest;
        let reg = s.state.with_file_name("pfx").join("user.reg");
        std::fs::create_dir_all(&reg).unwrap();
        m.settings = vec![ingame::SettingChange {
            file: reg,
            key: r"Software\Game".into(),
            value: "XESS".into(),
            set: 3,
            original: Some(0),
        }];
        m.save(&s.state).unwrap();

        let results = restore_all_in(&s.state, &|t| {
            restore_in(&s.state, &closed, t, Changed::Leave)
        });
        let mut got: Vec<(&str, bool)> = results
            .iter()
            .map(|(name, r)| (name.as_str(), r.is_ok()))
            .collect();
        got.sort_unstable();
        assert_eq!(
            got,
            [
                ("Game", true),
                ("Nameless", false),
                ("New.exe", false),
                ("Stuck", false)
            ]
        );
        assert!(!s.game.install_root.join("dxgi.dll").exists());
        assert!(!stuck.install_root.join("dxgi.dll").exists());
        // Nothing has a record: nothing to say.
        let none = s.state.with_file_name("none");
        assert!(restore_all_in(&none, &|_| unreachable!()).is_empty());
    }

    #[test]
    fn a_file_behind_a_link_is_not_called_restored() {
        let done = |files| Restoration {
            files,
            ..Restoration::default()
        };
        let behind = transaction::FileOutcome::Unreachable("bin/dxgi.dll".into());
        let copied = transaction::FileOutcome::EditedCopyKept("a.ini".into(), "/kept/a.ini".into());
        assert!(!done(vec![behind.clone()]).is_complete());
        let err = nothing_left(done(vec![behind, copied])).unwrap_err();
        assert!(err.to_string().contains("bin/dxgi.dll"), "{err}");
        assert!(err.to_string().contains("/kept/a.ini"), "{err}");
        let kept = transaction::FileOutcome::KeptChanged("dxgi.dll".into(), None);
        assert!(nothing_left(done(vec![kept])).is_ok());
    }

    #[test]
    fn a_record_written_meanwhile_is_restored_too() {
        let s = installed_game();
        let other = other_game(&s, "heroic/Game");
        let results = restore_all_in(&s.state, &|t| {
            if *t == s.game {
                s.install(&other).unwrap();
            }
            restore_in(&s.state, &closed, t, Changed::Leave)
        });
        assert_eq!(results.len(), 2);
        assert!(!other.install_root.join("dxgi.dll").exists());
    }

    #[test]
    fn a_game_between_two_versions_is_not_passed_over() {
        let s = installed_game();
        let key = s.game.key();
        let m = manifest::Manifest::load(&s.state, &key).unwrap().unwrap();
        manifest::Manifest::delete(&s.state, &key).unwrap();
        // An update holds the lock with the old files out and the new ones not
        // recorded yet.
        let lock = transaction::lock(&s.state, &key).unwrap();
        std::thread::scope(|scope| {
            let read = scope.spawn(|| settled_manifest(&s.state, &key).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(50));
            m.save(&s.state).unwrap();
            drop(lock);
            assert!(read.join().unwrap().is_some());
        });
    }

    #[test]
    fn a_release_a_change_is_using_stays_in_the_cache() {
        let s = installed_game();
        cached_release(&s.cache, "2.0.0");
        let held = optiscaler::hold(&s.cache).unwrap();
        tidy_cache(&s.state, &s.cache);
        assert!(s.cache.join("2.0.0").is_dir());
        drop(held);
        // A process another test starts can share the lock for an instant.
        for _ in 0..200 {
            tidy_cache(&s.state, &s.cache);
            if !s.cache.join("2.0.0").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!s.cache.join("2.0.0").exists());
        assert!(s.cache.join("1.0.0").is_dir());
    }

    #[test]
    fn two_applies_at_once_never_take_ours_for_the_games_original() {
        let dir = tempfile::tempdir().unwrap();
        let (state, cache) = (dir.path().join("state"), dir.path().join("cache"));
        cached_release(&cache, "1.0.0");
        let game = steam_game(dir.path(), "library/Game");
        std::fs::write(game.install_root.join("dxgi.dll"), b"the game's own").unwrap();
        let db = gamedb::GameDb::from_texts(None);
        let plan = optiscaler_plan();
        let version = pinned();
        // A double click: two Apply runs of one game, side by side.
        let done: Vec<bool> = std::thread::scope(|s| {
            let runs: Vec<_> = (0..2)
                .map(|_| {
                    s.spawn(|| {
                        locked(&state, &game, || {
                            let env = Env {
                                state: &state,
                                cache: &cache,
                                db: &db,
                                running: &closed,
                            };
                            install_in(&env, &game, &plan, &version, &[])
                        })
                        .is_ok()
                    })
                })
                .collect();
            runs.into_iter().map(|r| r.join().unwrap()).collect()
        });
        // The second waits, finds the first's install and is refused.
        assert_eq!(done.iter().filter(|ok| **ok).count(), 1, "{done:?}");
        restore_in(&state, &closed, &game, Changed::Leave).unwrap();
        assert_eq!(
            std::fs::read(game.install_root.join("dxgi.dll")).unwrap(),
            b"the game's own"
        );
        assert!(
            manifest::Manifest::load(&state, &game.key())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_game_moved_to_another_library_is_restored_where_it_is_now() {
        let s = installed_game();
        let moved = Target {
            install_root: s.game.install_root.with_file_name("Moved"),
            ..s.game.clone()
        };
        std::fs::rename(&s.game.install_root, &moved.install_root).unwrap();
        let done = restore_in(&s.state, &closed, &moved, Changed::Leave).unwrap();
        assert!(
            done.files
                .iter()
                .all(|o| matches!(o, transaction::FileOutcome::Removed(_)))
        );
        assert!(!moved.install_root.join("dxgi.dll").exists());
        assert!(!s.game.install_root.exists(), "nothing made where it was");
        assert!(
            manifest::Manifest::load(&s.state, &moved.key())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_record_for_another_folder_that_is_still_there_changes_nothing() {
        let s = installed_game();
        // A copy of the game elsewhere, or a record naming a folder that is
        // not this game's: neither is touched.
        let other = Target {
            install_root: s.game.install_root.with_file_name("Copy"),
            ..s.game.clone()
        };
        std::fs::create_dir_all(&other.install_root).unwrap();
        std::fs::write(other.install_root.join("dxgi.dll"), b"the copy's own").unwrap();
        let err = restore_in(&s.state, &closed, &other, Changed::Leave).unwrap_err();
        assert!(
            format!("{err:#}").contains("not this game's folder"),
            "{err:#}"
        );
        assert!(repair_in(&s.env(), &other, Changed::Leave).is_err());
        assert!(s.game.install_root.join("dxgi.dll").is_file());
        assert_eq!(
            std::fs::read(other.install_root.join("dxgi.dll")).unwrap(),
            b"the copy's own"
        );
        let r = record_in(&s.state, &other.key(), &other.install_root);
        assert!(matches!(
            unusable_status(&r),
            Some(runtime::Status::Moved { installed_in }) if installed_in == s.game.install_root
        ));
    }

    #[test]
    fn a_prefix_that_is_gone_does_not_stop_restore() {
        let s = installed_game();
        let key = s.game.key();
        let mut m = manifest::Manifest::load(&s.state, &key).unwrap().unwrap();
        m.settings = vec![ingame::SettingChange {
            file: s.state.with_file_name("compatdata/4242/pfx/user.reg"),
            key: r"Software\Game".into(),
            value: "XESS".into(),
            set: 3,
            original: Some(0),
        }];
        m.save(&s.state).unwrap();
        let done = restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        assert_eq!(done.settings, [ingame::Restored::Gone("XESS".into())]);
        assert!(done.settings_error.is_none());
        assert!(!s.game.install_root.join("dxgi.dll").exists());
        assert!(manifest::Manifest::load(&s.state, &key).unwrap().is_none());
    }

    #[test]
    fn files_are_put_back_even_when_the_games_setting_cannot_be_yet() {
        let s = installed_game();
        let key = s.game.key();
        let prefix = s.state.with_file_name("pfx");
        let reg = prefix.join("user.reg");
        // Unreadable as a registry: a folder where the file should be.
        std::fs::create_dir_all(&reg).unwrap();
        let mut m = manifest::Manifest::load(&s.state, &key).unwrap().unwrap();
        m.settings = vec![ingame::SettingChange {
            file: reg.clone(),
            key: r"Software\Game".into(),
            value: "XESS".into(),
            set: 3,
            original: Some(0),
        }];
        m.save(&s.state).unwrap();
        let done = restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        assert!(done.settings_error.is_some());
        assert!(!done.is_complete());
        assert!(
            !s.game.install_root.join("dxgi.dll").exists(),
            "files put back"
        );
        let left = manifest::Manifest::load(&s.state, &key).unwrap().unwrap();
        assert!(left.settings_only(), "the setting keeps its record");
        assert_eq!(
            runtime::status(Some(&left), None, &|_, _| false, &|_, _| None),
            runtime::Status::SettingsLeft
        );
        // The one-result form says so instead of claiming success.
        let err = remove_in(&s.state, &closed, &s.game).unwrap_err();
        assert!(
            format!("{err:#}").contains("files were put back"),
            "{err:#}"
        );
        // Once the registry can be written, Restore finishes.
        std::fs::remove_dir(&reg).unwrap();
        std::fs::write(
            &reg,
            "WINE REGISTRY Version 2\n\n[Software\\\\Game] 1\n\"XESS\"=dword:00000003\n",
        )
        .unwrap();
        let done = restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        assert_eq!(done.settings, [ingame::Restored::PutBack("XESS".into())]);
        assert!(
            std::fs::read_to_string(&reg)
                .unwrap()
                .contains("\"XESS\"=dword:00000000")
        );
        assert!(manifest::Manifest::load(&s.state, &key).unwrap().is_none());
    }

    #[test]
    fn repair_puts_nothing_back_in_a_game_that_has_anti_cheat_now() {
        let s = installed_game();
        // A game update deletes the proxy and brings Easy Anti-Cheat.
        std::fs::remove_file(s.game.install_root.join("dxgi.dll")).unwrap();
        std::fs::create_dir(s.game.install_root.join("EasyAntiCheat")).unwrap();
        let err = repair_in(&s.env(), &s.game, Changed::Leave).unwrap_err();
        assert!(format!("{err:#}").contains("Easy Anti-Cheat"), "{err:#}");
        assert!(!s.game.install_root.join("dxgi.dll").exists());
        // Listed as blocked: the same.
        std::fs::remove_dir(s.game.install_root.join("EasyAntiCheat")).unwrap();
        let blocked = gamedb::GameDb::from_texts(Some(
            "[[game]]\nsteam_app_id = \"4242\"\nblock = \"crashes\"\n",
        ));
        let env = Env {
            db: &blocked,
            ..s.env()
        };
        assert!(repair_in(&env, &s.game, Changed::Leave).is_err());
        assert!(!s.game.install_root.join("dxgi.dll").exists());
        // Without either, Repair does its job.
        assert_eq!(
            repair_in(&s.env(), &s.game, Changed::Leave).unwrap().placed,
            [PathBuf::from("dxgi.dll")]
        );
    }

    #[test]
    fn an_update_keeps_what_the_user_changed_in_optiscalers_overlay() {
        let s = installed_game();
        let v2 = cached_release(&s.cache, "2.0.0");
        // OptiScaler saves the ini in its own layout, with the user's change.
        let ini = s.game.install_root.join("OptiScaler.ini");
        let text = std::fs::read_to_string(&ini).unwrap();
        std::fs::write(
            &ini,
            text.replace("Scale=auto", "Scale = 1.5")
                .replace("Dx12Upscaler=fsr31", "Dx12Upscaler = xess"),
        )
        .unwrap();
        let plan = optiscaler_plan();
        let done = update_in(&s.env(), &s.game, &plan, &v2, Changed::Leave).unwrap();
        assert_eq!(done.kept_settings, 2);
        let m = done.manifest;
        assert_eq!(m.source.version, "2.0.0");
        assert_eq!(
            m.previous.as_ref().map(|p| p.version.as_str()),
            Some("1.0.0")
        );
        let now = std::fs::read_to_string(&ini).unwrap();
        assert_eq!(
            optiscaler::get_ini(&now, "Menu", "Scale").as_deref(),
            Some("1.5")
        );
        assert_eq!(
            optiscaler::get_ini(&now, "Upscalers", "Dx12Upscaler").as_deref(),
            Some("fsr31"),
            "the choice's own setting is the choice's"
        );
        assert_eq!(
            std::fs::read(s.game.install_root.join("dxgi.dll")).unwrap(),
            b"MZ optiscaler 2.0.0"
        );
        // The staged copy is what was installed: nothing is pending.
        assert!(!pending_in(&s.state, &s.game.key(), &m, &plan));
        // Apply changes keeps the version to go back to.
        let policy = config::VersionPolicy::Pinned("2.0.0".into());
        let again = reinstall_in(&s.env(), &s.game, &plan, &policy, Changed::Leave).unwrap();
        assert_eq!(again.manifest.previous, m.previous);
    }

    #[test]
    fn a_changed_file_is_replaced_only_when_agreed() {
        let s = installed_game();
        let (plan, root) = (optiscaler_plan(), &s.game.install_root);
        restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        std::fs::write(root.join("dxgi.dll"), b"original").unwrap();
        s.install(&s.game).unwrap();
        std::fs::write(root.join("dxgi.dll"), b"reshade").unwrap();
        let before = s.files();
        let v2 = cached_release(&s.cache, "2.0.0");
        let update = |changed| update_in(&s.env(), &s.game, &plan, &v2, changed);
        let reinstall = |changed| reinstall_in(&s.env(), &s.game, &plan, &pinned(), changed);
        for refused in [update(Changed::Leave), reinstall(Changed::Leave)] {
            let err = refused.unwrap_err().to_string();
            assert!(err.contains("dxgi.dll"), "{err}");
        }
        assert_eq!(s.files(), before);

        let done = update(Changed::Replace).unwrap();
        let [original] = kept_copies(&done.taken_out).collect::<Vec<_>>()[..] else {
            panic!("{:?}", done.taken_out)
        };
        assert_eq!(std::fs::read(original).unwrap(), b"original");
        // Nothing changed since: Apply changes asks for no agreement.
        reinstall(Changed::Leave).unwrap();
        restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        assert_eq!(std::fs::read(root.join("dxgi.dll")).unwrap(), b"reshade");
    }

    #[test]
    fn a_folder_that_is_a_link_now_stops_an_update() {
        let s = installed_game();
        let plan = optiscaler_plan();
        let game = other_game(&s, "heroic/Game");
        let bin = game.install_root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::rename(game.install_root.join("Game.exe"), bin.join("Game.exe")).unwrap();
        s.install(&game).unwrap();
        let elsewhere = s.state.with_file_name("elsewhere");
        std::fs::rename(&bin, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &bin).unwrap();
        let v2 = cached_release(&s.cache, "2.0.0");
        assert!(update_in(&s.env(), &game, &plan, &v2, Changed::Replace).is_err());
        let left = manifest::Manifest::load(&s.state, &game.key()).unwrap();
        assert_eq!(left.unwrap().entries.len(), 4);
    }

    #[test]
    fn a_restore_leaves_no_staging_folder_behind() {
        let s = installed_game();
        let folder = s.state.join(s.game.key());
        std::fs::create_dir(folder.join("staging-1-2")).unwrap();
        restore_in(&s.state, &closed, &s.game, Changed::Leave).unwrap();
        assert!(!folder.join("staging").exists());
        assert!(!folder.join("staging-1-2").exists());
    }

    #[test]
    fn a_refused_apply_leaves_the_staged_copy_of_what_is_installed() {
        let s = installed_game();
        let key = s.game.key();
        let staged = s.state.join(&key).join("staging").join("OptiScaler.ini");
        let before = std::fs::read_to_string(&staged).unwrap();
        let cached = optiscaler::fetch(&s.cache, &s.v1).unwrap();
        let mut other = optiscaler_plan().optiscaler.unwrap();
        other.output = optiscaler::Output::Xess;
        // Something is installed: the transaction refuses.
        assert!(apply_release(&s.state, &s.game, &other, &cached, Path::new(""), &[]).is_err());
        assert_eq!(std::fs::read_to_string(&staged).unwrap(), before);
        let left: Vec<_> = std::fs::read_dir(s.state.join(&key))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("staging-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_game_running_under_any_name_is_found_by_what_it_maps() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("Game Folder");
        std::fs::create_dir(&game).unwrap();
        let proc = dir.path().join("proc");
        let dll = format!(
            "7f00-7f10 r-xp 0 08:01 1 {}/dxgi.dll\n",
            std::fs::canonicalize(&game).unwrap().display()
        );
        for (pid, cmdline, maps) in [
            (
                "17",
                "firefox\0",
                "7f00-7f10 r-xp 0 08:01 1 /usr/lib/libc.so.6\n",
            ),
            // A native program with the folder open is not a game under Wine.
            ("18", "/usr/bin/file-roller\0", dll.as_str()),
            (
                "4321",
                "Z:\\games\\Game Folder\\Renamed.EXE\0",
                dll.as_str(),
            ),
        ] {
            std::fs::create_dir_all(proc.join(pid)).unwrap();
            std::fs::write(proc.join(pid).join("cmdline"), cmdline).unwrap();
            std::fs::write(proc.join(pid).join("maps"), maps).unwrap();
        }
        std::fs::create_dir_all(proc.join("self")).unwrap();
        assert_eq!(mapping_process(&proc, &game), Some(4321));
        assert_eq!(mapping_process(&proc, &dir.path().join("other")), None);
    }

    #[test]
    fn a_record_that_does_not_load_still_protects_the_launch_and_blocks_apply() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let p = manifest::Manifest::path(&state, "steam-7");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        // Written by a newer Big Game Mode.
        std::fs::write(
            &p,
            r#"{"schema":99,"game_key":"steam-7","process":"Game.exe","install_root":"/g","source":{"component":"optiscaler","version":"1","url":null,"archive_sha256":null},"started_at":0,"state":"installed","entries":[]}"#,
        )
        .unwrap();
        let settings = dir.path().join("settings");
        assert_eq!(
            launch_disables(&state, &settings, "game.exe"),
            [rules::Tech::GamescopeUpscaling, rules::Tech::WineFsr]
        );
        assert!(installed_processes(&state).contains("game.exe"));
        let r = record_in(&state, "steam-7", Path::new("/g"));
        assert!(matches!(
            unusable_status(&r),
            Some(runtime::Status::Unreadable { .. })
        ));
    }
}
