//! How Turbo stands: one reading for every surface that says so (Home, the
//! tray, Details, the report), from the systems that hold it.
//!
//! What was asked for, whether falcond's service runs, whether falcond itself
//! has answered, and whether it reports a profile for the running game are
//! separate facts. A [`Standing`] keeps them apart and [`Standing::headline`]
//! is the one place that turns them into a claim, so no surface says a
//! profile is applied before falcond does.

use std::path::PathBuf;

use crate::booster::BoosterEngine;
use crate::booster::knob::Knob;
use crate::running::GameIdentity;
use crate::status::FalcondStatus;
use crate::systemd::{Failure, UnitState};
use crate::text::{N_, Text};
use crate::turbo::{BeforeTurbo, WithoutFalcond};

/// How long a game may run before a profile falcond does not report counts
/// as missing: falcond looks for new processes every nine seconds by default.
const SETTLING_SECS: u64 = 20;

/// falcond's service.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Service {
    /// systemd could not be asked.
    Unreadable,
    /// Turbo does without it.
    Without(WithoutFalcond),
    /// It does not run.
    #[default]
    Stopped,
    /// systemd is starting, restarting or stopping it.
    Changing,
    /// It runs.
    Running,
    /// Its last run failed, and why when systemd says.
    Failed(Option<Failure>),
}

impl Service {
    fn of(unit: Option<&UnitState>) -> Self {
        let Some(unit) = unit else {
            return Self::Unreadable;
        };
        if let Some(why) = crate::turbo::without_falcond(unit) {
            return Self::Without(why);
        }
        match unit.active_state.as_str() {
            "active" => Self::Running,
            "failed" => Self::Failed(unit.failure()),
            "activating" | "deactivating" | "reloading" => Self::Changing,
            _ => Self::Stopped,
        }
    }

    /// Why it does not run, when it failed or cannot run here.
    #[must_use]
    pub fn failure(&self) -> Option<&Failure> {
        match self {
            Self::Failed(failure) => failure.as_ref(),
            Self::Without(WithoutFalcond::CannotRun) => Some(&Failure::IllegalInstruction),
            _ => None,
        }
    }
}

/// What a surface may claim about Turbo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Headline {
    /// Turbo is off: nothing is optimized.
    TurboOff,
    /// Turbo is off and something it changed is not back yet
    /// ([`Standing::left`]).
    RestorePending,
    /// falcond's service is between two states.
    Changing,
    /// Turbo is on and no game runs.
    ReadyWaiting,
    /// A game runs and falcond may still be about to apply its profile.
    AwaitingProfile,
    /// Turbo is on and falcond reports a profile for the running game.
    Optimizing,
    /// Turbo is on, a game runs, and falcond reports no profile for it.
    GameWithoutProfile,
    /// A game runs whose own profile falcond has, and falcond is not
    /// applying it ([`ProfileNotApplied`]).
    ProfileNotApplied,
    /// Turbo is on with the general settings only: falcond is not there to
    /// apply profiles.
    Partial(WithoutFalcond),
    /// falcond's service is on and its status has not been seen.
    FalcondSilent,
    /// falcond's service failed.
    FalcondFailed,
    /// Turbo's state could not be read (systemd did not answer).
    TurboUnreadable,
}

/// Turbo, falcond and the running game, read together.
#[derive(Debug, Clone, Default)]
pub struct Standing {
    /// Turbo is on. A guess while [`Service::Unreadable`].
    pub on: bool,
    /// falcond's service.
    pub service: Service,
    /// What the falcond running now says of itself.
    pub falcond: Option<FalcondStatus>,
    /// What Turbo changed that is still changed although it is off.
    pub left: Vec<Text>,
    /// The running game.
    pub game: Option<GameIdentity>,
    /// The game has only just started (`SETTLING_SECS`).
    pub settling: bool,
    /// The profile falcond applied, explained.
    pub profile: AppliedProfile,
    /// The game's own profile, when falcond has one and is not applying it.
    pub profile_not_applied: Option<ProfileNotApplied>,
}

impl Standing {
    /// Read it, with `game` running. Blocking: for a worker thread.
    #[must_use]
    pub fn read(game: Option<GameIdentity>) -> Self {
        let unit = crate::turbo::read_backend();
        let service = Service::of(unit.as_ref());
        let on = unit.as_ref().is_some_and(crate::turbo::is_on);
        let falcond = unit.as_ref().and_then(crate::status::current);
        let left = match service {
            Service::Stopped | Service::Failed(_) => left_changed(),
            Service::Without(_) if !on => left_changed(),
            _ => Vec::new(),
        };
        let mode = falcond.as_ref().map_or("", |s| s.profile_mode.as_str());
        let matched = game.as_ref().and_then(|g| running_profile(g, mode));
        let active = falcond.as_ref().and_then(|s| s.active_profile.as_deref());
        let profile = applied_profile(active, matched.as_ref());
        // Unknown is not "just started": the process may be gone.
        let settling = game
            .as_ref()
            .and_then(|g| crate::running::running_for(g.pid))
            .is_some_and(|secs| secs < SETTLING_SECS);
        let profile_not_applied = game
            .as_ref()
            .zip(matched.as_ref())
            .and_then(|(g, m)| profile_not_applied(g, m, &profile));
        Self {
            on,
            service,
            falcond,
            left,
            game,
            settling,
            profile,
            profile_not_applied,
        }
    }

    /// What may be claimed.
    #[must_use]
    pub fn headline(&self) -> Headline {
        match &self.service {
            Service::Unreadable => return Headline::TurboUnreadable,
            Service::Failed(_) => return Headline::FalcondFailed,
            Service::Changing => return Headline::Changing,
            Service::Without(why) if self.on => return Headline::Partial(*why),
            Service::Without(_) | Service::Stopped | Service::Running => {}
        }
        if !self.on {
            return if self.left.is_empty() {
                Headline::TurboOff
            } else {
                Headline::RestorePending
            };
        }
        if self.falcond.is_none() {
            return Headline::FalcondSilent;
        }
        if self.game.is_none() {
            return Headline::ReadyWaiting;
        }
        let applied = self.profile != AppliedProfile::None;
        match (applied, self.profile_not_applied.is_some()) {
            (true, false) => Headline::Optimizing,
            _ if self.settling => Headline::AwaitingProfile,
            (_, true) => Headline::ProfileNotApplied,
            (false, false) => Headline::GameWithoutProfile,
        }
    }
}

/// What Turbo changed and has not put back, read from what is in force and
/// the records of what was there before. What a record that cannot be read
/// would name is taken as left.
fn left_changed() -> Vec<Text> {
    let mut left: Vec<Text> = match BoosterEngine::in_force() {
        Ok(knobs) => knobs.iter().map(Knob::title_text).collect(),
        Err(e) => {
            tracing::warn!(target: "booster", "what is in force is not known: {e:#}");
            vec![Text::plain(N_("Booster"))]
        }
    };
    let falconds = match BeforeTurbo::load() {
        Ok(before) => before.map_or_else(Vec::new, |before| before.still_left()),
        Err(e) => {
            tracing::warn!(target: "turbo", "the record of what ran before Turbo is unread: {e}");
            vec![Knob::PowerProfile.title_text()]
        }
    };
    // The power profile can be in both.
    for text in falconds {
        if !left.contains(&text) {
            left.push(text);
        }
    }
    left
}

/// falcond's active profile, explained: falcond's generic `Proton` profile
/// is what a Proton game without a profile of its own gets, and the name
/// alone reads as if it were the game's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AppliedProfile {
    /// No profile is active.
    #[default]
    None,
    /// A profile written for this process.
    Own {
        /// The profile's name (the process name).
        name: String,
        /// Where the file is, when it was found.
        path: Option<PathBuf>,
        /// The user's own, as opposed to one falcond ships.
        user: bool,
    },
    /// falcond's generic profile for Proton games.
    GenericProton,
    /// A profile falcond reports under a name no file explains.
    Other(String),
}

/// Classify falcond's `ACTIVE_PROFILE`.
#[must_use]
pub fn applied_profile(
    active: Option<&str>,
    matched: Option<&crate::running::ProfileMatch>,
) -> AppliedProfile {
    match active {
        None | Some("" | "None") => AppliedProfile::None,
        Some("Proton") => AppliedProfile::GenericProton,
        Some(name) => match matched {
            Some(m) if m.name == name => AppliedProfile::Own {
                name: name.to_owned(),
                path: Some(m.path.clone()),
                user: m.user,
            },
            _ => AppliedProfile::Other(name.to_owned()),
        },
    }
}

/// The running game's own falcond profile, which falcond is not applying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileNotApplied {
    /// The profile's name (the game's process name).
    pub name: String,
    /// What the game's main thread renamed itself to (`GameThread`), when
    /// the name no longer looks like the executable's.
    pub renamed_to: Option<String>,
    /// Whether the installed falcond is one that never looks at such a
    /// process: before 2.0.3 it inspects a process only when its thread
    /// name starts with `wine`, holds `.exe`, is cut at 15 characters or is
    /// a profile's name (`couldMatch`, fixed upstream in 2d9b455).
    pub falcond_misses_renamed: bool,
}

/// What a game's main thread is called, when that is no longer its
/// executable's name: the kernel keeps 15 characters of it
/// (`Cyberpunk2077.e`), and Wine names it after the program or the
/// preloader; a game's engine can rename it (`REDengine`: `GameThread`).
#[must_use]
pub fn renamed_main_thread(comm: &str, process_name: &str) -> Option<String> {
    let comm = comm.trim();
    let lower = comm.to_ascii_lowercase();
    let looks_like_exe = comm.is_empty()
        || process_name.to_ascii_lowercase().starts_with(&lower)
        || lower.contains(".exe")
        || lower.starts_with("wine");
    (!looks_like_exe).then(|| comm.to_owned())
}

/// Whether falcond `version` (`2.0.2-2`) predates the 2.0.3 fix that makes
/// it look at processes whose main thread renamed itself.
#[must_use]
pub fn falcond_misses_renamed(version: &str) -> bool {
    let numbers: Vec<u32> = version
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .map_while(|n| n.parse().ok())
        .collect();
    matches!(numbers.as_slice(), [2, 0, patch, ..] if *patch < 3)
        || numbers.first().is_some_and(|major| *major < 2)
}

/// The game's own profile `matched`, when falcond applies another or none.
fn profile_not_applied(
    game: &GameIdentity,
    matched: &crate::running::ProfileMatch,
    applied: &AppliedProfile,
) -> Option<ProfileNotApplied> {
    if matches!(applied, AppliedProfile::Own { name, .. } if *name == matched.name) {
        return None;
    }
    let comm = std::fs::read_to_string(format!("/proc/{}/comm", game.pid)).unwrap_or_default();
    let renamed_to = renamed_main_thread(&comm, &game.process_name);
    let falcond_misses_renamed = renamed_to.is_some()
        && crate::health::package_version(
            std::path::Path::new(crate::health::PACMAN_DB),
            "falcond",
        )
        .is_some_and(|v| falcond_misses_renamed(&v));
    Some(ProfileNotApplied {
        name: matched.name.clone(),
        renamed_to,
        falcond_misses_renamed,
    })
}

/// The falcond profile for a running game: under its own process name, or,
/// for a game started by a launcher stub (Unreal's bootstrap) that runs as
/// another executable, under the name the library gives the game: the
/// stub's, which falcond sees running for as long as the game does.
#[must_use]
pub fn running_profile(game: &GameIdentity, mode: &str) -> Option<crate::running::ProfileMatch> {
    crate::running::matching_profile(&game.process_name, mode).or_else(|| {
        library_key(game)
            .filter(|key| !key.eq_ignore_ascii_case(&game.process_name))
            .and_then(|key| crate::running::matching_profile(&key, mode))
    })
}

/// The profile key the library gives the running game, read once per game
/// process: finding it walks every launcher's records, and a snapshot is
/// taken every few seconds.
fn library_key(game: &GameIdentity) -> Option<String> {
    static CACHE: std::sync::Mutex<Option<(u32, Option<String>)>> = std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().ok()?;
    if let Some((pid, key)) = cache.as_ref()
        && *pid == game.pid
    {
        return key.clone();
    }
    // The running game's own file, through its Wine prefix, before its name:
    // two library games can share a name such as `Game.exe`.
    let key = crate::games::installed_game_for_running(game).map(|g| g.profile_key().to_owned());
    *cache = Some((game.pid, key.clone()));
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> GameIdentity {
        GameIdentity {
            display_name: "Cyberpunk 2077".into(),
            steam_app_id: Some("1091500".into()),
            install_path: None,
            compatdata_path: None,
            pid: 1,
            process_name: "Cyberpunk2077.exe".into(),
            executable: "S:\\x\\Cyberpunk2077.exe".into(),
            runtime: crate::running::Runtime::Proton(String::new()),
            graphics: crate::running::Graphics::Vkd3dProton,
            render_card: None,
            tree: vec![],
        }
    }

    fn running() -> Standing {
        Standing {
            on: true,
            service: Service::Running,
            falcond: Some(FalcondStatus::default()),
            ..Standing::default()
        }
    }

    fn unit(file_state: &str, active_state: &str) -> UnitState {
        UnitState {
            unit_file_state: file_state.into(),
            active_state: active_state.into(),
            sub_state: String::new(),
            invocation: String::new(),
            service: None,
        }
    }

    #[test]
    fn the_service_is_what_systemd_says() {
        for (file, active, service) in [
            ("enabled", "active", Service::Running),
            ("disabled", "inactive", Service::Stopped),
            ("enabled", "failed", Service::Failed(None)),
            // Restarted after a crash: neither off nor on.
            ("enabled", "activating", Service::Changing),
            (
                "not-found",
                "inactive",
                Service::Without(WithoutFalcond::NotInstalled),
            ),
            (
                "masked",
                "inactive",
                Service::Without(WithoutFalcond::Masked),
            ),
            // Masked while it ran: it runs until it is stopped.
            ("masked", "active", Service::Running),
        ] {
            assert_eq!(
                Service::of(Some(&unit(file, active))),
                service,
                "{file} {active}"
            );
        }
        assert_eq!(Service::of(None), Service::Unreadable);
    }

    #[test]
    fn a_profile_is_claimed_only_once_falcond_reports_it() {
        let ready = running();
        assert_eq!(ready.headline(), Headline::ReadyWaiting);
        let silent = Standing {
            falcond: None,
            game: Some(game()),
            ..running()
        };
        assert_eq!(silent.headline(), Headline::FalcondSilent);
        let mut started = Standing {
            game: Some(game()),
            settling: true,
            ..running()
        };
        assert_eq!(started.headline(), Headline::AwaitingProfile);
        started.settling = false;
        assert_eq!(started.headline(), Headline::GameWithoutProfile);
        started.profile = AppliedProfile::GenericProton;
        assert_eq!(started.headline(), Headline::Optimizing);
    }

    #[test]
    fn another_profile_in_place_of_the_games_is_not_a_success() {
        let mut s = Standing {
            game: Some(game()),
            profile: AppliedProfile::GenericProton,
            profile_not_applied: Some(ProfileNotApplied {
                name: "Cyberpunk2077.exe".into(),
                renamed_to: Some("GameThread".into()),
                falcond_misses_renamed: true,
            }),
            settling: true,
            ..running()
        };
        assert_eq!(s.headline(), Headline::AwaitingProfile);
        s.settling = false;
        assert_eq!(s.headline(), Headline::ProfileNotApplied);
        s.profile = AppliedProfile::None;
        assert_eq!(s.headline(), Headline::ProfileNotApplied);
    }

    #[test]
    fn off_with_something_left_is_not_plain_off() {
        let mut s = Standing::default();
        assert_eq!(s.headline(), Headline::TurboOff);
        s.left = vec![Text::plain("Power profile")];
        assert_eq!(s.headline(), Headline::RestorePending);
    }

    #[test]
    fn without_falcond_turbo_is_partial_or_off() {
        let mut s = Standing {
            on: true,
            service: Service::Without(WithoutFalcond::Masked),
            game: Some(game()),
            ..Standing::default()
        };
        assert_eq!(s.headline(), Headline::Partial(WithoutFalcond::Masked));
        s.on = false;
        assert_eq!(s.headline(), Headline::TurboOff);
    }

    #[test]
    fn what_cannot_be_read_is_not_off() {
        let s = Standing {
            service: Service::Unreadable,
            ..Standing::default()
        };
        assert_eq!(s.headline(), Headline::TurboUnreadable);
        let s = Standing {
            service: Service::Changing,
            ..Standing::default()
        };
        assert_eq!(s.headline(), Headline::Changing);
    }

    #[test]
    fn a_main_thread_that_renamed_itself_is_told_apart() {
        // Cyberpunk 2077 under Proton: REDengine renames its main thread.
        assert_eq!(
            renamed_main_thread("GameThread\n", "Cyberpunk2077.exe").as_deref(),
            Some("GameThread")
        );
        // The kernel's 15 characters, Wine's own names: not renamed.
        assert_eq!(
            renamed_main_thread("Cyberpunk2077.e", "Cyberpunk2077.exe"),
            None
        );
        assert_eq!(renamed_main_thread("SOTTR.exe", "SOTTR.exe"), None);
        assert_eq!(renamed_main_thread("wine64-preloade", "Game.exe"), None);
        assert_eq!(renamed_main_thread("", "Game.exe"), None);
    }

    #[test]
    fn falcond_before_2_0_3_misses_a_renamed_game() {
        assert!(falcond_misses_renamed("2.0.2-2"));
        assert!(falcond_misses_renamed("1.9.0-1"));
        assert!(!falcond_misses_renamed("2.0.3-1"));
        assert!(!falcond_misses_renamed("2.0.14-1"));
        assert!(!falcond_misses_renamed("2.1.0-1"));
        assert!(!falcond_misses_renamed("3.0.0-1"));
        assert!(
            !falcond_misses_renamed("unknown"),
            "no claim without a version"
        );
    }

    #[test]
    fn falconds_proton_profile_is_explained_not_shown_as_the_games() {
        assert_eq!(applied_profile(None, None), AppliedProfile::None);
        assert_eq!(applied_profile(Some("None"), None), AppliedProfile::None);
        assert_eq!(
            applied_profile(Some("Proton"), None),
            AppliedProfile::GenericProton
        );
        let m = crate::running::ProfileMatch {
            name: "SOTTR.exe".into(),
            path: "/usr/share/falcond/profiles/user/SOTTR.exe.conf".into(),
            user: true,
        };
        assert_eq!(
            applied_profile(Some("SOTTR.exe"), Some(&m)),
            AppliedProfile::Own {
                name: "SOTTR.exe".into(),
                path: Some(m.path.clone()),
                user: true
            }
        );
        assert_eq!(
            applied_profile(Some("Elsewhere"), Some(&m)),
            AppliedProfile::Other("Elsewhere".into())
        );
    }
}
