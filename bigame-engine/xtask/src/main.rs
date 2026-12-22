//! Big Game Mode's development tasks: `cargo xtask` lists them.

mod authorization;
mod bench;
mod isa;
mod legacy_cpu;
mod package_contents;
mod package_source;
mod report;
mod strings;
mod turbo_cycles;

use anyhow::Context;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
usage: cargo xtask TASK

  strings [--check]                 write (or compare) locale/bigame-mode.pot
  authorization PROGRAM [ARG…]      the helper refuses what it cannot authorize
  package-source DIRECTORY          a makepkg directory that builds HEAD
  package-contents PACKAGE DIR      what the built package installs
  isa BINARY [--max-level N]        the x86-64 level a binary's code needs
  legacy-cpu BIGAME_UI BIGAME_DAEMON    both programs on emulated processors
  turbo-cycles [CYCLES]             Turbo on and off, with failures; VM only
  bench TOOL …                      benchmark sessions; `bench` lists the tools";

/// The checkout this runs in. Not the one it was built in: that would check or
/// package another tree than the one asked about.
fn repository() -> anyhow::Result<PathBuf> {
    let here = std::env::current_dir()?;
    here.ancestors()
        .find(|directory| directory.join("bigame-engine/xtask/Cargo.toml").is_file())
        .map(Path::to_path_buf)
        .with_context(|| format!("{} is not in a Big Game Mode checkout", here.display()))
}

fn main() -> anyhow::Result<ExitCode> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["strings"] => strings::write(&repository()?),
        ["strings", "--check"] => strings::check(&repository()?),
        ["authorization", helper @ ..] if !helper.is_empty() => {
            authorization::run(&repository()?, helper)
        }
        ["package-source", directory] => package_source::run(&repository()?, Path::new(directory)),
        ["package-contents", package, directory] => {
            package_contents::run(&repository()?, Path::new(package), Path::new(directory))
        }
        ["isa", binary] => isa::run(Path::new(binary), None),
        ["isa", binary, "--max-level", level] => isa::run(Path::new(binary), Some(level.parse()?)),
        ["legacy-cpu", ui, daemon] => {
            legacy_cpu::run(&repository()?, Path::new(ui), Path::new(daemon))
        }
        ["turbo-cycles"] => turbo_cycles::run(100),
        ["turbo-cycles", "game"] => Ok(turbo_cycles::play()),
        ["turbo-cycles", cycles] => turbo_cycles::run(cycles.parse()?),
        ["bench", ..] => bench::run(&arguments[1..]),
        _ => {
            eprintln!("{USAGE}");
            Ok(ExitCode::from(2))
        }
    }
}
