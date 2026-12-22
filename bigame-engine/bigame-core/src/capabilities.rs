//! Capability discovery — what this system can actually be asked to do.
//!
//! The rule this module exists to enforce: **never offer, and never plan, an
//! optimization the machine cannot carry out.** Gamescope drops flags between
//! releases and a scheduler picker is useless without `scx_loader`, so both are
//! probed, never assumed.
//!
//! Probing is deliberately cheap — `--version` at most, never a benchmark — and
//! results are meant to be cached by the caller for the life of a Booster run.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::text::{N_, Text};

/// Whether a feature can be used, and if not, why not.
///
/// The distinction matters for the UI: "your hardware cannot do this" and "the
/// package is missing, here is the install button" are different messages, and
/// neither is "off".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Support {
    /// Present and usable.
    Available,
    /// The software is not installed. Carries the package name to suggest.
    NotInstalled(String),
    /// Installed, but this machine's hardware cannot use it. Carries the
    /// reason, marked for translation.
    Unsupported(&'static str),
    /// Installed and supported, but a prerequisite service is not running.
    /// Carries the reason, marked for translation.
    ServiceDown(&'static str),
}

impl Support {
    /// True only for [`Support::Available`].
    #[must_use]
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// Human-readable reason this is not available, if it is not.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::NotInstalled(s) => Some(s),
            Self::Unsupported(s) | Self::ServiceDown(s) => Some(s),
        }
    }

    /// The reason as a sentence: a missing package is named as missing.
    #[must_use]
    pub fn describe_text(&self) -> Option<Text> {
        match self {
            Self::Available => None,
            Self::NotInstalled(package) => {
                Some(Text::with(N_("%s is not installed"), [package.as_str()]))
            }
            Self::Unsupported(s) | Self::ServiceDown(s) => Some(Text::plain(s)),
        }
    }

    /// [`Support::describe_text`] in English.
    #[must_use]
    pub fn describe(&self) -> Option<String> {
        self.describe_text().map(|t| t.english())
    }
}

/// A parsed `major.minor.patch` version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    /// Major component.
    pub major: u32,
    /// Minor component.
    pub minor: u32,
    /// Patch component; `0` when the string had only two parts.
    pub patch: u32,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Pull the first `N.N[.N]` out of arbitrary tool output.
#[must_use]
pub fn parse_version(text: &str) -> Option<Version> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // A version must not start mid-number (e.g. the `16` of "gcc 16.2.1"
        // is fine, but the `0` of "x86_64" must not start one).
        if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        let mut parts = text[start..i].split('.').filter(|p| !p.is_empty());
        let major = parts.next()?.parse().ok()?;
        let Some(minor) = parts.next().and_then(|p| p.parse().ok()) else {
            continue; // bare integer — not a version
        };
        return Some(Version {
            major,
            minor,
            patch: parts.next().and_then(|p| p.parse().ok()).unwrap_or(0),
        });
    }
    None
}

/// What the installed Gamescope build accepts.
///
/// Populated by parsing `gamescope --help`, which is authoritative for the
/// binary actually on disk — far safer than mapping a version number to a
/// feature list, because distributions patch Gamescope heavily.
#[derive(Debug, Clone, Default)]
pub struct GamescopeCaps {
    /// Version reported by `gamescope --version`.
    pub version: Option<Version>,
    /// Flags advertised in `--help`, without leading dashes.
    pub flags: Vec<String>,
}

impl GamescopeCaps {
    /// Whether `--<flag>` (or `-<flag>` for short options) appears in `--help`.
    #[must_use]
    pub fn has_flag(&self, flag: &str) -> bool {
        let f = flag.trim_start_matches('-');
        self.flags.iter().any(|k| k == f)
    }

    /// Parse the flag list out of `--help` text.
    #[must_use]
    pub fn parse_help(help: &str) -> Vec<String> {
        let mut flags = Vec::new();
        for line in help.lines() {
            for token in line.split_whitespace() {
                let token = token.trim_end_matches(',');
                let Some(name) = token.strip_prefix("--") else {
                    // Short options: `-F` in "  -F, --filter".
                    if let Some(short) = token.strip_prefix('-')
                        && short.len() == 1
                        && short.chars().all(char::is_alphabetic)
                    {
                        let s = short.to_owned();
                        if !flags.contains(&s) {
                            flags.push(s);
                        }
                    }
                    continue;
                };
                if name.is_empty() || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
                    continue;
                }
                let name = name.to_owned();
                if !flags.contains(&name) {
                    flags.push(name);
                }
            }
        }
        flags
    }
}

/// sched-ext availability on this kernel.
///
/// Independent yes/no facts about the machine, not a state machine.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchedExtCaps {
    /// `/sys/kernel/sched_ext` exists — the kernel was built with sched-ext.
    pub kernel_support: bool,
    /// Contents of `/sys/kernel/sched_ext/state` (`disabled`, `enabled`, …).
    pub state: Option<String>,
    /// Scheduler names found as `/usr/bin/scx_*`, without the `scx_` prefix.
    pub installed: Vec<String>,
    /// `scxctl` is on `PATH`.
    pub scxctl: bool,
    /// `scx_loader` is installed (Arch: the `scx-tools` package).
    pub loader_installed: bool,
    /// The `org.scx.Loader` D-Bus service is running, or the bus starts it
    /// on first use (its activation file is installed).
    ///
    /// Without it neither falcond nor this project can switch schedulers, no
    /// matter how many `scx_*` binaries are installed.
    pub loader_service: bool,
}

impl SchedExtCaps {
    /// Probe sched-ext alone: sysfs, `/usr/bin` and the bus, no process
    /// spawned — cheap enough for a page that refreshes.
    #[must_use]
    pub fn detect() -> Self {
        detect_sched_ext()
    }

    /// Can a scheduler actually be switched right now?
    #[must_use]
    pub fn switchable(&self) -> Support {
        if !self.kernel_support {
            return Support::Unsupported(N_("kernel has no sched_ext support"));
        }
        if self.installed.is_empty() {
            return Support::NotInstalled("scx-scheds".into());
        }
        // falcond switches schedulers only through scx_loader's D-Bus
        // service; scxctl is a client of the same service, so it does not
        // count. The two failures have different fixes, so they are told
        // apart: install the package, or start its service.
        if !self.loader_service && !self.loader_installed {
            return Support::NotInstalled("scx-tools".into());
        }
        if !self.loader_service {
            return Support::ServiceDown(N_(
                "scx_loader is installed but its service is not running",
            ));
        }
        Support::Available
    }
}

/// Everything the Booster planner needs to know about installed software.
///
/// The many booleans are deliberate: this is a flat roster of independent
/// "is this present?" answers, not a state machine. Grouping them into
/// sub-structs would add indirection without removing a single question.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
pub struct Capabilities {
    /// Gamescope, when installed.
    pub gamescope: Option<GamescopeCaps>,
    /// `MangoHud` binary present.
    pub mangohud: bool,
    /// `mangoapp` present — required for Gamescope's `--mangoapp` overlay.
    pub mangoapp: bool,
    /// falcond binary present.
    pub falcond_installed: bool,
    /// An administrator masked falcond's service, and it does not run.
    pub falcond_masked: bool,
    /// falcond installed and not a build recorded as crashing on this
    /// processor ([`crate::falcond_compat`]): the game backend Turbo uses.
    /// Otherwise the Booster owns what falcond would.
    pub falcond_usable: bool,
    /// falcond currently running.
    pub falcond_running: bool,
    /// Feral `GameMode` present. Relevant because it and falcond contend for the
    /// same knobs, and two writers undo each other's changes.
    pub gamemode: bool,
    /// power-profiles-daemon reachable on the system bus.
    pub power_profiles: bool,
    /// Profiles power-profiles-daemon offers.
    pub power_profiles_available: Vec<String>,
    /// sched-ext state.
    pub sched_ext: SchedExtCaps,
    /// lsfg-vk Vulkan layer manifest installed.
    pub lsfg_vk: bool,
    /// vkBasalt layer installed.
    pub vkbasalt: bool,
    /// Steam client present.
    pub steam: bool,
}

impl Capabilities {
    /// Probe the system.
    #[must_use]
    pub fn detect() -> Self {
        let falcond = crate::turbo::read_backend();
        let falcond_running = falcond
            .as_ref()
            .is_some_and(crate::systemd::UnitState::is_active);
        let falcond_masked = falcond.is_some_and(|unit| unit.is_masked()) && !falcond_running;
        Self {
            gamescope: gamescope_cached(),
            mangohud: which("mangohud").is_some(),
            mangoapp: which("mangoapp").is_some(),
            falcond_installed: which("falcond").is_some(),
            falcond_masked,
            falcond_usable: which("falcond").is_some()
                && !falcond_masked
                && !crate::falcond_compat::crashes_here(),
            falcond_running,
            gamemode: which("gamemoderun").is_some() || which("gamemoded").is_some(),
            power_profiles: crate::dbus::power_profile_get().is_some(),
            power_profiles_available: crate::dbus::power_profiles_available(),
            sched_ext: detect_sched_ext(),
            lsfg_vk: crate::fg::layer_installed(),
            vkbasalt: vkbasalt_installed(),
            steam: which("steam").is_some(),
        }
    }
}

// ── Probes ───────────────────────────────────────────────────────────────────

/// Find an executable on `PATH`.
#[must_use]
pub fn which(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(|p| p.is_file())
}

/// Whether pacman can install `package` from the repositories this system
/// has, read from its sync databases (no root, no network). A package only
/// some distributions carry (falcond, lsfg-vk and vkbasalt are in the
/// distribution's own repositories on `BigLinux`, in the AUR on Arch) is
/// offered as a command only where it installs. A yes is kept for the
/// session; a no for a minute, so updated package lists are seen without
/// running pacman on every reading of a page.
#[must_use]
pub fn in_repositories(package: &str) -> bool {
    type Cache = std::collections::HashMap<String, (bool, std::time::Instant)>;
    const NO_KEPT_FOR: std::time::Duration = std::time::Duration::from_secs(60);
    static CACHE: std::sync::Mutex<Option<Cache>> = std::sync::Mutex::new(None);
    let valid = !package.is_empty()
        && !package.starts_with('-')
        && package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b));
    if !valid || which("pacman").is_none() {
        return false;
    }
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cache = cache.get_or_insert_with(Cache::new);
    if let Some(&(found, at)) = cache.get(package)
        && (found || at.elapsed() < NO_KEPT_FOR)
    {
        return found;
    }
    let found = std::process::Command::new("pacman")
        .args(["-Sp", "--print-format", "%n", "--", package])
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    cache.insert(package.to_owned(), (found, std::time::Instant::now()));
    found
}

/// [`detect_gamescope`], run once per installed binary: the answer is kept
/// with the binary's path and modification time, so pages that open often
/// do not start `gamescope --help` each time, and an update or a new install
/// is seen at once.
#[must_use]
pub fn gamescope_cached() -> Option<GamescopeCaps> {
    type Key = (PathBuf, Option<std::time::SystemTime>);
    static CACHE: std::sync::Mutex<Option<(Key, Option<GamescopeCaps>)>> =
        std::sync::Mutex::new(None);
    let path = which("gamescope")?;
    let key = (
        path.clone(),
        std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
    );
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((k, caps)) = cache.as_ref()
        && *k == key
    {
        return caps.clone();
    }
    let caps = detect_gamescope();
    *cache = Some((key, caps.clone()));
    caps
}

/// The installed Gamescope's version and options (`gamescope --help`), or
/// `None` without Gamescope.
#[must_use]
pub fn detect_gamescope() -> Option<GamescopeCaps> {
    which("gamescope")?;
    // Gamescope prints its banner on stderr and the option list on stdout;
    // merge both so neither layout surprises us.
    let out = Command::new("gamescope").arg("--help").output().ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let version = text
        .lines()
        .find(|l| l.contains("gamescope version"))
        .and_then(parse_version);
    Some(GamescopeCaps {
        version,
        flags: GamescopeCaps::parse_help(&text),
    })
}

fn detect_sched_ext() -> SchedExtCaps {
    let kernel_support = Path::new("/sys/kernel/sched_ext").is_dir();
    let mut installed: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/usr/bin") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(sched) = name.strip_prefix("scx_") {
                // scx_loader is the loader, not a scheduler.
                if !sched.is_empty() && sched != "loader" {
                    installed.push(sched.to_owned());
                }
            }
        }
    }
    installed.sort();
    installed.dedup();
    SchedExtCaps {
        kernel_support,
        state: std::fs::read_to_string("/sys/kernel/sched_ext/state")
            .ok()
            .map(|s| s.trim().to_owned()),
        installed,
        scxctl: which("scxctl").is_some(),
        loader_installed: which("scx_loader").is_some(),
        // scx_loader is D-Bus activated: before its first use it is not
        // running, yet falcond's first call starts it. Reporting it "not
        // running" then sent people to `systemctl enable --now` for nothing.
        loader_service: crate::dbus::system_service_running("org.scx.Loader")
            || crate::dbus::system_service_activatable("org.scx.Loader"),
    }
}

/// The folders a package puts its implicit Vulkan layers' manifests in.
pub(crate) fn system_layer_dirs() -> Vec<std::path::PathBuf> {
    [
        "/usr/share/vulkan/implicit_layer.d",
        "/usr/local/share/vulkan/implicit_layer.d",
        "/etc/vulkan/implicit_layer.d",
    ]
    .iter()
    .map(std::path::PathBuf::from)
    .collect()
}

fn vulkan_layer_installed(stem: &str) -> bool {
    let mut dirs = system_layer_dirs();
    // A layer installed for one user (a local build, a Flatpak-free install).
    dirs.push(crate::paths::data_home().join("vulkan/implicit_layer.d"));
    dirs.iter().any(|dir| {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with(&stem.to_ascii_lowercase())
            })
        })
    })
}

/// Whether the vkBasalt Vulkan layer is installed.
#[must_use]
pub fn vkbasalt_installed() -> bool {
    vulkan_layer_installed("vkBasalt")
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_package_name_that_is_not_one_is_never_looked_up() {
        for bad in ["", "-Syu", "a b", "x;rm", "../x", "pkg\n"] {
            assert!(!in_repositories(bad), "{bad:?}");
        }
    }

    use super::*;

    #[test]
    fn parses_gamescope_banner() {
        let v = parse_version("[gamescope] Info console: gamescope version 3.16.28 (gcc 16.2.1)");
        assert_eq!(
            v,
            Some(Version {
                major: 3,
                minor: 16,
                patch: 28
            })
        );
    }

    #[test]
    fn parses_two_component_versions() {
        assert_eq!(
            parse_version("mangohud 0.8"),
            Some(Version {
                major: 0,
                minor: 8,
                patch: 0
            })
        );
    }

    #[test]
    fn ignores_bare_integers_and_arch_suffixes() {
        assert_eq!(parse_version("build 12345"), None);
        // `x86_64` must not be read as version 64.something.
        assert_eq!(parse_version("linux x86_64"), None);
        assert_eq!(parse_version("no numbers here"), None);
    }

    /// Trimmed from real `gamescope 3.16.28 --help` output.
    const HELP: &str = "\
usage: gamescope [options...] -- [command...]

Options:
  --help                         show help message
  -W, --output-width             output width
  -H, --output-height            output height
  -w, --nested-width             game width
  -F, --filter                   upscaler filter (linear, nearest, fsr, nis, pixel)
  --sharpness, --fsr-sharpness   upscaler sharpness from 0 (max) to 20 (min)
  --backend                      select rendering backend
  --hdr-enabled                  enable HDR output
  --framerate-limit              Set a simple framerate limit.
  --mangoapp                     Launch with the mangoapp overlay enabled.
  --adaptive-sync                Enable adaptive sync if available
  -f, --fullscreen               make the window fullscreen
  -b, --borderless               make the window borderless
";

    #[test]
    fn detects_flags_that_exist() {
        let caps = GamescopeCaps {
            version: None,
            flags: GamescopeCaps::parse_help(HELP),
        };
        for flag in [
            "filter",
            "fsr-sharpness",
            "adaptive-sync",
            "hdr-enabled",
            "mangoapp",
            "framerate-limit",
            "backend",
            "output-width",
        ] {
            assert!(caps.has_flag(flag), "expected --{flag}");
        }
        // Short options must be picked up too — `-F` is how the filter is set.
        assert!(caps.has_flag("F"));
        assert!(caps.has_flag("f"));
        assert!(caps.has_flag("b"));
    }

    #[test]
    fn rejects_the_flag_that_caused_gs_01() {
        let caps = GamescopeCaps {
            version: None,
            flags: GamescopeCaps::parse_help(HELP),
        };
        // `--fsr` no longer exists in Gamescope and a launch passing it fails,
        // so it must not be reported as a flag.
        assert!(!caps.has_flag("fsr"));
        assert!(!caps.has_flag("nis"));
        assert!(!caps.has_flag("invented-flag"));
    }

    #[test]
    fn leading_dashes_are_optional_when_querying() {
        let caps = GamescopeCaps {
            version: None,
            flags: GamescopeCaps::parse_help(HELP),
        };
        assert!(caps.has_flag("--filter"));
        assert!(caps.has_flag("filter"));
    }

    #[test]
    fn support_reports_reasons() {
        assert!(Support::Available.is_available());
        assert_eq!(Support::Available.reason(), None);
        let s = Support::NotInstalled("gamescope".into());
        assert!(!s.is_available());
        assert_eq!(s.reason(), Some("gamescope"));
    }

    #[test]
    fn sched_ext_is_not_switchable_without_a_loader() {
        // A common state: kernel support, 16 scheduler binaries installed, but
        // no org.scx.Loader and no scxctl.
        let caps = SchedExtCaps {
            kernel_support: true,
            state: Some("disabled".into()),
            installed: vec!["lavd".into(), "bpfland".into()],
            scxctl: false,
            loader_installed: false,
            loader_service: false,
        };
        // The fix is a package, and the reason names it.
        assert_eq!(caps.switchable(), Support::NotInstalled("scx-tools".into()));
    }

    #[test]
    fn an_installed_but_stopped_loader_is_a_different_problem() {
        let caps = SchedExtCaps {
            kernel_support: true,
            state: Some("disabled".into()),
            installed: vec!["lavd".into()],
            scxctl: true,
            loader_installed: true,
            loader_service: false,
        };
        assert!(matches!(caps.switchable(), Support::ServiceDown(_)));
    }

    #[test]
    fn scxctl_alone_does_not_make_schedulers_switchable() {
        // scxctl is a client of scx_loader's service; falcond needs the
        // service itself.
        let caps = SchedExtCaps {
            kernel_support: true,
            state: Some("disabled".into()),
            installed: vec!["lavd".into()],
            scxctl: true,
            loader_installed: false,
            loader_service: false,
        };
        assert!(!caps.switchable().is_available());
    }

    #[test]
    fn a_running_loader_makes_schedulers_switchable() {
        let caps = SchedExtCaps {
            kernel_support: true,
            state: Some("disabled".into()),
            installed: vec!["lavd".into()],
            scxctl: true,
            loader_installed: true,
            loader_service: true,
        };
        assert!(caps.switchable().is_available());
    }

    #[test]
    fn sched_ext_unsupported_without_kernel() {
        let caps = SchedExtCaps::default();
        assert!(matches!(caps.switchable(), Support::Unsupported(_)));
    }

    #[test]
    fn sched_ext_missing_binaries() {
        let caps = SchedExtCaps {
            kernel_support: true,
            installed: Vec::new(),
            ..SchedExtCaps::default()
        };
        assert!(matches!(caps.switchable(), Support::NotInstalled(_)));
    }
}
