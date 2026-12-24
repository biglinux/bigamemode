//! The privileged helper refuses every privileged request it cannot
//! authorize, before acting on it, and every value it does not take from a
//! caller it did authorize.
//!
//! It runs on a private bus as an ordinary user: first with no Polkit there,
//! the fail-closed case, then with a stand-in that answers no, then yes. Once
//! Polkit answers, a method is sent only values the helper refuses, and one
//! that takes none is called only while the answer is no. The bus applies the
//! shipped policy (`data/com.biglinux.BiGameMode.conf`) over the system bus's
//! own defaults; only the right to own the names, root's in the policies, is
//! repeated for the user running the test.

use crate::report::Report;
use anyhow::{Context, ensure};
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, connection};
use zbus::zvariant::{DynamicType, OwnedValue, StructureBuilder};

const NAME: &str = "com.biglinux.BiGameMode";
const OBJECT: &str = "/com/biglinux/BiGameMode";
const INTROSPECT: &str = "org.freedesktop.DBus.Introspectable.Introspect";
const POLKIT: &str = "org.freedesktop.PolicyKit1";
const START_LIMIT: Duration = Duration::from_secs(10);
/// A method that panics never answers.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);

/// The helper's own refusal. The bus's "Rejected send message" instead would
/// mean its policy no longer lets the method through.
const DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied: authorization";

/// The action each method asks Polkit for.
const ACTIONS: [(&str, &str); 9] = [
    ("SaveProfile", "com.biglinux.bigamemode.manage-profiles"),
    ("DeleteProfile", "com.biglinux.bigamemode.manage-profiles"),
    ("ApplyFalcondConfig", "com.biglinux.bigamemode.write-config"),
    ("SetVCacheMode", "com.biglinux.bigamemode.set-vcache"),
    ("SetCpuGovernor", "com.biglinux.bigamemode.set-cpu"),
    ("SetCpuEpp", "com.biglinux.bigamemode.set-cpu"),
    ("SetGpuDpmLevel", "com.biglinux.bigamemode.set-gpu"),
    ("SetGameBackend", "com.biglinux.bigamemode.control-backend"),
    (
        "ReleaseGameBackend",
        "com.biglinux.bigamemode.control-backend",
    ),
];

/// The methods that need no authorization.
const OPEN: [&str; 1] = ["Ping"];

/// Arguments that only one check of the method refuses, and what its answer
/// says. A value the kernel does not offer gets another reason where it lists
/// none at all.
const REFUSED: [(&str, &[&str], &str); 11] = [
    ("SaveProfile", &["a/b", "name = \"a/b\""], "character: '/'"),
    (
        "SaveProfile",
        &["game.exe", "name = \"game.exe\"\nstart_script = \"/tmp/x\""],
        "start_script",
    ),
    ("DeleteProfile", &["a/b"], "character: '/'"),
    ("ApplyFalcondConfig", &["admin_note = keep"], "admin_note"),
    ("SetVCacheMode", &["balanced"], "V-Cache mode"),
    ("SetCpuGovernor", &["no/such"], "characters"),
    ("SetCpuGovernor", &["nosuch"], ""),
    ("SetCpuEpp", &["no/such"], "characters"),
    ("SetCpuEpp", &["nosuch"], ""),
    ("SetGpuDpmLevel", &["cardx", "auto"], "DRM card"),
    ("SetGpuDpmLevel", &["card999", "high"], "DPM level"),
];

/// What the helper logs once it examines an argument and refuses it.
const EXAMINED: &str = "rejected an invalid argument";

/// What the helper logs once it acts.
const ACTED: [&str; 6] = [
    "saved", "deleted", "written", " set ", "switched", "released",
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
    check_bus_policy(&client, &mut report);
    let actions = std::fs::read_to_string(repository.join("data/com.biglinux.BiGameMode.policy"))?;
    check_actions(&client, &actions, &mut report);
    let calls = check_without_polkit(&client, &mut report);

    let polkit = Arc::new(Polkit::default());
    let _authority = connection::Builder::address(address.as_str())?
        .serve_at(
            "/org/freedesktop/PolicyKit1/Authority",
            Authority(Arc::clone(&polkit)),
        )?
        .name(POLKIT)?
        .build()?;
    check_denied(&client, &polkit, &mut report);
    let log = settled_log(&log_path)?;
    let checked = log.matches("polkit check failed").count();
    report.check(
        checked == calls,
        format_args!("each of the {calls} calls without Polkit was sent to it"),
        format_args!("{checked} failed Polkit checks logged for {calls} calls"),
    );
    let acted: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(EXAMINED) || is_act(line))
        .collect();
    report.check(
        acted.is_empty(),
        "no argument examined, nothing written",
        format_args!("the helper acted without authorization: {acted:#?}"),
    );

    polkit.says_yes.store(true, Ordering::Relaxed);
    check_values(&client, &polkit, &mut report)?;
    let log = settled_log(&log_path)?;
    let acted: Vec<&str> = log
        .lines()
        .filter(|line| !line.contains(EXAMINED) && is_act(line))
        .collect();
    report.check(
        acted.is_empty(),
        "nothing written for a refused value",
        format_args!("the helper acted on a refused value: {acted:#?}"),
    );
    if report.failed() {
        println!("--- helper log ---\n{log}");
    }
    Ok(report.finish("Every request without authorization or with a refused value is refused"))
}

/// The helper's log once it holds the calls already answered: a refusal is
/// logged after it is sent.
fn settled_log(path: &Path) -> anyhow::Result<String> {
    std::thread::sleep(Duration::from_millis(200));
    Ok(std::fs::read_to_string(path)?)
}

fn is_act(line: &str) -> bool {
    ACTED.iter().any(|act| line.contains(act)) || line.ends_with("set")
}

fn check_bus_policy(client: &Client, report: &mut Report) {
    println!("Bus policy (the shipped file):");
    for (what, method, expected) in [
        ("Ping", "com.biglinux.BiGameMode.Ping", "pong"),
        ("Peer", "org.freedesktop.DBus.Peer.Ping", ""),
        ("Introspectable", INTROSPECT, "<node"),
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
}

/// `policy` is the shipped Polkit policy. An action missing from it is one no
/// administrator can grant.
fn check_actions(client: &Client, policy: &str, report: &mut Report) {
    println!("Methods and actions:");
    let introspection = client.call(INTROSPECT, &());
    let interface = introspection
        .split("<interface name=\"")
        .find(|interface| interface.starts_with(&format!("{NAME}\"")))
        .unwrap_or_default();
    let published = quoted_after(interface, "<method name=\"");
    let known = ACTIONS
        .iter()
        .map(|(method, _)| *method)
        .chain(OPEN)
        .collect();
    report.check(
        published == known,
        "every published method is tested here",
        format_args!("published {published:?}, tested {known:?}"),
    );
    let shipped = quoted_after(policy, "<action id=\"");
    let asked = ACTIONS.iter().map(|(_, action)| *action).collect();
    report.check(
        shipped == asked,
        "the policy file has the actions asked for, and no other",
        format_args!("the policy file has {shipped:?}, the helper asks for {asked:?}"),
    );
}

/// What stands between each `opening` and the next quote.
fn quoted_after<'a>(xml: &'a str, opening: &str) -> BTreeSet<&'a str> {
    xml.split(opening)
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

/// Returns the number of calls made.
fn check_without_polkit(client: &Client, report: &mut Report) -> usize {
    println!("Privileged methods, with Polkit unreachable:");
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
    calls
}

fn check_denied(client: &Client, polkit: &Polkit, report: &mut Report) {
    println!("Refused when Polkit answers no:");
    let mut denied = |method: &str, call: &dyn Fn(&str) -> String| {
        let action = action_of(method);
        let answer = call(&format!("{NAME}.{method}"));
        let asked = polkit.asked();
        report.check(
            answer.contains(&format!("AccessDenied: not authorized for {action}"))
                && asked == [client.asking(action)],
            format_args!("{method}: {action}"),
            format_args!("{method}: {answer}; Polkit was asked {asked:?}"),
        );
    };
    for (method, values, _) in REFUSED {
        denied(method, &|m| client.call_with(m, values));
    }
    denied("SetGameBackend", &|m| client.call(m, &true));
    denied("ReleaseGameBackend", &|m| client.call(m, &()));
}

fn check_values(client: &Client, polkit: &Polkit, report: &mut Report) -> anyhow::Result<()> {
    println!("Values refused when Polkit answers yes:");
    let mut refused = |method: &str, values: &[&str], answer: &str, reason: &str| {
        let asked = polkit.asked();
        report.check(
            answer.contains("InvalidArgs")
                && answer.contains(reason)
                && asked == [client.asking(action_of(method))],
            format_args!("{method} {values:?}"),
            format_args!("{method} {values:?}: {answer}; Polkit was asked {asked:?}"),
        );
    };
    for (method, values, reason) in REFUSED {
        let answer = client.call_with(&format!("{NAME}.{method}"), values);
        refused(method, values, &answer, reason);
    }
    // Most names of root's processes are refused as a system's own already.
    for name in root_process_names()? {
        let profile = format!("name = \"{name}\"");
        let answer = client.call(&format!("{NAME}.SaveProfile"), &(&name, &profile));
        if answer.contains("is a system process") {
            polkit.asked();
            continue;
        }
        refused(
            "SaveProfile",
            &[&name, &profile],
            &answer,
            "running as root",
        );
        return Ok(());
    }
    report.check(false, "", "no process running as root has a name to try");
    Ok(())
}

fn action_of(method: &str) -> &'static str {
    ACTIONS
        .iter()
        .find_map(|(name, action)| (*name == method).then_some(*action))
        .unwrap_or("no action")
}

/// The names of the processes running as root that could be a profile's,
/// oldest first: those still run when the helper looks.
fn root_process_names() -> anyhow::Result<Vec<String>> {
    let mut processes: Vec<u32> = std::fs::read_dir("/proc")?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    processes.sort_unstable();
    Ok(processes
        .into_iter()
        .filter_map(|id| {
            let status = std::fs::read_to_string(format!("/proc/{id}/status")).ok()?;
            let name = status.lines().next()?.strip_prefix("Name:\t")?;
            let is_plain = name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            (is_plain && status.contains("\nUid:\t0\t0\t")).then(|| name.to_owned())
        })
        .collect())
}

/// Who asked for what: the kind of subject, its name, the action and the flags.
type Asked = (String, String, String, u32);

#[derive(Default)]
struct Polkit {
    says_yes: AtomicBool,
    asked: Mutex<Vec<Asked>>,
}

impl Polkit {
    /// What it was asked since the last time this was called.
    fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.asked.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// The part of Polkit the helper uses.
struct Authority(Arc<Polkit>);

#[zbus::interface(name = "org.freedesktop.PolicyKit1.Authority")]
impl Authority {
    fn check_authorization(
        &self,
        subject: (String, HashMap<String, OwnedValue>),
        action: String,
        details: HashMap<String, String>,
        flags: u32,
        cancellation: &str,
    ) -> ((bool, bool, HashMap<String, String>),) {
        let _ = (details, cancellation);
        let (kind, subject) = subject;
        let name = subject
            .get("name")
            .and_then(|name| name.downcast_ref().ok());
        self.0
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((kind, name.unwrap_or_default(), action, flags));
        let says_yes = self.0.says_yes.load(Ordering::Relaxed);
        ((says_yes, false, HashMap::new()),)
    }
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
    let client = Client(
        connection::Builder::address(address)?
            .method_timeout(ANSWER_LIMIT)
            .build()?,
    );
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
    <allow send_destination="{POLKIT}"/>
  </policy>
  <policy user="{user}"><allow own="{NAME}"/><allow own="{POLKIT}"/></policy>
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
    /// What Polkit is to be asked for a call of this client, which cannot wait
    /// for a password.
    fn asking(&self, action: &str) -> Asked {
        let name = self.0.unique_name().map(ToString::to_string);
        let kind = "system-bus-name".to_owned();
        (kind, name.unwrap_or_default(), action.to_owned(), 0)
    }

    /// [`Self::call`] with `values` as the arguments.
    fn call_with(&self, method: &str, values: &[&str]) -> String {
        let body = values
            .iter()
            .fold(StructureBuilder::new(), |body, value| {
                body.add_field(*value)
            })
            .build();
        match body {
            Ok(body) => self.call(method, &body),
            Err(error) => error.to_string(),
        }
    }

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
