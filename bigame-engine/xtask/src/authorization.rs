//! The privileged helper refuses every privileged request it cannot
//! authorize, before acting on it.
//!
//! It runs on a private bus as an ordinary user, with no Polkit there: the
//! fail-closed case. The bus applies the shipped policy
//! (`data/com.biglinux.BiGameMode.conf`) over the system bus's own defaults;
//! only the right to own the name, root's in the policy, is repeated for the
//! user running the test.

use crate::report::Report;
use anyhow::{Context, ensure};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, connection};
use zbus::zvariant::DynamicType;

const NAME: &str = "com.biglinux.BiGameMode";
const OBJECT: &str = "/com/biglinux/BiGameMode";
const START_LIMIT: Duration = Duration::from_secs(10);

/// The helper's own refusal. The bus's "Rejected send message" instead would
/// mean its policy no longer lets the method through.
const DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied: authorization";

/// What the helper logs once it examines an argument or acts.
const ACTED: [&str; 7] = [
    "rejected an invalid argument",
    "saved",
    "deleted",
    "written",
    " set ",
    "switched",
    "released",
];

/// Ends its process when dropped.
struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `helper` is the program to test and its arguments.
pub fn run(repository: &Path, helper: &[&str]) -> anyhow::Result<ExitCode> {
    let work = tempfile::tempdir()?;
    let (_bus, address) = start_bus(repository, work.path())?;
    let log_path = work.path().join("helper.log");
    let (_service, client) = start_helper(helper, &address, &log_path)?;

    let mut report = Report::default();
    println!("Bus policy (the shipped file):");
    let introspect = "org.freedesktop.DBus.Introspectable.Introspect";
    for (what, method, expected) in [
        ("Ping", "com.biglinux.BiGameMode.Ping", "pong"),
        ("Peer", "org.freedesktop.DBus.Peer.Ping", ""),
        ("Introspectable", introspect, "<node"),
        (
            "an unlisted interface, refused by the bus",
            "org.example.NotListed.Anything",
            "AccessDenied: Rejected send message",
        ),
        (
            "an unlisted method, unknown to the helper",
            "com.biglinux.BiGameMode.NotAMethod",
            "UnknownMethod",
        ),
    ] {
        let answer = client.call(method, &());
        let passed = answer.contains(expected) && (!expected.is_empty() || answer.is_empty());
        report.check(passed, what, format_args!("{what}: {answer}"));
    }

    println!("Privileged methods, refused by the helper:");
    let mut calls = 0;
    let mut denied = |method: &str, answer: String| {
        calls += 1;
        report.check(
            answer.contains(DENIED),
            method,
            format_args!("{method}: {answer}"),
        );
    };
    let game = "Cyberpunk2077.exe";
    let mut privileged = |method: &str, body: &dyn Fn(&str) -> String| {
        denied(method, body(&format!("{NAME}.{method}")));
    };
    privileged("SaveProfile", &|m| {
        client.call(m, &(game, format!("name = \"{game}\"")))
    });
    privileged("SetCpuGovernor", &|m| client.call(m, &"performance"));
    privileged("SetCpuEpp", &|m| client.call(m, &"performance"));
    privileged("SetGpuDpmLevel", &|m| client.call(m, &("card1", "auto")));
    privileged("SetVCacheMode", &|m| client.call(m, &"cache"));
    privileged("ApplyFalcondConfig", &|m| {
        client.call(m, &"scx_sched = none")
    });
    privileged("DeleteProfile", &|m| client.call(m, &game));
    privileged("SetGameBackend", &|m| client.call(m, &true));
    privileged("ReleaseGameBackend", &|m| client.call(m, &()));

    println!("Refused before their invalid arguments are examined:");
    privileged("SaveProfile", &|m| {
        client.call(m, &("../../../../../etc/cron.d/pwn", "evil"))
    });
    privileged("DeleteProfile", &|m| client.call(m, &"../../../etc/passwd"));
    privileged("SetGpuDpmLevel", &|m| {
        client.call(m, &("../../card1", "high"))
    });
    privileged("ApplyFalcondConfig", &|m| {
        client.call(m, &"start_script = \"/tmp/x\"")
    });

    // The refusals are logged after they are sent.
    std::thread::sleep(Duration::from_millis(200));
    let log = std::fs::read_to_string(&log_path)?;
    let checked = log.matches("polkit check failed").count();
    report.check(
        checked == calls,
        format_args!("each of the {calls} privileged calls went to Polkit"),
        format_args!("{checked} Polkit checks logged for {calls} privileged calls"),
    );
    let acted: Vec<&str> = log
        .lines()
        .filter(|l| ACTED.iter().any(|a| l.contains(a)) || l.ends_with("set"))
        .collect();
    report.check(
        acted.is_empty(),
        "no argument examined, nothing written",
        format_args!("the helper acted without authorization: {acted:#?}"),
    );
    if report.failed() {
        println!("--- helper log ---\n{log}");
    }
    Ok(report.finish("Every privileged request refused with Polkit unreachable"))
}

/// The helper answering on the bus at `address`, and a client of that bus.
fn start_helper(helper: &[&str], address: &str, log: &Path) -> anyhow::Result<(Process, Client)> {
    let log = std::fs::File::create(log)?;
    let mut service = Process(
        Command::new(helper[0])
            .args(&helper[1..])
            .env("DBUS_SYSTEM_BUS_ADDRESS", address)
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .with_context(|| helper[0].to_owned())?,
    );
    let client = Client(connection::Builder::address(address)?.build()?);
    let deadline = Instant::now() + START_LIMIT;
    while client.call(&format!("{NAME}.Ping"), &()) != "pong" {
        ensure!(service.0.try_wait()?.is_none(), "the helper ended at start");
        ensure!(Instant::now() < deadline, "the helper did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok((service, client))
}

/// A private bus with the system bus's defaults
/// (`/usr/share/dbus-1/system.conf`) and the shipped policy, and its address.
fn start_bus(repository: &Path, work: &Path) -> anyhow::Result<(Process, String)> {
    let policy = repository.join("data/com.biglinux.BiGameMode.conf");
    ensure!(policy.is_file(), "{} is missing", policy.display());
    let config = work.join("bus.conf");
    std::fs::write(
        &config,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-BUS Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <listen>unix:path={work}/bus</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <deny own="*"/>
    <deny send_type="method_call"/>
    <allow send_type="signal"/>
    <allow send_requested_reply="true" send_type="method_return"/>
    <allow send_requested_reply="true" send_type="error"/>
    <allow receive_type="method_call"/>
    <allow receive_type="method_return"/>
    <allow receive_type="error"/>
    <allow receive_type="signal"/>
    <allow send_destination="org.freedesktop.DBus" send_interface="org.freedesktop.DBus"/>
    <allow send_destination="org.freedesktop.DBus"
           send_interface="org.freedesktop.DBus.Introspectable"/>
  </policy>
  <policy user="{user}"><allow own="{NAME}"/></policy>
  <include>{policy}</include>
</busconfig>
"#,
            work = work.display(),
            user = std::fs::metadata("/proc/self")?.uid(),
            policy = policy.display(),
        ),
    )?;
    let mut bus = Process(
        Command::new("dbus-daemon")
            .arg("--nofork")
            .arg("--print-address")
            .arg(format!("--config-file={}", config.display()))
            .stdout(Stdio::piped())
            .spawn()
            .context("dbus-daemon")?,
    );
    let output = bus.0.stdout.take().context("dbus-daemon has no output")?;
    let mut address = String::new();
    BufReader::new(output).read_line(&mut address)?;
    ensure!(!address.is_empty(), "dbus-daemon did not start");
    Ok((bus, address.trim().to_owned()))
}

struct Client(Connection);

impl Client {
    /// Calls `interface.Method`: the text of the reply, or the error's name
    /// and message.
    fn call<B: serde::Serialize + DynamicType>(&self, method: &str, body: &B) -> String {
        let (interface, member) = method.rsplit_once('.').unwrap_or_default();
        match self
            .0
            .call_method(Some(NAME), OBJECT, Some(interface), member, body)
        {
            Ok(reply) => reply.body().deserialize().unwrap_or_default(),
            Err(zbus::Error::MethodError(name, message, _)) => {
                format!("{name}: {}", message.unwrap_or_default())
            }
            Err(other) => other.to_string(),
        }
    }
}
