//! Both programs on emulated processors, oldest first.
//!
//! The package is `x86_64`, so it must run on any such processor, not only on
//! the builder's: a falcond built for x86-64-v3 died with SIGILL on a Sandy
//! Bridge. `qemu-x86_64` runs a program with the chosen processor's
//! instructions and CPUID, so an instruction it lacks raises SIGILL and the
//! program's own detection sees that processor.

use crate::authorization;
use crate::report::Report;
use anyhow::{Context, ensure};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitCode};

/// Each processor and the level the application must report on it.
const PROCESSORS: [(&str, u8); 4] = [
    // 2003: SSE2, the x86-64 baseline.
    ("Opteron_G1", 1),
    // AVX, without AVX2 and BMI2.
    ("SandyBridge", 2),
    ("Haswell", 3),
    ("EPYC-Milan", 3),
];

/// One BMI2 instruction, which only the newer processors have.
const SHLX: &str = r#"
fn main() {
    let mut x: u64 = 1;
    unsafe { std::arch::asm!("shlx {0}, {0}, {1}", inout(reg) x, in(reg) 3_u64) };
    assert_eq!(x, 8);
}
"#;

pub fn run(repository: &Path, ui: &Path, daemon: &Path) -> anyhow::Result<ExitCode> {
    let ui = ui.canonicalize()?;
    let daemon = daemon.canonicalize()?;
    let mut report = Report::default();

    println!("QEMU enforces the emulated instruction set:");
    let work = tempfile::tempdir()?;
    let source = work.path().join("shlx.rs");
    let probe = work.path().join("shlx");
    std::fs::write(&source, SHLX)?;
    let built = Command::new("rustc")
        .args(["--edition=2021", "-o"])
        .arg(&probe)
        .arg(&source)
        .status()
        .context("rustc")?;
    ensure!(built.success(), "the probe could not be built");
    let on_haswell = emulated("Haswell", &probe).output()?.status;
    let on_sandy_bridge = emulated("SandyBridge", &probe).output()?.status;
    report.check(
        on_haswell.success() && on_sandy_bridge.signal() == Some(libc::SIGILL),
        "SHLX runs on Haswell and dies with SIGILL on Sandy Bridge",
        format_args!("SHLX: {on_haswell} on Haswell, {on_sandy_bridge} on Sandy Bridge"),
    );

    println!("bigame-ui --diagnostics:");
    for (processor, level) in PROCESSORS {
        let output = emulated(processor, &ui).arg("--diagnostics").output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let detected = text
            .lines()
            .find(|line| line.starts_with("  ISA "))
            .unwrap_or("no ISA line")
            .trim();
        report.check(
            output.status.success() && detected.contains(&format!("x86-64-v{level} ")),
            format_args!("{processor}: runs, {detected}"),
            format_args!("{processor}: {}, {detected}", output.status),
        );
    }

    let daemon = daemon.to_str().context("the helper's path is not UTF-8")?;
    for processor in ["Opteron_G1", "SandyBridge"] {
        println!("bigame-daemon on {processor}:");
        let refused = authorization::run(repository, &["qemu-x86_64", "-cpu", processor, daemon])?;
        report.check(
            refused == ExitCode::SUCCESS,
            format_args!("{processor}: every privileged method refused"),
            format_args!("{processor}: the authorization test failed"),
        );
    }
    Ok(report.finish("Runs on every x86-64 level, from the baseline up"))
}

/// `program` under QEMU, leaving no core dump of an expected SIGILL.
fn emulated(processor: &str, program: &Path) -> Command {
    let mut command = Command::new("prlimit");
    command
        .args(["--core=0", "qemu-x86_64", "-cpu", processor])
        .arg(program);
    command
}
