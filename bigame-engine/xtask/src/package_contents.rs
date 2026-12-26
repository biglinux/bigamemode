//! What the built package installs: every file Big Game Mode needs, with sane
//! modes and owners, and the references between them.
//!
//! The package is unpacked into a new directory, which stays for the desktop
//! entry and `AppStream` validators. Nothing in it is installed or run.

use crate::report::Report;
use anyhow::{Context, ensure};
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, ExitCode};

const APP: &str = "com.biglinux.BiGameMode";
const DOMAIN: &str = "bigame-mode";
const PROJECT: &str = "https://github.com/biglinux/bigamemode";

struct Package<'a> {
    root: &'a Path,
    report: Report,
}

pub fn run(repository: &Path, package: &Path, root: &Path) -> anyhow::Result<ExitCode> {
    std::fs::create_dir(root).with_context(|| root.display().to_string())?;
    let status = Command::new("bsdtar")
        .arg("-xpf")
        .arg(package)
        .arg("-C")
        .arg(root)
        .status()
        .context("bsdtar")?;
    ensure!(status.success(), "the package could not be unpacked");
    let mut check = Package {
        root,
        report: Report::default(),
    };
    println!("Identity:");
    check.identity();
    println!("Installed files:");
    check.files();
    println!("Translations (every locale/LINGUAS entry, and the Chinese locales without one):");
    check.catalogues(repository)?;
    println!("Package layout:");
    check.layout(package)?;
    println!("References between the files:");
    check.references();
    check.polkit(repository)?;
    println!("XML well-formedness:");
    for xml in [
        format!("usr/share/dbus-1/system.d/{APP}.conf"),
        format!("usr/share/polkit-1/actions/{APP}.policy"),
        format!("usr/share/metainfo/{APP}.metainfo.xml"),
    ] {
        let status = Command::new("xmllint")
            .args(["--noout", "--nonet"])
            .arg(root.join(&xml))
            .status()
            .context("xmllint")?;
        check.same(
            &xml,
            if status.success() {
                "valid"
            } else {
                "malformed"
            },
            "valid",
        );
    }
    Ok(check.report.finish("Package contents OK"))
}

impl Package<'_> {
    fn same(&mut self, what: &str, actual: &str, expected: &str) {
        self.report.check(
            actual == expected,
            format_args!("{what}: {actual}"),
            format_args!("{what} is '{actual}', expected '{expected}'"),
        );
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.root.join(path)).unwrap_or_default()
    }

    /// The permissions of a regular file with content.
    fn mode(&self, path: &str) -> Option<u32> {
        let metadata = std::fs::symlink_metadata(self.root.join(path)).ok()?;
        (metadata.is_file() && metadata.len() > 0).then(|| metadata.permissions().mode() & 0o7777)
    }

    /// One version in the package, the workspace (this program's own) and the
    /// newest `AppStream` release, and only the project's addresses.
    fn identity(&mut self) {
        let info = self.read(".PKGINFO");
        let field = |key: &str| {
            info.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix(" = "))
                .unwrap_or_default()
        };
        self.same("name", field("pkgname"), DOMAIN);
        self.same("architecture", field("arch"), "x86_64");
        let version = field("pkgver").rsplit_once('-').unwrap_or_default().0;
        self.same("version", version, env!("CARGO_PKG_VERSION"));

        let metainfo = self.read(&format!("usr/share/metainfo/{APP}.metainfo.xml"));
        let release = metainfo
            .split_once("<release version=\"")
            .and_then(|(_, after)| after.split('"').next())
            .unwrap_or_default();
        self.same("newest AppStream release", release, version);
        let foreign: Vec<&str> = metainfo
            .split("<url type=\"")
            .skip(1)
            .filter_map(|after| after.split(['<', '>']).nth(1))
            .filter(|url| *url != PROJECT && !url.starts_with(&format!("{PROJECT}/")))
            .collect();
        self.report.check(
            foreign.is_empty(),
            "every AppStream address is the project's",
            format_args!("AppStream addresses outside {PROJECT}: {foreign:?}"),
        );
    }

    fn files(&mut self) {
        for (path, mode) in [
            ("usr/bin/bigame-ui".into(), 0o755),
            ("usr/bin/bigame-daemon".into(), 0o755),
            ("usr/lib/systemd/system/bigame-daemon.service".into(), 0o644),
            (
                format!("usr/share/dbus-1/system-services/{APP}.service"),
                0o644,
            ),
            (format!("usr/share/dbus-1/system.d/{APP}.conf"), 0o644),
            (format!("usr/share/polkit-1/actions/{APP}.policy"), 0o644),
            (format!("usr/share/applications/{APP}.desktop"), 0o644),
            (format!("usr/share/metainfo/{APP}.metainfo.xml"), 0o644),
            (
                format!("usr/share/icons/hicolor/scalable/apps/{APP}.svg"),
                0o644,
            ),
            (
                "usr/share/icons/hicolor/scalable/apps/bigamemode-symbolic.svg".into(),
                0o644,
            ),
            (format!("usr/share/doc/{DOMAIN}/README.md"), 0o644),
            (format!("usr/share/doc/{DOMAIN}/CHANGELOG.md"), 0o644),
            (format!("usr/share/licenses/{DOMAIN}/LICENSE"), 0o644),
            (".INSTALL".into(), 0o644),
        ] {
            let actual = self.mode(&path);
            self.report.check(
                actual == Some(mode),
                format_args!("/{path} ({mode:o})"),
                format_args!("/{path} is missing, empty or has another mode than {mode:o}"),
            );
        }
        for path in [
            "etc/falcond/profiles/user",
            "usr/share/falcond/profiles/user",
        ] {
            let is_directory = std::fs::symlink_metadata(self.root.join(path))
                .is_ok_and(|metadata| metadata.is_dir());
            self.report.check(
                is_directory,
                format_args!("/{path}/"),
                format_args!("/{path}/ is missing"),
            );
        }
    }

    fn catalogues(&mut self, repository: &Path) -> anyhow::Result<()> {
        let listed: BTreeSet<String> = std::fs::read_to_string(repository.join("locale/LINGUAS"))?
            .split_whitespace()
            // Installed under a second name, for locales with none of theirs.
            .chain(["zh", "zh_HK", "zh_MO"])
            .map(str::to_owned)
            .collect();
        let shipped: BTreeSet<String> = std::fs::read_dir(self.root.join("usr/share/locale"))
            .context("/usr/share/locale")?
            .flatten()
            .map(|language| language.file_name().to_string_lossy().into_owned())
            .filter(|language| {
                self.mode(&format!(
                    "usr/share/locale/{language}/LC_MESSAGES/{DOMAIN}.mo"
                ))
                .is_some()
            })
            .collect();
        self.report.check(
            shipped == listed,
            format_args!("{} catalogues, as expected", shipped.len()),
            format_args!("shipped {shipped:?}, expected {listed:?}"),
        );
        Ok(())
    }

    fn layout(&mut self, package: &Path) -> anyhow::Result<()> {
        let top: BTreeSet<String> = std::fs::read_dir(self.root)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with('.'))
            .collect();
        self.report.check(
            top.iter().eq(["etc", "usr"]),
            "installs only under /etc and /usr",
            format_args!("top-level entries: {top:?}"),
        );
        let unwanted = ["usr/local", "usr/lib/debug", "usr/src/debug"];
        self.report.check(
            unwanted.iter().all(|path| !self.root.join(path).exists()),
            "no /usr/local, no debug files",
            "ships /usr/local or debug files",
        );
        let listing = Command::new("bsdtar").arg("-tvf").arg(package).output()?;
        ensure!(listing.status.success(), "bsdtar cannot list the package");
        let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
        let foreign: Vec<&str> = listing
            .lines()
            .filter(|line| !line.split_whitespace().skip(2).take(2).eq(["root", "root"]))
            .collect();
        self.report.check(
            foreign.is_empty(),
            "every file owned by root:root",
            format_args!("not owned by root:root: {foreign:#?}"),
        );
        Ok(())
    }

    /// `path` as named by `what` is a program the package installs.
    fn executable(&mut self, what: &str, path: &str) {
        let path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/usr/bin/{path}")
        };
        let mode = self.mode(path.trim_start_matches('/'));
        self.report.check(
            mode.is_some_and(|m| m & 0o111 != 0),
            format_args!("{what} -> {path}"),
            format_args!("{what} '{path}' is not a program in the package"),
        );
    }

    fn references(&mut self) {
        let desktop = self.read(&format!("usr/share/applications/{APP}.desktop"));
        self.executable("desktop Exec", program(&desktop, "Exec"));
        let icon = value(&desktop, "Icon");
        self.same("desktop Icon", icon, APP);

        let activation = self.read(&format!("usr/share/dbus-1/system-services/{APP}.service"));
        let unit = self.read("usr/lib/systemd/system/bigame-daemon.service");
        self.same("D-Bus activation Name", value(&activation, "Name"), APP);
        self.executable("D-Bus activation Exec", program(&activation, "Exec"));
        self.same(
            "D-Bus activation SystemdService",
            value(&activation, "SystemdService"),
            "bigame-daemon.service",
        );
        self.executable("unit ExecStart", program(&unit, "ExecStart"));
        self.same("unit BusName", value(&unit, "BusName"), APP);

        let policy = self.read(&format!("usr/share/dbus-1/system.d/{APP}.conf"));
        self.report.check(
            policy.contains(&format!("<allow own=\"{APP}\"/>")),
            "bus policy lets the helper own its name",
            "bus policy lets no one own the helper's name",
        );
        let metainfo = self.read(&format!("usr/share/metainfo/{APP}.metainfo.xml"));
        self.report.check(
            metainfo.contains(&format!(
                "<launchable type=\"desktop-id\">{APP}.desktop</launchable>"
            )),
            "AppStream launches the desktop entry",
            "AppStream names another desktop entry",
        );
    }

    /// The installed policy is the source with the catalogues merged in: the
    /// same actions, each with its English text as written.
    fn polkit(&mut self, repository: &Path) -> anyhow::Result<()> {
        let source = std::fs::read_to_string(repository.join(format!("data/{APP}.policy")))?;
        let installed = self.read(&format!("usr/share/polkit-1/actions/{APP}.policy"));
        let untranslated = |policy: &str| -> Vec<String> {
            ["<action id=", "<description>", "<message>"]
                .iter()
                .flat_map(|tag| policy.lines().filter(move |l| l.contains(*tag)))
                .map(|line| line.trim().to_owned())
                .collect()
        };
        self.report.check(
            untranslated(&installed) == untranslated(&source),
            "Polkit policy keeps every action, description and message",
            "Polkit policy's actions or English texts differ from the source",
        );
        // polkit looks up pt_BR; msgfmt writes pt-BR.
        let mistagged = installed
            .split("xml:lang=\"")
            .skip(1)
            .filter_map(|after| after.split('"').next())
            .find(|language| language.contains('-'));
        self.report.check(
            mistagged.is_none(),
            "Polkit policy's translations are tagged as polkit looks them up",
            format_args!("Polkit policy has a translation polkit never serves: {mistagged:?}"),
        );
        Ok(())
    }
}

/// The first value of `key=` in a desktop entry or unit.
fn value<'a>(file: &'a str, key: &str) -> &'a str {
    file.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_default()
}

fn program<'a>(file: &'a str, key: &str) -> &'a str {
    value(file, key).split(' ').next().unwrap_or_default()
}
