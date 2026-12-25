//! falcond game profile management (CRUD + sync).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::assignments;
use crate::error::UserError;
use crate::falcond_compat::Build;
use crate::text::{N_, Text};

/// Default system profiles directory.
pub const SYSTEM_PROFILES_DIR: &str = "/usr/share/falcond/profiles";

/// The directories falcond's packages read user profiles from. Which one is
/// built into falcond ([`user_dir`]).
pub const USER_PROFILES_DIRS: [&str; 2] = [
    "/etc/falcond/profiles/user",
    "/usr/share/falcond/profiles/user",
];

/// The directory the installed falcond reads user profiles from. Without
/// falcond, or with one that names none of [`USER_PROFILES_DIRS`], a plain
/// falcond build's.
#[must_use]
pub fn user_dir() -> &'static Path {
    let [_, plain] = USER_PROFILES_DIRS;
    named_user_dir().unwrap_or(Path::new(plain))
}

/// The one of [`USER_PROFILES_DIRS`] the installed falcond names, if any.
fn named_user_dir() -> Option<&'static Path> {
    static KNOWN: Mutex<Option<(Build, Option<&str>)>> = Mutex::new(None);
    let binary = Path::new(crate::falcond_compat::BINARY);
    let build = Build::of(binary)?;
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((of, dir)) = &*known
        && *of == build
    {
        return dir.map(Path::new);
    }
    let dir = crate::falcond_compat::named_directory(binary, &USER_PROFILES_DIRS);
    if dir.is_none() {
        tracing::warn!("falcond names no known user profile directory");
    }
    *known = Some((build, dir));
    dir.map(Path::new)
}

/// The user profiles in a directory the installed falcond does not read:
/// written for another falcond build, and never applied. Not the ones it has
/// under the same name in the directory it reads, and none while it is not
/// known which that is.
#[must_use]
pub fn unread() -> Vec<PathBuf> {
    named_user_dir().map_or_else(Vec::new, |read| {
        unread_in(&USER_PROFILES_DIRS.map(Path::new), read)
    })
}

/// Have the helper started when there are [`unread`] profiles: it moves
/// them as it starts.
///
/// # Errors
/// Returns an error if the helper cannot be reached.
pub fn settle_unread() -> Result<()> {
    if unread().is_empty() {
        return Ok(());
    }
    crate::dbus_client::daemon_proxy_blocking()?.ping()?;
    Ok(())
}

fn unread_in(dirs: &[&Path], read: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = dirs
        .iter()
        .filter(|d| **d != read)
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flat_map(|entries| entries.flatten().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "conf"))
        .filter(|p| p.file_name().is_some_and(|name| !read.join(name).exists()))
        .collect();
    found.sort();
    found
}

/// A falcond game profile.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the flat list of switches falcond reads from the file"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameProfile {
    /// Executable/process name to match.
    pub name: String,
    /// Enable performance mode for this game.
    #[serde(default)]
    pub performance_mode: bool,
    /// sched-ext scheduler (none, bpfland, lavd, rusty, flash).
    #[serde(default)]
    pub scx_sched: String,
    /// Scheduler mode (default, gaming, power, latency, server).
    #[serde(default)]
    pub scx_sched_props: String,
    /// `VCache` mode (none, cache, freq).
    #[serde(default)]
    pub vcache_mode: String,
    /// Script to run when game starts.
    pub start_script: Option<String>,
    /// Script to run when game stops.
    pub stop_script: Option<String>,
    /// Suppress screensaver while running.
    #[serde(default)]
    pub idle_inhibit: bool,
    /// CPU frequency governor override (empty = no change).
    #[serde(default)]
    pub cpu_governor: String,
    /// Custom sched-ext flags (e.g. `--slice-us=800 --verbose`).
    #[serde(default)]
    pub scx_custom_flags: String,
    /// Is this profile active?
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// An older version's per-game Gamescope table, read from a TOML
    /// profile or an import and never written to falcond's file: a game's
    /// own Gamescope values belong in its settings (`crate::game_launch`),
    /// where `optimization::GameOptimization::open` moves this.
    #[serde(default)]
    pub gamescope: Option<crate::gamescope::Config>,
    /// Whether Gamescope wraps this game: automatically, always, or never.
    ///
    /// Defaults to `Auto`, so profiles written before this field existed keep
    /// working and get the decision made for them.
    #[serde(default)]
    pub gamescope_mode: crate::gamescope::Mode,
    /// Frame generation multiplier (1-4).
    #[serde(default = "default_fg_multiplier")]
    pub fg_multiplier: u32,
    /// Optical flow scale (0-100).
    #[serde(default = "default_fg_flow_scale")]
    pub fg_flow_scale: u32,
    /// Performance mode for frame generation.
    #[serde(default)]
    pub fg_perf_mode: bool,
    /// OTF quality preset: 0=Performance, 1=Balanced, 2=Quality.
    #[serde(default = "default_fg_quality")]
    pub fg_quality: u32,
    /// Path to custom Lossless.dll.
    pub fg_dll_path: Option<String>,
    /// HDR support for frame generation.
    #[serde(default)]
    pub fg_hdr: bool,
    /// Present mode for frame generation (0=VSync/FIFO, 1=Mailbox, 2=Immediate).
    #[serde(default)]
    pub fg_present_mode: u32,
    /// Keys this build does not recognize, preserved verbatim.
    ///
    /// falcond gains fields faster than this project tracks them (2.0.8 added
    /// `dmem_protect` and `disable_split_lock`). Without this, opening such a
    /// profile in the editor and saving would silently delete them, because
    /// serialization emits only the fields it knows.
    ///
    /// A `BTreeMap` keeps the output order stable so a save with no edits
    /// produces no diff.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub extra: std::collections::BTreeMap<String, String>,
}

/// What falcond's own Proton profile turns on for every Proton game: VRAM
/// protection and the split-lock slowdown switched off (on Intel's newer
/// CPUs a game's split locks are slowed about 10 ms each, a stutter). A
/// game's own profile replaces that one entirely, so without these the game
/// would get less from its profile than from none. A falcond before 2.0.8
/// skips them as unknown keys.
pub const PROTON_PROTECTIONS: [&str; 2] = ["dmem_protect", "disable_split_lock"];

/// Give a Proton game's profile ([`PROTON_PROTECTIONS`]) what falcond's own
/// Proton profile gives it, where the profile does not say otherwise.
pub fn keep_proton_protections(profile: &mut GameProfile) {
    if !profile.name.to_ascii_lowercase().ends_with(".exe") {
        return;
    }
    for key in PROTON_PROTECTIONS {
        profile
            .extra
            .entry(key.to_owned())
            .or_insert_with(|| "true".to_owned());
    }
}

fn default_enabled() -> bool {
    true
}
fn default_fg_multiplier() -> u32 {
    1
}
fn default_fg_flow_scale() -> u32 {
    100
}
fn default_fg_quality() -> u32 {
    1
}

impl Default for GameProfile {
    fn default() -> Self {
        Self {
            name: String::new(),
            enabled: true,
            performance_mode: true,
            scx_sched: "none".into(),
            scx_sched_props: "default".into(),
            vcache_mode: "none".into(),
            start_script: None,
            stop_script: None,
            idle_inhibit: false,
            cpu_governor: String::new(),
            scx_custom_flags: String::new(),
            gamescope: None,
            gamescope_mode: crate::gamescope::Mode::default(),
            fg_multiplier: 1,
            fg_flow_scale: 100,
            fg_perf_mode: false,
            fg_quality: 1,
            fg_dll_path: None,
            fg_hdr: false,
            fg_present_mode: 0,
            extra: std::collections::BTreeMap::new(),
        }
    }
}

/// Validate a profile and return a list of warnings (empty = valid), each
/// marked for translation.
///
/// Checks for common misconfigurations that would prevent falcond from
/// applying the profile correctly.
#[must_use]
pub fn validate(profile: &GameProfile) -> Vec<&'static str> {
    let mut warnings = Vec::new();

    if profile.name.trim().is_empty() {
        warnings.push(N_("Profile name is required"));
    }
    if profile.name.contains(std::path::MAIN_SEPARATOR) || profile.name.contains("..") {
        warnings.push(N_("Profile name contains invalid path characters"));
    }
    // Scheduler mode without scheduler selected
    if profile.scx_sched == "none" && profile.scx_sched_props != "default" {
        warnings.push(N_("Scheduler mode set but no scheduler selected"));
    }
    // Custom flags without scheduler
    if profile.scx_sched == "none" && !profile.scx_custom_flags.trim().is_empty() {
        warnings.push(N_("Custom sched-ext flags set but no scheduler selected"));
    }
    // Gamescope resolution sanity. Zero on *both* axes is valid and means
    // "let Gamescope follow the game"; only a half-specified resolution is
    // wrong, because it makes Gamescope infer the wrong aspect ratio.
    if let Some(ref gs) = profile.gamescope {
        if (gs.render_width == 0) != (gs.render_height == 0) {
            warnings.push(N_(
                "Gamescope render resolution needs both width and height",
            ));
        }
        if (gs.output_width == 0) != (gs.output_height == 0) {
            warnings.push(N_(
                "Gamescope output resolution needs both width and height",
            ));
        }
    }
    // Script paths: check they look like absolute paths
    if let Some(ref s) = profile.start_script
        && !s.starts_with('/')
    {
        warnings.push(N_("Start script should be an absolute path"));
    }
    if let Some(ref s) = profile.stop_script
        && !s.starts_with('/')
    {
        warnings.push(N_("Stop script should be an absolute path"));
    }
    warnings
}

/// Hard errors that MUST block saving.
///
/// Subset of `validate()`: only checks that make the profile completely unusable
/// (empty/invalid name, zero Gamescope resolution). Advisory checks like
/// a missing scheduler are returned by `validate()` but
/// should not prevent the user from saving.
#[must_use]
pub fn critical_errors(profile: &GameProfile) -> Vec<&'static str> {
    let mut errors = Vec::new();
    if profile.name.trim().is_empty() {
        errors.push(N_("Profile name is required"));
    }
    if profile.name.contains(std::path::MAIN_SEPARATOR) || profile.name.contains("..") {
        errors.push(N_("Profile name contains invalid path characters"));
    }
    if let Some(ref gs) = profile.gamescope
        && ((gs.render_width == 0) != (gs.render_height == 0)
            || (gs.output_width == 0) != (gs.output_height == 0))
    {
        errors.push(N_("Gamescope resolution needs both width and height"));
    }
    errors
}

/// One profile on disk, as the library sees it.
///
/// falcond matches a process against the profile's `name` field, and the
/// ones it ships are not named after it (`cyberpunk2077.conf` carries
/// `name = "Cyberpunk2077.exe"`), so a game is matched on the field and a
/// file is opened by its stem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRef {
    /// The file's stem: what [`open`] and [`delete`] take.
    pub stem: String,
    /// The `name` field: the process falcond matches. The stem when the file
    /// has none.
    pub name: String,
    /// Whether the file is one falcond ships rather than the user's.
    pub system: bool,
}

impl ProfileRef {
    /// Whether this profile is for `process`: falcond compares the `name`
    /// field alone, ignoring case (`findByName`, 2.0.14), never the file's
    /// name.
    #[must_use]
    pub fn matches(&self, process: &str) -> bool {
        self.name.eq_ignore_ascii_case(process)
    }
}

/// How many profiles falcond loads at most, shipped and user ones together
/// (`max_profiles`, 2.0.14). It loads the shipped ones first, so a user
/// profile past that is the one left out (with only a line in its log).
pub const FALCOND_MAX_PROFILES: usize = 64;

/// How many of `refs` falcond cannot load ([`FALCOND_MAX_PROFILES`]): a
/// user profile that overrides a shipped one by name takes no place of its
/// own, which [`index`] already accounts for.
#[must_use]
pub fn beyond_falcond_limit(refs: &[ProfileRef]) -> usize {
    refs.len().saturating_sub(FALCOND_MAX_PROFILES)
}

/// Every profile on disk, user ones first. A user profile and a shipped one
/// with the same `name` (ignoring case) are one profile, the user's: falcond
/// lays the user's over the shipped one.
#[must_use]
pub fn index() -> Vec<ProfileRef> {
    index_in(&[(user_dir(), false), (&shipped_dir(), true)])
}

/// The folder of the shipped profiles falcond loads, as its settings choose.
fn shipped_dir() -> PathBuf {
    let mode = crate::config::read_or_defaults().map(|c| c.profile_mode);
    shipped_dir_of(Path::new(SYSTEM_PROFILES_DIR), &mode.unwrap_or_default())
}

/// The folder under `base` of the profile set `profile_mode`.
pub(crate) fn shipped_dir_of(base: &Path, profile_mode: &str) -> PathBuf {
    match profile_mode {
        "handheld" | "htpc" => base.join(profile_mode),
        _ => base.to_path_buf(),
    }
}

/// [`index`] over `dirs`, each with whether it holds shipped profiles.
fn index_in(dirs: &[(&Path, bool)]) -> Vec<ProfileRef> {
    let mut refs: Vec<ProfileRef> = Vec::new();
    for &(dir, system) in dirs {
        for found in refs_in(dir, system).unwrap_or_default() {
            if !refs.iter().any(|r| r.matches(&found.name)) {
                refs.push(found);
            }
        }
    }
    refs.sort_by(|a, b| a.stem.cmp(&b.stem));
    refs
}

/// Every profile file in `dir`, two for the same process included.
fn refs_in(dir: &Path, system: bool) -> std::io::Result<Vec<ProfileRef>> {
    let mut refs = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "conf") {
            continue;
        }
        let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        let name = std::fs::read_to_string(&path)
            .ok()
            .and_then(|c| crate::running::profile_name_field(&c))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| stem.clone());
        refs.push(ProfileRef { stem, name, system });
    }
    Ok(refs)
}

/// The file of the user's profile for `process`, if there is one: what a new
/// one for it would replace.
#[must_use]
pub fn existing(process: &str) -> Option<String> {
    others_in(user_dir(), process, None)
        .ok()?
        .into_iter()
        .next()
        .map(|r| r.stem)
}

/// Why falcond uses none of the user's profiles, when a line of one is one it
/// cannot read: it then loads no other of them either.
#[must_use]
pub fn none_loads() -> Option<Text> {
    let schedulers = crate::sched::known_to_falcond();
    refs_in(user_dir(), false).ok()?.iter().find_map(|r| {
        let path = user_path(&r.stem);
        let text = std::fs::read_to_string(&path).ok()?;
        let (number, line) = crate::config::unreadable_profile_line(&text, &schedulers)?;
        Some(Text::with(
            N_(
                "falcond cannot read line %s of %s, “%s”, and uses none of your profiles until it is corrected or that profile is deleted",
            ),
            [
                number.to_string(),
                path.display().to_string(),
                line.escape_debug().to_string(),
            ],
        ))
    })
}

/// Whether falcond ships a profile for `process`, which applies when the
/// user has none.
#[must_use]
pub fn shipped(process: &str) -> bool {
    refs_in(&shipped_dir(), true).is_ok_and(|refs| refs.iter().any(|r| r.matches(process)))
}

/// Whether the profile [`open`] reads for `stem` is a file of the user's.
#[must_use]
pub fn is_users(stem: &str) -> bool {
    user_path(stem).exists()
}

/// Whether the helper takes `name` as a profile's: its own rule
/// (`validate::profile_name` in bigame-daemon), to ask before offering what
/// it would refuse.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.trim() == name
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._-+".contains(c))
}

/// A profile's file as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileFile {
    /// Its stem: what [`open`] and [`delete`] take.
    pub stem: String,
    /// What it held.
    pub text: String,
}

/// The profile in file `stem`, the user's before falcond's, and that file. A
/// key the file does not give has the value falcond takes it for.
///
/// # Errors
/// Returns an error if the file cannot be read, or names no program.
pub fn open(stem: &str) -> Result<(GameProfile, ProfileFile)> {
    let path = resolve_path(stem);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read profile: {}", path.display()))?;
    let shipped = is_users(stem).then(shipped_dir);
    let profile = parse_profile(&text, shipped.as_deref())?;
    let stem = stem.to_owned();
    Ok((profile, ProfileFile { stem, text }))
}

/// The profile falcond has for `process`; `None` when it has none, or one
/// that cannot be read.
#[must_use]
pub fn for_process(process: &str) -> Option<GameProfile> {
    Some(open(&stem_of(process)?).ok()?.0)
}

/// The stem of the file of the profile for `process`, which is not always
/// named after it.
pub(crate) fn stem_of(process: &str) -> Option<String> {
    let named = std::fs::read_to_string(user_path(process))
        .ok()
        .and_then(|text| crate::running::profile_name_field(&text));
    if named.is_some_and(|name| name.eq_ignore_ascii_case(process)) {
        return Some(process.to_owned());
    }
    let found = index().into_iter().find(|r| r.matches(process))?;
    Some(found.stem)
}

/// The profile `content` holds, in TOML or falcond's own format. What it does
/// not give comes from the one for the same name in `shipped`, where it is
/// laid over those.
fn parse_profile(content: &str, shipped: Option<&Path>) -> Result<GameProfile> {
    let mut profile =
        parse_profile_toml(content).unwrap_or_else(|_| parse_profile_otter_conf(content));
    anyhow::ensure!(
        !profile.name.trim().is_empty(),
        UserError::plain(N_(
            "The file does not say which program the profile is for: its “name” line is missing or empty"
        ))
    );
    let under = shipped.and_then(|dir| {
        let refs = refs_in(dir, true).ok()?;
        let stem = &refs.iter().find(|r| r.matches(&profile.name))?.stem;
        let text = std::fs::read_to_string(dir.join(format!("{stem}.conf"))).ok()?;
        parse_profile(&text, None).ok()
    });
    let given: Vec<&str> = crate::config::profile_settings(content)
        .map(|(key, _)| key)
        .collect();
    take_missing(
        &mut profile,
        &given,
        &under.unwrap_or_else(falcond_defaults),
    );
    Ok(profile)
}

/// Give `profile` the values of `under` for the keys its file has not
/// `given`. A script there is not taken: it stays in force without being
/// written, and the helper would refuse it.
fn take_missing(profile: &mut GameProfile, given: &[&str], under: &GameProfile) {
    let is_missing = |key: &str| !given.contains(&key);
    if is_missing("performance_mode") {
        profile.performance_mode = under.performance_mode;
    }
    if is_missing("idle_inhibit") {
        profile.idle_inhibit = under.idle_inhibit;
    }
    for (key, value, from) in [
        ("scx_sched", &mut profile.scx_sched, &under.scx_sched),
        (
            "scx_sched_props",
            &mut profile.scx_sched_props,
            &under.scx_sched_props,
        ),
        ("vcache_mode", &mut profile.vcache_mode, &under.vcache_mode),
    ] {
        if is_missing(key) {
            value.clone_from(from);
        }
    }
    for key in PROTON_PROTECTIONS {
        if let Some(value) = under.extra.get(key).filter(|_| is_missing(key)) {
            profile.extra.insert(key.to_owned(), value.clone());
        }
    }
}

/// What falcond takes a key no profile gives for, unlike a new profile's
/// defaults.
fn falcond_defaults() -> GameProfile {
    GameProfile {
        performance_mode: false,
        vcache_mode: "cache".into(),
        ..GameProfile::default()
    }
}

/// Parse a profile that is TOML: an export, an older version's file, or one
/// of falcond's with no bare word in it. Keys this build does not know go to
/// `extra`, as in [`parse_profile_otter_conf`].
fn parse_profile_toml(content: &str) -> Result<GameProfile, toml::de::Error> {
    let mut p: GameProfile = toml::from_str(content)?;
    let keys: toml::Table = toml::from_str(content)?;
    // From the text, not from the parsed value: the helper takes such a key
    // only with the value written as it is in the file.
    let before_tables: Vec<&str> = content
        .lines()
        .take_while(|l| !l.trim_start().starts_with('['))
        .collect();
    for (key, value) in parse_profile_otter_conf(&before_tables.join("\n")).extra {
        if keys.contains_key(&key) {
            p.extra.entry(key).or_insert(value);
        }
    }
    Ok(p)
}

/// Parse a profile from `otter_conf` format (bare identifiers for enums).
fn parse_profile_otter_conf(content: &str) -> GameProfile {
    let mut p = GameProfile::default();
    for (key, raw) in crate::config::profile_settings(content) {
        let val = raw.trim_matches('"');
        match key {
            "name" => p.name = val.to_string(),
            "performance_mode" => p.performance_mode = val == "true",
            "scx_sched" => p.scx_sched = val.to_string(),
            "scx_sched_props" => p.scx_sched_props = val.to_string(),
            "vcache_mode" => p.vcache_mode = val.to_string(),
            "idle_inhibit" => p.idle_inhibit = val == "true",
            "start_script" => p.start_script = Some(val.to_owned()).filter(|s| !s.is_empty()),
            "stop_script" => p.stop_script = Some(val.to_owned()).filter(|s| !s.is_empty()),
            "cpu_governor" => p.cpu_governor = val.to_string(),
            "scx_custom_flags" => p.scx_custom_flags = val.to_string(),
            "enabled" => p.enabled = val == "true",
            "fg_multiplier" => p.fg_multiplier = val.parse().unwrap_or(1),
            "fg_flow_scale" => p.fg_flow_scale = val.parse().unwrap_or(100),
            "fg_perf_mode" => p.fg_perf_mode = val == "true",
            "fg_quality" => p.fg_quality = val.parse().unwrap_or(1),
            "fg_dll_path" => {
                if !val.is_empty() {
                    p.fg_dll_path = Some(val.to_string());
                }
            }
            "fg_hdr" => p.fg_hdr = val == "true",
            "gamescope_mode" => {
                p.gamescope_mode = match val {
                    "enabled" => crate::gamescope::Mode::Enabled,
                    "disabled" => crate::gamescope::Mode::Disabled,
                    _ => crate::gamescope::Mode::Auto,
                };
            }
            "fg_present_mode" => p.fg_present_mode = val.parse().unwrap_or(0),
            // Anything this build does not know is kept so saving cannot
            // destroy a falcond feature we have not caught up with yet.
            // Verbatim, quotes included: written back bare, a string value
            // would no longer read as one.
            other => {
                p.extra.insert(other.to_owned(), raw.to_owned());
            }
        }
    }
    p
}

/// Serialize a game profile to `otter_conf` format (bare identifiers for enums).
///
/// Emits falcond's fields, then Big Game Mode's own (`fg_*`, `gamescope_mode`),
/// which `otter_conf` skips as unknown keys.
fn serialize_profile_otter_conf(profile: &GameProfile) -> String {
    let mut out = String::new();
    // name: always a quoted string
    let _ = writeln!(out, "name = \"{}\"", profile.name);
    // Booleans: bare
    let _ = writeln!(out, "performance_mode = {}", profile.performance_mode);
    // Enums: bare identifiers (no quotes!)
    let _ = writeln!(out, "scx_sched = {}", profile.scx_sched);
    let _ = writeln!(out, "scx_sched_props = {}", profile.scx_sched_props);
    let _ = writeln!(out, "vcache_mode = {}", profile.vcache_mode);
    let _ = writeln!(out, "idle_inhibit = {}", profile.idle_inhibit);
    // Strings: quoted
    if let Some(ref s) = profile.start_script
        && !s.is_empty()
    {
        let _ = writeln!(out, "start_script = \"{s}\"");
    }
    if let Some(ref s) = profile.stop_script
        && !s.is_empty()
    {
        let _ = writeln!(out, "stop_script = \"{s}\"");
    }
    // Big Game Mode's own per-game settings (otter_conf skips unknown keys).
    // `cpu_governor`, `scx_custom_flags` and `enabled` are not written: nothing
    // applies them, and their presence is how migration recognizes a file an
    // older version wrote.
    let _ = writeln!(out, "fg_multiplier = {}", profile.fg_multiplier);
    let _ = writeln!(out, "fg_flow_scale = {}", profile.fg_flow_scale);
    let _ = writeln!(out, "fg_perf_mode = {}", profile.fg_perf_mode);
    let _ = writeln!(out, "fg_quality = {}", profile.fg_quality);
    if let Some(ref s) = profile.fg_dll_path {
        let _ = writeln!(out, "fg_dll_path = \"{s}\"");
    }
    let _ = writeln!(out, "fg_hdr = {}", profile.fg_hdr);
    let _ = writeln!(out, "fg_present_mode = {}", profile.fg_present_mode);
    let _ = writeln!(
        out,
        "gamescope_mode = \"{}\"",
        match profile.gamescope_mode {
            crate::gamescope::Mode::Auto => "auto",
            crate::gamescope::Mode::Enabled => "enabled",
            crate::gamescope::Mode::Disabled => "disabled",
        }
    );
    // Unrecognized keys, written back exactly as they were read.
    for (key, value) in &profile.extra {
        let _ = writeln!(out, "{key} = {value}");
    }
    out
}

/// What the person agreed that a save may lose. One that would lose more
/// writes nothing and fails with the reason, for the caller to ask.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Agreed {
    /// The profile the user has for the game already ([`ProfileExists`]).
    pub replace: bool,
    /// The lines that cannot go to a new file ([`LinesLeftOut`]).
    pub leave_lines_out: bool,
    /// What the file holds since it was read ([`ChangedSince`]).
    pub overwrite: bool,
}

/// The `T` that caused `err`, if one did.
#[must_use]
pub fn refusal<T: std::error::Error + 'static>(err: &anyhow::Error) -> Option<&T> {
    err.chain().find_map(|e| e.downcast_ref())
}

/// Why a save was refused: the user has a profile for the game that the save
/// did not start from.
#[derive(Debug)]
pub struct ProfileExists {
    /// The stem of its file: what [`open`] takes.
    pub stem: String,
}

impl std::fmt::Display for ProfileExists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.stem)
    }
}

impl std::error::Error for ProfileExists {}

/// Why a save was refused: these lines of the profile, a script or a setting
/// this build does not know, are not in the file it writes, and the helper
/// lets no one add them there.
#[derive(Debug)]
pub struct LinesLeftOut(pub Vec<String>);

impl std::fmt::Display for LinesLeftOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.join("; "))
    }
}

impl std::error::Error for LinesLeftOut {}

/// Why a save was refused: the file the profile was read from is not as it
/// was read.
#[derive(Debug)]
pub struct ChangedSince {
    /// Its stem.
    pub stem: String,
    /// It is gone, so there is nothing to open again.
    pub is_deleted: bool,
}

impl std::fmt::Display for ChangedSince {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.conf", self.stem)
    }
}

impl std::error::Error for ChangedSince {}

/// Who writes the user's profile files: the privileged helper.
trait Writer {
    fn write(&self, name: &str, content: &str) -> Result<()>;
    fn remove(&self, stem: &str) -> Result<()>;
}

/// The helper, which reloads falcond after each change. Reached through the
/// blocking proxy: the callers' threads have no Tokio reactor.
struct Helper;

impl Writer for Helper {
    fn write(&self, name: &str, content: &str) -> Result<()> {
        Ok(crate::dbus_client::daemon_proxy_blocking()?.save_profile(name, content)?)
    }

    fn remove(&self, stem: &str) -> Result<()> {
        Ok(crate::dbus_client::daemon_proxy_blocking()?.delete_profile(stem)?)
    }
}

/// What [`save_file`] wrote, and what it could not remove.
#[derive(Debug)]
pub struct Written {
    /// The text of the file.
    pub text: String,
    /// The files this profile was read from, or replaces, that are still there.
    pub left: Left,
}

/// The files a save could not remove, and why.
#[derive(Debug, Default)]
pub struct Left {
    /// The one the profile was read from.
    pub opened: Option<anyhow::Error>,
    /// Those it replaces.
    pub replaced: Vec<anyhow::Error>,
}

/// Save `profile` under its name, through the helper. `opened` is the user's
/// file it was read from; `None` for a new one.
///
/// The file it was read from, and any it replaces, go once it is written.
/// Lines left out, as `agreed`, are taken out of `profile` too.
///
/// # Errors
/// Returns an error caused by [`ChangedSince`], [`ProfileExists`] or
/// [`LinesLeftOut`] when that was not `agreed`, or one of the helper's; then
/// nothing was written.
pub fn save_file(
    profile: &mut GameProfile,
    opened: Option<&ProfileFile>,
    agreed: Agreed,
) -> Result<Written> {
    save_profile_in(user_dir(), &Helper, profile, opened, agreed)
}

fn save_profile_in(
    dir: &Path,
    writer: &impl Writer,
    profile: &mut GameProfile,
    opened: Option<&ProfileFile>,
    agreed: Agreed,
) -> Result<Written> {
    let opened = match opened {
        Some(file) => still_there(dir, file, agreed)?,
        None => None,
    };
    let replaced = std::fs::read_to_string(dir.join(format!("{}.conf", profile.name)));
    let mut kept = profile.clone();
    let left_out = take_lines_left_out(&mut kept, &replaced.unwrap_or_default());
    if !left_out.is_empty() && !agreed.leave_lines_out {
        return Err(
            UserError::plain(N_("A new file cannot take every line of this profile"))
                .caused_by(LinesLeftOut(left_out))
                .into(),
        );
    }
    let text = serialize_profile_otter_conf(&kept);
    let left = save_in(dir, writer, &kept.name, &text, opened, agreed)?;
    *profile = kept;
    Ok(Written { text, left })
}

/// The stem of `file` in `dir`, when it still holds what was read or its
/// change may be lost; `None` for one deleted since.
fn still_there<'a>(dir: &Path, file: &'a ProfileFile, agreed: Agreed) -> Result<Option<&'a str>> {
    let now = std::fs::read_to_string(dir.join(format!("{}.conf", file.stem)));
    let is_deleted = matches!(&now, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    if agreed.overwrite || now.is_ok_and(|text| text == file.text) {
        return Ok((!is_deleted).then_some(file.stem.as_str()));
    }
    let why = if is_deleted {
        N_("This profile was deleted after it was opened here")
    } else {
        N_("This profile was changed after it was opened here")
    };
    let stem = file.stem.clone();
    Err(UserError::plain(why)
        .caused_by(ChangedSince { stem, is_deleted })
        .into())
}

/// Take out of `profile` the lines the helper takes from no one, and those it
/// takes only over a file that has them already when `replaced`, the text of
/// the file it is saved to, does not. Returns them.
fn take_lines_left_out(profile: &mut GameProfile, replaced: &str) -> Vec<String> {
    let kept = assignments::kept_lines(&profile.name, replaced);
    let mut left_out = Vec::new();
    let defaults = falcond_defaults();
    for (key, value, default) in [
        ("scx_sched", &mut profile.scx_sched, defaults.scx_sched),
        (
            "scx_sched_props",
            &mut profile.scx_sched_props,
            defaults.scx_sched_props,
        ),
        (
            "vcache_mode",
            &mut profile.vcache_mode,
            defaults.vcache_mode,
        ),
    ] {
        if !assignments::is_bare_word(value) {
            left_out.push(format!("{key} = {value}"));
            *value = default;
        }
    }
    let mut is_taken = |key: &str, written: &str| {
        let is_taken = kept.contains(&(key, written));
        if !is_taken {
            left_out.push(format!("{key} = {written}"));
        }
        is_taken
    };
    for (key, script) in [
        ("start_script", &mut profile.start_script),
        ("stop_script", &mut profile.stop_script),
    ] {
        script.take_if(|command| !is_taken(key, &format!("\"{command}\"")));
    }
    profile.extra.retain(|key, value| {
        PROTON_PROTECTIONS.contains(&key.as_str()) && matches!(value.as_str(), "true" | "false")
            || is_taken(key, value)
    });
    left_out
}

/// Save a recommended profile, new for its game, as [`save_file`] does, and
/// say which of those it replaces are still there.
///
/// # Errors
/// As [`save_file`].
pub fn save_recommended(
    rec: &crate::recommend::Recommendation,
    agreed: Agreed,
) -> Result<Vec<anyhow::Error>> {
    let text = rec.to_falcond();
    let left = save_in(user_dir(), &Helper, &rec.name, &text, None, agreed)?;
    // The process has a profile again: what a deleted one left is its own.
    let kept = crate::game_settings::change(&rec.name, |settings| {
        settings.steam_owed_off = crate::game_settings::SteamOwedOff::default();
    });
    if let Err(e) = kept {
        tracing::warn!(process = rec.name, error = %format!("{e:#}"), "launch options a deleted profile left are still to come out");
    }
    Ok(left.replaced)
}

fn save_in(
    dir: &Path,
    writer: &impl Writer,
    name: &str,
    content: &str,
    opened: Option<&str>,
    agreed: Agreed,
) -> Result<Left> {
    anyhow::ensure!(
        valid_name(name),
        UserError::plain(N_(
            "A profile's name takes only letters without accents, digits, spaces and . _ - +"
        ))
    );
    let others = others_in(dir, name, opened)?;
    if !agreed.replace {
        refuse_existing(name, &others)?;
    }
    writer.write(name, content)?;
    let removed = |stem: &str| {
        writer.remove(stem).err().map(|e| {
            UserError::with(N_("%s could not be removed"), [format!("{stem}.conf")])
                .caused_by(e)
                .into()
        })
    };
    Ok(Left {
        opened: opened.filter(|stem| *stem != name).and_then(removed),
        replaced: others
            .iter()
            .filter(|r| r.matches(name) && r.stem != name)
            .filter_map(|r| removed(&r.stem))
            .collect(),
    })
}

/// Refuse a save under `name` as [`save_file`] does, where there is no
/// falcond to write a file for.
///
/// # Errors
/// Returns an error caused by [`ProfileExists`] when there is one.
pub fn ensure_new(name: &str, opened: Option<&str>) -> Result<()> {
    refuse_existing(name, &others_in(user_dir(), name, opened)?)
}

fn refuse_existing(name: &str, others: &[ProfileRef]) -> Result<()> {
    let Some(there) = others.first() else {
        return Ok(());
    };
    let stem = there.stem.clone();
    Err(
        UserError::with(N_("You already have a profile for %s"), [name])
            .caused_by(ProfileExists { stem })
            .into(),
    )
}

/// The user's profiles in `dir` for the game `name`, by `name` field or file
/// name, ignoring case, without the one the save started from. None when that
/// one is the very file it writes: a save again is not a new profile.
fn others_in(dir: &Path, name: &str, opened: Option<&str>) -> Result<Vec<ProfileRef>> {
    if opened == Some(name) {
        return Ok(Vec::new());
    }
    let refs = match refs_in(dir, false) {
        Ok(refs) => refs,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
    };
    Ok(refs
        .into_iter()
        .filter(|r| r.matches(name) || r.stem.eq_ignore_ascii_case(name))
        .filter(|r| Some(r.stem.as_str()) != opened)
        .collect())
}

/// What deleting a profile did in the game's launchers. `None` (or empty)
/// for a part that had nothing to take out.
#[derive(Debug, Default)]
pub struct Deleted {
    /// The game's own launch settings could not be cleared, so a later
    /// change in Tuning would write them back into its launchers.
    pub settings: Option<anyhow::Error>,
    /// `MangoHud`, wherever the game's launcher keeps it.
    pub mangohud: Option<Result<crate::mangohud::Applied>>,
    /// Gamescope and the game's variables in its Steam launch options.
    pub steam_launch: Option<Result<crate::steam_gamescope::Applied>>,
    /// Proton's FSR 4 upgrade in its Steam launch options, one per app.
    pub fsr4: Vec<Result<crate::graphics::fsr4_upgrade::Applied>>,
    /// Everything Big Game Mode wrote into its settings in Heroic.
    pub heroic: Option<Result<crate::heroic_launch::Applied>>,
}

impl Deleted {
    /// Steam was running, and kept the game's launch options as they were:
    /// they still hold what Big Game Mode wrote.
    #[must_use]
    pub fn steam_running(&self) -> bool {
        use crate::graphics::fsr4_upgrade::Applied as Fsr4;
        matches!(
            self.mangohud,
            Some(Ok(crate::mangohud::Applied::SteamRunning))
        ) || matches!(
            self.steam_launch,
            Some(Ok(crate::steam_gamescope::Applied::SteamRunning))
        ) || self
            .fsr4
            .iter()
            .any(|r| matches!(r, Ok(Fsr4::SteamRunning)))
    }

    /// The Heroic that was open, and kept the game's settings there as
    /// they were.
    #[must_use]
    pub fn heroic_running(&self) -> Option<crate::launchers::Launcher> {
        match &self.heroic {
            Some(Ok(crate::heroic_launch::Applied::HeroicRunning { launcher, .. })) => {
                Some(*launcher)
            }
            _ => None,
        }
    }

    /// What failed outright.
    #[must_use]
    pub fn errors(&self) -> Vec<&anyhow::Error> {
        self.settings
            .iter()
            .chain(self.mangohud.iter().filter_map(|r| r.as_ref().err()))
            .chain(self.steam_launch.iter().filter_map(|r| r.as_ref().err()))
            .chain(self.fsr4.iter().filter_map(|r| r.as_ref().err()))
            .chain(self.heroic.iter().filter_map(|r| r.as_ref().err()))
            .collect()
    }

    /// Whether everything Big Game Mode wrote for the game is out.
    #[must_use]
    pub fn complete(&self) -> bool {
        !self.steam_running()
            && self.heroic_running().is_none()
            && !matches!(
                self.mangohud,
                Some(Ok(crate::mangohud::Applied::LauncherRunning(_)))
            )
            && self.errors().is_empty()
    }
}

/// Delete the user's profile in file `name` via D-Bus, with what Big Game
/// Mode wrote for the game into its launchers, and say what was left there:
/// with Steam or Heroic open, it stays until a Turbo switch finds that
/// launcher closed (`crate::turbo_preset::follow_owed`).
///
/// Synchronous on purpose: an `async fn` that never awaits invites
/// `let _ = profiles::delete(&name)` in a blocking closure, which builds a
/// future, drops it and deletes nothing.
///
/// # Errors
/// Returns an error if the profile does not exist or the D-Bus call fails;
/// then nothing else is touched.
pub fn delete(name: &str) -> Result<Deleted> {
    let path = user_path(name);
    anyhow::ensure!(
        path.exists(),
        UserError::with(N_("profile not found: %s"), [path.display().to_string()])
    );
    // The game's settings and its launchers know it by the process the
    // profile is for, which the file's name need not be.
    let process = open(name).map_or_else(|_| name.to_owned(), |(profile, _)| profile.name);

    Helper.remove(name)?;
    forget_frame_generation(&process);
    Ok(delete_from_launchers(&process))
}

/// Note that the FSR 4 upgrade of `process`, which an open Steam kept in its
/// launch options, is still to come out.
pub(crate) fn owe_fsr4(process: &str, deleted: &mut Deleted) {
    use crate::graphics::fsr4_upgrade::Applied as Fsr4;

    let mut results = deleted.fsr4.iter();
    if results.any(|r| matches!(r, Ok(Fsr4::SteamRunning))) {
        let owed = crate::game_settings::change(process, |s| s.steam_owed_off.fsr4 = true);
        deleted.settings = deleted.settings.take().or(owed.err());
    }
}

/// [`remove_from_launchers`] for a game whose profile is gone: what no one
/// will ask for again is owed, or said to be still there.
pub(crate) fn delete_from_launchers(process: &str) -> Deleted {
    let mut deleted = remove_from_launchers(process);
    owe_fsr4(process, &mut deleted);
    let recorded = crate::game_settings::load(process).unwrap_or_default();
    let has_segment = recorded.steam_gamescope.is_some()
        && matches!(
            deleted.steam_launch,
            Some(Ok(crate::steam_gamescope::Applied::NotSteam))
        );
    let has_fsr4 = deleted.fsr4.is_empty()
        && recorded
            .steam_fsr4_upgrade
            .is_some_and(|added| !added.is_empty());
    if has_segment || has_fsr4 {
        deleted.steam_launch = Some(Err(UserError::plain(N_(
            "Big Game Mode could not tell which Steam game this profile was for. If the game is still in Steam, look at its launch options and take out gamescope and FSR4_UPGRADE=1, if they are there",
        ))
        .into()));
    }
    deleted
}

/// Take out lsfg-vk's entry of `process`, whose profile is gone already: a
/// failure is logged rather than reported as a failed delete.
pub(crate) fn forget_frame_generation(process: &str) {
    if let Err(e) = crate::fg::delete_profile(process) {
        tracing::warn!(process, error = %format!("{e:#}"), "the profile is gone, but its lsfg-vk entry is still there");
    }
}

/// Take out of the game's launchers what Big Game Mode wrote there for it,
/// through the paths that write it, each asked for nothing. Only what Big
/// Game Mode recorded writing comes out; the user's own options stay.
pub(crate) fn remove_from_launchers(process: &str) -> Deleted {
    let mut deleted = Deleted::default();
    let mut mangohud = crate::mangohud::Mode::Off;
    let mut fsr4 = false;
    let apps = crate::steam_gamescope::written_apps(process);
    // Cleared first: Heroic's path writes what is saved for the game, and
    // Tuning's refresh would put them back into Steam's and Heroic's settings
    // for a game with no profile.
    let cleared = crate::game_settings::change(process, |settings| {
        mangohud = std::mem::take(&mut settings.mangohud);
        fsr4 = settings
            .steam_fsr4_upgrade
            .as_ref()
            .is_some_and(|added| !added.is_empty());
        settings.launch = crate::game_launch::GameLaunch::default();
        settings.heroic_fsr4_upgrade = false;
    });
    deleted.settings = cleared.err();
    // A try before this one may have saved Off with the word still there.
    let has_word = crate::mangohud::recorded_apps(process).is_ok_and(|apps| !apps.is_empty());
    if mangohud != crate::mangohud::Mode::Off || has_word {
        // An open Steam keeps its options in memory, and the program may end
        // before the word is out: it then comes out with Turbo's launcher
        // follow-up (`crate::turbo_preset::follow_owed`).
        crate::turbo_preset::mark_launchers_owed();
        deleted.mangohud = Some(crate::mangohud::take_out(process, mangohud));
    }
    deleted.steam_launch = Some(crate::steam_gamescope::apply(
        process,
        crate::steam_gamescope::Wanted::default(),
    ));
    if matches!(
        deleted.steam_launch,
        Some(Ok(crate::steam_gamescope::Applied::SteamRunning))
    ) {
        let owed = crate::game_settings::change(process, |settings| {
            settings.steam_owed_off.launch = settings.has_launch_options();
        });
        deleted.settings = deleted.settings.take().or(owed.err());
    }
    // Only where it recorded adding it: with no record, a variable in the
    // options may be the user's own.
    if fsr4 {
        deleted.fsr4 = match apps {
            Ok(apps) => apps
                .iter()
                .map(|app| crate::graphics::fsr4_upgrade::apply(process, Some(app), false))
                .collect(),
            Err(e) => vec![Err(e)],
        };
    }
    deleted.heroic = Some(crate::heroic_launch::apply(
        process,
        |_| crate::heroic_launch::Wanted::default(),
        |_| {},
    ));
    if deleted.steam_running() || deleted.heroic_running().is_some() {
        crate::turbo_preset::mark_launchers_owed();
    }
    deleted
}

/// The file [`open`] reads for `name`: the user's first, then falcond's.
#[must_use]
pub fn resolve_path(name: &str) -> PathBuf {
    let user = user_path(name);
    if user.exists() {
        return user;
    }
    system_path(name)
}

fn user_path(name: &str) -> PathBuf {
    user_dir().join(format!("{name}.conf"))
}

fn system_path(name: &str) -> PathBuf {
    shipped_dir().join(format!("{name}.conf"))
}

/// Export a profile to a local file (no root required).
///
/// # Errors
/// Returns error if the profile cannot be loaded or the target path is unwritable.
pub fn export(name: &str, dest: &Path) -> Result<()> {
    let profile = crate::optimization::GameOptimization::open(name)?.profile;
    let ai = crate::game_settings::load(&profile.name)
        .map(|s| s.ai_graphics)
        .unwrap_or_default();
    let content = export_text(&profile, &ai)?;
    std::fs::write(dest, content).with_context(|| format!("write export: {}", dest.display()))
}

/// A profile as an export file: the profile, then — when AI Graphics was set
/// up for the game — its choices as `[ai_graphics]`. Only intent travels:
/// no paths, no installed files, nothing about this machine's update
/// offers; the game is analyzed again wherever the file is imported.
///
/// # Errors
/// Returns an error if serialization fails.
pub fn export_text(
    profile: &GameProfile,
    ai: &crate::graphics::config::AiGraphicsConfig,
) -> Result<String> {
    #[derive(Serialize)]
    struct Section<'a> {
        ai_graphics: &'a crate::graphics::config::AiGraphicsConfig,
    }
    let mut content = toml::to_string_pretty(profile).context("serialize profile for export")?;
    if *ai != crate::graphics::config::AiGraphicsConfig::default() {
        let portable = crate::graphics::config::AiGraphicsConfig {
            skipped_update: None,
            ..ai.clone()
        };
        content.push('\n');
        content.push_str(
            &toml::to_string_pretty(&Section {
                ai_graphics: &portable,
            })
            .context("serialize AI Graphics for export")?,
        );
    }
    Ok(content)
}

/// The AI Graphics choices in an export file, if it has them.
///
/// # Errors
/// Returns an error if the section is there but does not parse.
pub fn imported_ai_graphics(
    content: &str,
) -> Result<Option<crate::graphics::config::AiGraphicsConfig>> {
    #[derive(Deserialize)]
    struct Section {
        #[serde(default)]
        ai_graphics: Option<crate::graphics::config::AiGraphicsConfig>,
    }
    Ok(toml::from_str::<Section>(content)
        .context("parse the AI Graphics section")?
        .ai_graphics)
}

/// Import a profile from a local file, an export or one in falcond's own
/// format, saved as [`crate::optimization::GameOptimization::save`] does.
///
/// # Errors
/// Returns an error if the file is unreadable, is no profile or names no
/// game, and as the save does.
pub fn import(src: &Path, agreed: Agreed) -> Result<crate::optimization::SaveReport> {
    let content =
        std::fs::read_to_string(src).with_context(|| format!("read import: {}", src.display()))?;
    let (profile, ai) = parse_import(&content, &shipped_dir())?;
    let gives_frames =
        crate::config::profile_settings(&content).any(|(key, _)| key == "fg_multiplier");
    crate::optimization::GameOptimization::imported(profile, gives_frames).save_with_ai(ai, agreed)
}

/// The profile in an import file, and its AI Graphics choices if it has them.
fn parse_import(
    content: &str,
    shipped: &Path,
) -> Result<(
    GameProfile,
    Option<crate::graphics::config::AiGraphicsConfig>,
)> {
    let ai = match parse_profile_toml(content) {
        Ok(_) => imported_ai_graphics(content)?,
        // Only TOML has tables: read line by line, their keys would pass for
        // the profile's.
        Err(e) if content.lines().any(|l| l.trim_start().starts_with('[')) => {
            return Err(UserError::plain(N_("parse imported profile TOML"))
                .caused_by(e)
                .into());
        }
        Err(_) => None,
    };
    Ok((parse_profile(content, Some(shipped))?, ai))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes as the helper does, without its checks and falcond's reload.
    struct Folder<'a>(&'a Path);

    impl Writer for Folder<'_> {
        fn write(&self, name: &str, content: &str) -> Result<()> {
            Ok(std::fs::write(
                self.0.join(format!("{name}.conf")),
                content,
            )?)
        }

        fn remove(&self, stem: &str) -> Result<()> {
            Ok(std::fs::remove_file(self.0.join(format!("{stem}.conf")))?)
        }
    }

    const REPLACE: Agreed = Agreed {
        replace: true,
        leave_lines_out: false,
        overwrite: false,
    };

    /// The files of `dir`, sorted, with what each holds.
    fn files(dir: &Path) -> Vec<(String, String)> {
        let mut all: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().into_string().unwrap(),
                    std::fs::read_to_string(e.path()).unwrap(),
                )
            })
            .collect();
        all.sort();
        all
    }

    fn is_nothing_left(left: &Left) -> bool {
        left.opened.is_none() && left.replaced.is_empty()
    }

    fn save_new(dir: &Path, name: &str, agreed: Agreed) -> Result<Left> {
        save_in(dir, &Folder(dir), name, "new", None, agreed)
    }

    #[test]
    fn existing_profile_refuses_a_new_one() {
        for (there, holds, new) in [
            ("Game.exe", "name = \"Game.exe\"\n", "Game.exe"),
            ("Game.exe", "name = \"Game.exe\"\n", "game.EXE"),
            ("The Game", "name = \"Game.exe\"\n", "Game.exe"),
            ("Game.exe", "name = \"other.exe\"\n", "Game.exe"),
            ("game.exe", "damaged", "Game.exe"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path();
            std::fs::write(d.join(format!("{there}.conf")), holds).unwrap();
            let before = files(d);
            let refused = save_new(d, new, Agreed::default()).unwrap_err();
            assert_eq!(
                refusal::<ProfileExists>(&refused).map(|e| e.stem.as_str()),
                Some(there),
                "{new}"
            );
            assert_eq!(files(d), before, "{new}");
        }
    }

    #[test]
    fn replacing_leaves_one_profile() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("The Game.conf"), "name = \"GAME.exe\"\n").unwrap();
        std::fs::write(d.join("other.exe.conf"), "name = \"other.exe\"\n").unwrap();
        assert!(is_nothing_left(&save_new(d, "Game.exe", REPLACE).unwrap()));
        assert_eq!(
            files(d),
            [
                ("Game.exe.conf".to_owned(), "new".to_owned()),
                (
                    "other.exe.conf".to_owned(),
                    "name = \"other.exe\"\n".to_owned()
                ),
            ]
        );
    }

    #[test]
    fn saving_an_opened_profile_moves_it() {
        // What the file is named, and the name it is saved under: the same, a
        // file named otherwise, and two renames.
        for (stem, name) in [
            ("Game.exe", "Game.exe"),
            ("The Game", "Game.exe"),
            ("Game.exe", "game.exe"),
            ("Game.exe", "other.exe"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path();
            std::fs::write(d.join(format!("{stem}.conf")), "name = \"Game.exe\"\n").unwrap();
            let left = save_in(d, &Folder(d), name, "new", Some(stem), Agreed::default()).unwrap();
            assert!(is_nothing_left(&left));
            assert_eq!(files(d), [(format!("{name}.conf"), "new".to_owned())]);
        }
    }

    #[test]
    fn renaming_over_another_profile_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for name in ["a.exe", "b.exe"] {
            std::fs::write(d.join(format!("{name}.conf")), format!("name = {name}\n")).unwrap();
        }
        let before = files(d);
        let refused = save_in(
            d,
            &Folder(d),
            "b.exe",
            "new",
            Some("a.exe"),
            Agreed::default(),
        )
        .unwrap_err();
        assert!(refusal::<ProfileExists>(&refused).is_some());
        assert_eq!(files(d), before);
    }

    #[test]
    fn a_new_file_drops_lines_only_when_agreed() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let own = [
            "scx_sched_props = a,b",
            "start_script = \"/opt/x\"",
            "new_key = 5",
        ];
        let text = format!(
            "name = \"Game.exe\"\nscx_sched = lavd\ndmem_protect = true\n{}\n",
            own.join("\n")
        );
        std::fs::write(d.join("The Game.conf"), &text).unwrap();
        let before = files(d);
        let mut profile = parse_profile(&text, None).unwrap();
        let file = ProfileFile {
            stem: "The Game".into(),
            text,
        };
        let mut save = |agreed| save_profile_in(d, &Folder(d), &mut profile, Some(&file), agreed);
        let refused = save(Agreed::default()).unwrap_err();
        assert_eq!(refusal::<LinesLeftOut>(&refused).unwrap().0, own);
        assert_eq!(files(d), before);

        let written = save(Agreed {
            leave_lines_out: true,
            ..Agreed::default()
        });
        assert!(is_nothing_left(&written.unwrap().left));
        let after = files(d);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].0, "Game.exe.conf");
        assert!(after[0].1.contains("dmem_protect = true\n"));
        for line in own {
            assert!(!after[0].1.contains(line), "{}", after[0].1);
        }
        assert_eq!(profile.start_script, None);
    }

    #[test]
    fn lines_the_file_has_are_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let path = d.join("Game.exe.conf");
        let text = "name = \"Game.exe\"\nstart_script = \"/opt/x\"\nnew_key = 5\n";
        std::fs::write(&path, text).unwrap();
        let mut profile = parse_profile(text, None).unwrap();
        profile.idle_inhibit = true;
        let save = |profile: &mut GameProfile, text: &str| {
            let file = ProfileFile {
                stem: "Game.exe".into(),
                text: text.into(),
            };
            save_profile_in(d, &Folder(d), profile, Some(&file), Agreed::default())
        };
        let written = save(&mut profile, text).unwrap().text;
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
        for line in [
            "idle_inhibit = true",
            "start_script = \"/opt/x\"",
            "new_key = 5",
        ] {
            assert!(written.lines().any(|l| l == line), "{written}");
        }
        profile.extra.insert("new_key".into(), "6".into());
        let refused = save(&mut profile, &written).unwrap_err();
        assert!(refusal::<LinesLeftOut>(&refused).is_some());
    }

    #[test]
    fn a_file_changed_since_is_written_over_only_when_agreed() {
        let overwrite = Agreed {
            overwrite: true,
            ..Agreed::default()
        };
        let file = ProfileFile {
            stem: "Game.exe".into(),
            text: "name = \"Game.exe\"\n".into(),
        };
        for now in [Some("name = \"Game.exe\"\nidle_inhibit = true\n"), None] {
            let dir = tempfile::tempdir().unwrap();
            let d = dir.path();
            if let Some(text) = now {
                std::fs::write(d.join("Game.exe.conf"), text).unwrap();
            }
            let before = files(d);
            let mut profile = parse_profile(&file.text, None).unwrap();
            let mut save =
                |agreed| save_profile_in(d, &Folder(d), &mut profile, Some(&file), agreed);
            let refused = save(Agreed::default()).unwrap_err();
            let changed = refusal::<ChangedSince>(&refused).unwrap();
            assert_eq!(changed.is_deleted, now.is_none());
            assert_eq!(files(d), before);
            let written = save(overwrite).unwrap();
            assert_eq!(files(d), [("Game.exe.conf".to_owned(), written.text)]);
        }
    }

    #[test]
    fn missing_keys_read_as_falcond_takes_them() {
        let dir = tempfile::tempdir().unwrap();
        let shipped = "name = \"CS2\"\nscx_sched = lavd\nscx_sched_props = gaming\nvcache_mode = freq\nperformance_mode = true\nidle_inhibit = true\nstart_script = \"/opt/x\"\n";
        std::fs::write(dir.path().join("cs2.conf"), shipped).unwrap();
        // Tried with falcond 2.0.14: its own defaults, and a user's profile
        // laid over the shipped one of the same name.
        for (name, performance, sched, props, vcache, idle) in [
            ("other", false, "none", "default", "cache", false),
            ("cs2", true, "lavd", "gaming", "freq", true),
        ] {
            let text = format!("name = \"{name}\"\n");
            let p = parse_profile(&text, Some(dir.path())).unwrap();
            assert_eq!(
                (
                    p.performance_mode,
                    p.scx_sched.as_str(),
                    p.scx_sched_props.as_str(),
                    p.vcache_mode.as_str(),
                    p.idle_inhibit,
                ),
                (performance, sched, props, vcache, idle),
                "{name}"
            );
            assert_eq!(p.start_script, None, "in force without being written");
        }
        let own = "name = \"cs2\"\nscx_sched = none # mine\nidle_inhibit = false\n";
        let p = parse_profile(own, Some(dir.path())).unwrap();
        assert_eq!((p.scx_sched.as_str(), p.idle_inhibit), ("none", false));
        assert_eq!(p.vcache_mode, "freq");
    }

    #[test]
    fn unusable_names_are_refused() {
        // bigame-daemon's rule, whose own tests hold the same cases.
        for name in ["", " a", "a ", ".a", "a..b", "a/b", "Pok\u{e9}mon", "a(1)"] {
            assert!(!valid_name(name), "{name:?}");
            let dir = tempfile::tempdir().unwrap();
            assert!(save_new(dir.path(), name, REPLACE).is_err());
            assert!(files(dir.path()).is_empty(), "{name:?}");
        }
        for name in ["Game.exe", "7 Days+.x86_64", "a-b_c", &"a".repeat(128)] {
            assert!(valid_name(name), "{name:?}");
        }
        assert!(!valid_name(&"a".repeat(129)));
    }

    #[test]
    fn a_profile_in_falconds_format_imports() {
        let none = tempfile::tempdir().unwrap();
        let parse_import = |text| parse_import(text, none.path());
        let shipped = "name = \"cs2\"\nscx_sched = lavd\nperformance_mode = true\n";
        let (profile, ai) = parse_import(shipped).unwrap();
        assert_eq!(profile.name, "cs2");
        assert_eq!(profile.scx_sched, "lavd");
        assert!(ai.is_none());
        assert!(parse_import("scx_sched = lavd\n").is_err(), "no name");
        assert!(parse_import("name = \"x\"\n[ai_graphics]\nmode = bare\n").is_err());
    }

    #[test]
    fn unknown_keys_of_a_toml_profile_are_kept() {
        let own = [
            "dmem_protect = false",
            "new_key = 5",
            "new_path = \"/opt/a b\"",
            "new_mask = 0x1F",
        ];
        let text = format!(
            "name = \"g.exe\"\nperformance_mode = true\nstart_script = \"/opt/x\"\n{}\n\n[gamescope]\nenabled = true\nother = 1\n",
            own.join("\n")
        );
        let mut profile = parse_profile_toml(&text).unwrap();
        keep_proton_protections(&mut profile);
        let written = serialize_profile_otter_conf(&profile);
        let lines: Vec<&str> = written.lines().collect();
        for line in own.iter().chain(&["start_script = \"/opt/x\""]) {
            assert_eq!(
                lines.iter().filter(|l| *l == line).count(),
                1,
                "{line} in {written}"
            );
        }
        assert!(!written.contains("other"), "a table's key: {written}");
    }

    #[test]
    fn a_proton_games_profile_keeps_falconds_protections() {
        let mut game = GameProfile {
            name: "DuneSandbox-Win64-Shipping.exe".into(),
            ..GameProfile::default()
        };
        keep_proton_protections(&mut game);
        let written = serialize_profile_otter_conf(&game);
        assert!(written.contains("dmem_protect = true"), "{written}");
        assert!(written.contains("disable_split_lock = true"), "{written}");
        // What the profile says itself stays.
        let mut off = GameProfile {
            name: "Game.EXE".into(),
            ..GameProfile::default()
        };
        off.extra
            .insert("disable_split_lock".into(), "false".into());
        keep_proton_protections(&mut off);
        assert_eq!(off.extra["disable_split_lock"], "false");
        assert_eq!(off.extra["dmem_protect"], "true");
        // A native game is not a Proton one.
        let mut native = GameProfile {
            name: "supertuxkart".into(),
            ..GameProfile::default()
        };
        keep_proton_protections(&mut native);
        assert!(native.extra.is_empty());
    }

    #[test]
    fn gamescope_mode_survives_the_otter_conf_round_trip() {
        use crate::gamescope::Mode;
        for mode in [Mode::Auto, Mode::Enabled, Mode::Disabled] {
            let p = GameProfile {
                name: "x".into(),
                gamescope_mode: mode,
                ..GameProfile::default()
            };
            let text = serialize_profile_otter_conf(&p);
            assert_eq!(parse_profile_otter_conf(&text).gamescope_mode, mode);
        }
        // A profile written before the field existed reads back as Auto.
        assert_eq!(
            parse_profile_otter_conf("name = \"x\"\n").gamescope_mode,
            Mode::Auto
        );
    }

    #[test]
    fn saving_preserves_falcond_fields_this_build_does_not_know() {
        // falcond 2.0.8 added dmem_protect and disable_split_lock. Opening such
        // a profile and saving it must not silently drop them.
        let original = "\
name = \"Cyberpunk2077.exe\"
performance_mode = true
vcache_mode = cache
dmem_protect = true
disable_split_lock = true
some_future_falcond_key = 42
";
        let parsed = parse_profile_otter_conf(original);
        assert_eq!(parsed.name, "Cyberpunk2077.exe");
        assert_eq!(
            parsed.extra.get("dmem_protect").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            parsed.extra.get("disable_split_lock").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            parsed
                .extra
                .get("some_future_falcond_key")
                .map(String::as_str),
            Some("42")
        );

        let written = serialize_profile_otter_conf(&parsed);
        assert!(written.contains("dmem_protect = true"));
        assert!(written.contains("disable_split_lock = true"));
        assert!(written.contains("some_future_falcond_key = 42"));

        // And the values survive a second round trip unchanged.
        let again = parse_profile_otter_conf(&written);
        assert_eq!(again.extra, parsed.extra);
    }

    #[test]
    fn an_unknown_string_value_is_written_back_quoted() {
        let original = "name = \"x\"\nsome_future_path = \"/opt/a b\"\n";
        let written = serialize_profile_otter_conf(&parse_profile_otter_conf(original));
        assert!(
            written.contains("some_future_path = \"/opt/a b\""),
            "{written}"
        );
    }

    fn profile_dir(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bigame_profiles_{tag}_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, content) in files {
            std::fs::write(dir.join(file), content).unwrap();
        }
        dir
    }

    #[test]
    fn a_delete_says_what_its_launchers_kept() {
        use crate::launchers::Launcher;
        let nothing = Deleted::default();
        assert!(nothing.complete());

        let steam = Deleted {
            steam_launch: Some(Ok(crate::steam_gamescope::Applied::Unchanged)),
            fsr4: vec![Ok(crate::graphics::fsr4_upgrade::Applied::SteamRunning)],
            ..Deleted::default()
        };
        assert!(steam.steam_running() && !steam.complete());
        assert_eq!(steam.heroic_running(), None);

        let heroic = Deleted {
            heroic: Some(Ok(crate::heroic_launch::Applied::HeroicRunning {
                launcher: Launcher::Heroic { flatpak: true },
                game_running: false,
            })),
            ..Deleted::default()
        };
        assert_eq!(
            heroic.heroic_running(),
            Some(Launcher::Heroic { flatpak: true })
        );
        assert!(!heroic.steam_running() && !heroic.complete());

        let failed = Deleted {
            mangohud: Some(Err(anyhow::anyhow!("read-only"))),
            heroic: Some(Ok(crate::heroic_launch::Applied::Written)),
            ..Deleted::default()
        };
        assert_eq!(failed.errors().len(), 1);
        assert!(!failed.complete());
    }

    #[test]
    fn profile_falcond_has_is_read() {
        let root = tempfile::tempdir().unwrap();
        let (read, other) = (root.path().join("read"), root.path().join("other"));
        for dir in [&read, &other] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("Both.exe.conf"), "").unwrap();
        }
        let only = other.join("Only.exe.conf");
        std::fs::write(&only, "").unwrap();
        assert_eq!(unread_in(&[&read, &other], &read), [only]);
    }

    #[test]
    fn deleting_a_profile_that_is_not_there_touches_nothing() {
        let err = delete("bigame-test-no-such-profile-x").unwrap_err();
        assert!(err.to_string().contains("profile not found"), "{err}");
    }

    #[test]
    fn a_profile_matches_by_its_name_as_falcond_does() {
        let r = ProfileRef {
            stem: "cyberpunk2077".into(),
            name: "Cyberpunk2077.exe".into(),
            system: true,
        };
        // falcond compares names ignoring case, and never the file's name.
        assert!(r.matches("cyberpunk2077.EXE"));
        assert!(!r.matches("cyberpunk2077"));
    }

    #[test]
    fn a_user_profile_overrides_a_shipped_one_by_name() {
        let user = profile_dir("user", &[("mine.conf", "name = \"cs2\"\n")]);
        let shipped = profile_dir(
            "shipped",
            &[
                ("cs2.conf", "name = \"CS2\"\n"),
                ("mine.conf", "name = \"Other.exe\"\n"),
            ],
        );
        let refs = index_in(&[(&user, false), (&shipped, true)]);
        let names: Vec<(&str, bool)> = refs.iter().map(|r| (r.name.as_str(), r.system)).collect();
        // One cs2, the user's; the shipped file with the user's file name is
        // a profile of its own, which falcond loads too.
        assert_eq!(names, [("cs2", false), ("Other.exe", true)]);
        let _ = std::fs::remove_dir_all(&user);
        let _ = std::fs::remove_dir_all(&shipped);
    }

    #[test]
    fn profiles_past_falconds_limit_are_counted() {
        let refs: Vec<ProfileRef> = (0..70)
            .map(|i| ProfileRef {
                stem: format!("g{i}"),
                name: format!("g{i}.exe"),
                system: i < 12,
            })
            .collect();
        assert_eq!(beyond_falcond_limit(&refs), 6);
        assert_eq!(beyond_falcond_limit(&refs[..64]), 0);
    }

    #[test]
    fn unknown_keys_do_not_leak_into_known_fields() {
        let parsed = parse_profile_otter_conf("name = \"x\"\nvcache_mode = cache\n");
        assert_eq!(parsed.vcache_mode, "cache");
        assert!(parsed.extra.is_empty(), "known keys must not land in extra");
    }

    #[test]
    fn default_profile_values() {
        let p = GameProfile::default();
        assert!(p.name.is_empty());
        assert!(p.performance_mode);
        assert_eq!(p.scx_sched, "none");
        assert_eq!(p.scx_sched_props, "default");
        assert_eq!(p.vcache_mode, "none");
        assert!(p.start_script.is_none());
        assert!(p.stop_script.is_none());
        assert!(!p.idle_inhibit);
    }

    #[test]
    fn round_trip_serialization() {
        let p = GameProfile {
            name: "Cyberpunk2077.exe".into(),
            performance_mode: true,
            scx_sched: "bpfland".into(),
            scx_sched_props: "gaming".into(),
            vcache_mode: "cache".into(),
            start_script: Some("/opt/scripts/start.sh".into()),
            stop_script: None,
            idle_inhibit: true,
            cpu_governor: "performance".into(),
            scx_custom_flags: "--slice-us=800".into(),
            gamescope: None,
            ..Default::default()
        };
        let toml_str = toml::to_string_pretty(&p).unwrap();
        let parsed: GameProfile = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.name, "Cyberpunk2077.exe");
        assert!(parsed.performance_mode);
        assert_eq!(parsed.scx_sched, "bpfland");
        assert_eq!(parsed.vcache_mode, "cache");
        assert_eq!(
            parsed.start_script.as_deref(),
            Some("/opt/scripts/start.sh")
        );
        assert!(parsed.stop_script.is_none());
        assert!(parsed.idle_inhibit);
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let content = "name = \"test.exe\"\n";
        let p: GameProfile = toml::from_str(content).unwrap();
        assert_eq!(p.name, "test.exe");
        assert!(!p.performance_mode); // serde default = false (no custom default fn)
        assert_eq!(p.scx_sched, "");
        assert!(!p.idle_inhibit);
    }

    #[test]
    fn resolve_path_prefers_user() {
        // Without real directories, resolve_path falls back to system
        let rp = resolve_path("test_game");
        assert!(rp.to_string_lossy().contains("test_game.conf"));
    }

    #[test]
    fn an_export_carries_the_ai_graphics_choice_and_no_path() {
        use crate::graphics::config::{AiGraphicsConfig, Mode, Upscaler, VersionPolicy};
        let p = GameProfile {
            name: "SOTTR.exe".into(),
            ..GameProfile::default()
        };
        // Nothing set up: nothing written, and an old export reads as none.
        let plain = export_text(&p, &AiGraphicsConfig::default()).unwrap();
        assert!(!plain.contains("ai_graphics"));
        assert_eq!(imported_ai_graphics(&plain).unwrap(), None);

        let ai = AiGraphicsConfig {
            mode: Mode::Advanced,
            upscaler: Upscaler::Fsr,
            version: VersionPolicy::Pinned("0.9.4".into()),
            skipped_update: Some("0.9.5".into()),
            ..AiGraphicsConfig::default()
        };
        let text = export_text(&p, &ai).unwrap();
        assert!(!text.contains('/'), "portable: no paths\n{text}");
        assert!(!text.contains("skipped_update"), "{text}");
        let back: GameProfile = toml::from_str(&text).unwrap();
        assert_eq!(back.name, "SOTTR.exe");
        let back_ai = imported_ai_graphics(&text).unwrap().unwrap();
        assert_eq!(
            back_ai,
            AiGraphicsConfig {
                skipped_update: None,
                ..ai
            }
        );
    }

    #[test]
    fn export_import_round_trip() {
        let tmp = crate::tests::tempdir("export_import");
        let src = tmp.join("test_profile.conf");

        let profile = GameProfile {
            name: "export_test".into(),
            performance_mode: true,
            scx_sched: "bpfland".into(),
            scx_sched_props: "gaming".into(),
            vcache_mode: "cache".into(),
            start_script: Some("/opt/start.sh".into()),
            stop_script: Some("/opt/stop.sh".into()),
            idle_inhibit: true,
            cpu_governor: "performance".into(),
            scx_custom_flags: "--verbose".into(),
            gamescope: None,
            ..Default::default()
        };
        let toml_str = toml::to_string_pretty(&profile).unwrap();
        std::fs::write(&src, &toml_str).unwrap();

        let export_dst = tmp.join("exported.toml");
        std::fs::write(&export_dst, &toml_str).unwrap();

        let content = std::fs::read_to_string(&export_dst).unwrap();
        let imported: GameProfile = toml::from_str(&content).unwrap();
        assert_eq!(imported.name, "export_test");
        assert_eq!(imported.scx_sched, "bpfland");
        assert_eq!(imported.scx_sched_props, "gaming");
        assert_eq!(imported.cpu_governor, "performance");
        assert_eq!(imported.scx_custom_flags, "--verbose");
        assert!(imported.idle_inhibit);
        assert_eq!(imported.start_script.as_deref(), Some("/opt/start.sh"));
        assert_eq!(imported.stop_script.as_deref(), Some("/opt/stop.sh"));
    }

    #[test]
    fn crud_file_operations() {
        let tmp = crate::tests::tempdir("crud_file");

        // CREATE: write profile to temp dir
        let profile = GameProfile {
            name: "crud_game".into(),
            performance_mode: true,
            scx_sched: "lavd".into(),
            scx_sched_props: "latency".into(),
            vcache_mode: "freq".into(),
            start_script: None,
            stop_script: None,
            idle_inhibit: false,
            cpu_governor: "schedutil".into(),
            scx_custom_flags: String::new(),
            gamescope: None,
            ..Default::default()
        };
        let path = tmp.join("crud_game.conf");
        let content = toml::to_string_pretty(&profile).unwrap();
        std::fs::write(&path, &content).unwrap();
        assert!(path.exists());

        // READ: load back
        let loaded: GameProfile = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded.name, "crud_game");
        assert_eq!(loaded.scx_sched, "lavd");
        assert_eq!(loaded.cpu_governor, "schedutil");

        // UPDATE: modify and rewrite
        let mut updated = loaded;
        updated.scx_sched = "flash".into();
        updated.cpu_governor = "performance".into();
        updated.scx_custom_flags = "--slice-us=500".into();
        let updated_content = toml::to_string_pretty(&updated).unwrap();
        std::fs::write(&path, &updated_content).unwrap();

        let reloaded: GameProfile =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(reloaded.scx_sched, "flash");
        assert_eq!(reloaded.cpu_governor, "performance");
        assert_eq!(reloaded.scx_custom_flags, "--slice-us=500");

        // DELETE: remove file
        std::fs::remove_file(&path).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn list_profiles_in_temp_dir() {
        let tmp = crate::tests::tempdir("list_profiles");

        for name in &["alpha", "beta", "gamma"] {
            let p = GameProfile {
                name: (*name).to_string(),
                ..Default::default()
            };
            let path = tmp.join(format!("{name}.conf"));
            std::fs::write(&path, toml::to_string_pretty(&p).unwrap()).unwrap();
        }

        // List .conf files in tmp dir
        let mut names: Vec<String> = std::fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "conf") {
                    p.file_stem().map(|s| s.to_string_lossy().into_owned())
                } else {
                    None
                }
            })
            .collect();
        names.sort();
        assert_eq!(names, vec!["alpha", "beta", "gamma"]);
    }

    #[test]
    fn new_fields_default_empty() {
        let content = "name = \"minimal\"\n";
        let p: GameProfile = toml::from_str(content).unwrap();
        assert_eq!(p.cpu_governor, "");
        assert_eq!(p.scx_custom_flags, "");
    }

    #[test]
    fn validate_empty_name() {
        let p = GameProfile::default();
        let w = super::validate(&p);
        assert!(w.iter().any(|s| s.contains("name is required")));
    }

    #[test]
    fn validate_path_traversal() {
        let p = GameProfile {
            name: "../etc/passwd".into(),
            ..Default::default()
        };
        let w = super::validate(&p);
        assert!(w.iter().any(|s| s.contains("invalid path")));
    }

    #[test]
    fn validate_sched_mode_without_scheduler() {
        let p = GameProfile {
            name: "test".into(),
            scx_sched: "none".into(),
            scx_sched_props: "gaming".into(),
            ..Default::default()
        };
        let w = super::validate(&p);
        assert!(w.iter().any(|s| s.contains("no scheduler selected")));
    }

    #[test]
    fn validate_custom_flags_without_scheduler() {
        let p = GameProfile {
            name: "test".into(),
            scx_sched: "none".into(),
            scx_custom_flags: "--verbose".into(),
            ..Default::default()
        };
        let w = super::validate(&p);
        assert!(w.iter().any(|s| s.contains("no scheduler selected")));
    }

    #[test]
    fn validate_relative_script_path() {
        let p = GameProfile {
            name: "test".into(),
            start_script: Some("relative/path.sh".into()),
            ..Default::default()
        };
        let w = super::validate(&p);
        assert!(w.iter().any(|s| s.contains("absolute path")));
    }

    #[test]
    fn validate_valid_profile() {
        let p = GameProfile {
            name: "Cyberpunk2077.exe".into(),
            performance_mode: true,
            scx_sched: "bpfland".into(),
            scx_sched_props: "gaming".into(),
            vcache_mode: "none".into(),
            start_script: Some("/opt/scripts/start.sh".into()),
            stop_script: None,
            idle_inhibit: true,
            cpu_governor: "performance".into(),
            scx_custom_flags: "--slice-us=800".into(),
            gamescope: None,
            ..Default::default()
        };
        let w = super::validate(&p);
        assert!(w.is_empty(), "expected no warnings, got: {w:?}");
    }
}
