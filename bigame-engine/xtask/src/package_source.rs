//! A makepkg directory that builds the checked-out commit with the project's
//! own recipe.
//!
//! `pkgbuild/PKGBUILD` fetches main from GitHub, which is right for the
//! distribution's builders and wrong for CI: a pull request would build main.
//! The recipe is taken from HEAD, HEAD is packed beside it, and a source and
//! checksum naming that tarball are appended. Uncommitted edits are not built.

use anyhow::{Context, ensure};
use std::io::Write;
use std::path::Path;
use std::process::{Command, ExitCode};

pub fn run(repository: &Path, directory: &Path) -> anyhow::Result<ExitCode> {
    std::fs::create_dir_all(directory)?;
    ensure!(
        std::fs::read_dir(directory)?.next().is_none(),
        "{} is not empty",
        directory.display()
    );
    let directory = directory.canonicalize()?;
    let git = |arguments: &[&str]| {
        output(
            Command::new("git")
                .arg("-C")
                .arg(repository)
                .args(arguments),
        )
    };
    let commit = git(&["rev-parse", "--verify", "HEAD"])?.trim().to_owned();

    for file in git(&["ls-tree", "--name-only", "HEAD:pkgbuild"])?.lines() {
        let content = git(&["show", &format!("HEAD:pkgbuild/{file}")])?;
        std::fs::write(directory.join(file), content)?;
    }

    // The override replaces the whole source array: right only while the
    // project's own repository is the recipe's single source.
    let recipe = srcinfo(&directory)?;
    let names = fields(&recipe, "pkgname");
    ensure!(names.len() == 1, "expected one pkgname, found {names:?}");
    let name = names[0];
    let sources = sources(&recipe);
    ensure!(
        sources.len() == 1 && sources[0].starts_with(&format!("source = {name}::git+")),
        "the recipe's sources changed, and this task must change with them: {sources:?}"
    );

    let tarball = format!("{name}-{}.tar.gz", &commit[..12]);
    let path = directory.join(&tarball);
    git(&[
        "archive",
        "--format=tar.gz",
        &format!("--prefix={name}/"),
        "-o",
        path.to_str().context("the directory's name is not UTF-8")?,
        &commit,
    ])?;
    let sums = output(Command::new("sha256sum").arg("--").arg(&path))?;
    let checksum = sums.split(' ').next().unwrap_or_default();
    write!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(directory.join("PKGBUILD"))?,
        "\n# --- Added by cargo xtask package-source ---\n\
         # Build commit {commit} from its own tree instead of main from GitHub.\n\
         source=('{tarball}')\nsha256sums=('{checksum}')\n"
    )?;
    let recipe = srcinfo(&directory)?;
    ensure!(
        self::sources(&recipe) == [format!("source = {tarball}")],
        "the source override did not take effect"
    );

    println!("Recipe:  {}", directory.join("PKGBUILD").display());
    println!("Commit:  {commit}");
    println!("Source:  {tarball}");
    println!("SHA-256: {checksum}");
    Ok(ExitCode::SUCCESS)
}

fn srcinfo(directory: &Path) -> anyhow::Result<String> {
    output(
        Command::new("makepkg")
            .arg("--printsrcinfo")
            .current_dir(directory),
    )
}

fn fields<'a>(srcinfo: &'a str, key: &str) -> Vec<&'a str> {
    srcinfo
        .lines()
        .filter_map(|l| l.trim().strip_prefix(key)?.strip_prefix(" = "))
        .collect()
}

/// Every `source` and `source_<architecture>` line.
fn sources(srcinfo: &str) -> Vec<&str> {
    srcinfo
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("source = ") || l.starts_with("source_"))
        .collect()
}

/// The program's standard output; its failure is an error.
fn output(command: &mut Command) -> anyhow::Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command.output().with_context(|| name.clone())?;
    ensure!(
        output.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}
