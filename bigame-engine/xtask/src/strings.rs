//! The translation template, `locale/bigame-mode.pot`.
//!
//! xgettext has no Rust mode, so the literals given to the application's own
//! markers are read here: `i18n`, `ni18n` and, for text the core builds for
//! the interface to translate, `N_`.

use anyhow::{Context, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Files that define the markers rather than use them.
const DEFINERS: [&str; 2] = [
    "bigame-engine/bigame-core/src/text.rs",
    "bigame-engine/bigame-ui/src/i18n.rs",
];

/// What the package translates in the `AppStream` file and in the Polkit
/// policy. A tag with attributes (an `xml:lang` twin) is not a source string.
const METAINFO_TAGS: [&str; 5] = ["name", "summary", "caption", "p", "li"];
const POLICY_TAGS: [&str; 2] = ["description", "message"];

#[derive(Debug, PartialEq)]
struct Message {
    text: String,
    plural: Option<String>,
    line: usize,
}

/// Writes the template from the sources.
pub fn write(repository: &Path) -> anyhow::Result<ExitCode> {
    let messages = collect(repository)?;
    let date = Command::new("date").arg("+%Y-%m-%d %H:%M%z").output()?;
    ensure!(date.status.success(), "date failed");
    let template = render(&messages, String::from_utf8(date.stdout)?.trim());
    std::fs::write(template_path(repository), template)?;
    println!(
        "wrote locale/bigame-mode.pot with {} strings",
        messages.len()
    );
    Ok(ExitCode::SUCCESS)
}

/// Fails when a translator would not find every string in the template.
pub fn check(repository: &Path) -> anyhow::Result<ExitCode> {
    let generated = render(&collect(repository)?, "");
    let current = std::fs::read_to_string(template_path(repository))
        .context("locale/bigame-mode.pot cannot be read")?;
    ensure!(
        translatable(&current).eq(translatable(&generated)),
        "locale/bigame-mode.pot is out of date; run cargo xtask strings"
    );
    println!("locale/bigame-mode.pot is up to date");
    Ok(ExitCode::SUCCESS)
}

fn template_path(repository: &Path) -> PathBuf {
    repository.join("locale/bigame-mode.pot")
}

/// The template without its date and source references: a moved line changes
/// no string and must not fail a build.
fn translatable(template: &str) -> impl Iterator<Item = &str> {
    template
        .lines()
        .filter(|l| !l.starts_with("#:") && !l.starts_with("\"POT-Creation-Date:"))
}

#[derive(Default)]
struct Entry {
    plural: Option<String>,
    references: BTreeSet<String>,
}

/// Every message of the files `locale/POTFILES.in` lists, after checking that
/// it and `locale/LINGUAS` are complete.
fn collect(repository: &Path) -> anyhow::Result<BTreeMap<String, Entry>> {
    let locale = repository.join("locale");
    let words = |file: &str| -> anyhow::Result<BTreeSet<String>> {
        let text = std::fs::read_to_string(locale.join(file)).with_context(|| file.to_owned())?;
        Ok(text.split_whitespace().map(str::to_owned).collect())
    };

    let mut catalogues = BTreeSet::new();
    for file in std::fs::read_dir(&locale)? {
        let path = file?.path();
        if path.extension().is_some_and(|e| e == "po") {
            catalogues.extend(path.file_stem().map(|s| s.to_string_lossy().into_owned()));
        }
    }
    ensure!(
        words("LINGUAS")? == catalogues,
        "locale/LINGUAS must list every catalogue in locale/, and only those: {catalogues:?}"
    );

    let listed = words("POTFILES.in")?;
    let mut entries = BTreeMap::<String, Entry>::new();
    for name in &listed {
        let path = repository.join(name);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("{name}, listed in locale/POTFILES.in"))?;
        let messages = match path.extension().and_then(|e| e.to_str()) {
            Some("rs") => rust_messages(&text),
            Some("desktop") => desktop_messages(&text),
            Some("xml") => tagged_messages(&text, &METAINFO_TAGS),
            Some("policy") => tagged_messages(&text, &POLICY_TAGS),
            _ => bail!("{name}, listed in locale/POTFILES.in, is of no known kind"),
        };
        for message in messages {
            let entry = entries.entry(message.text).or_default();
            entry.references.insert(format!("{name}:{}", message.line));
            entry.plural = message.plural.or(entry.plural.take());
        }
    }

    let unlisted: Vec<String> = rust_sources(&repository.join("bigame-engine"))?
        .iter()
        .filter_map(|path| {
            let name = path.strip_prefix(repository).ok()?.to_str()?;
            let has_text = !rust_messages(&std::fs::read_to_string(path).ok()?).is_empty();
            (has_text && !listed.contains(name) && !DEFINERS.contains(&name))
                .then(|| name.to_owned())
        })
        .collect();
    ensure!(
        unlisted.is_empty(),
        "these files have translatable strings but are not in locale/POTFILES.in: {unlisted:?}"
    );
    Ok(entries)
}

/// The Rust files of the application's crates (`bigame-*/src`).
fn rust_sources(workspace: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut directories: Vec<PathBuf> = std::fs::read_dir(workspace)?
        .flatten()
        .filter(|d| d.file_name().to_string_lossy().starts_with("bigame-"))
        .map(|d| d.path().join("src"))
        .collect();
    let mut sources = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                sources.push(path);
            }
        }
    }
    sources.sort();
    Ok(sources)
}

fn rust_messages(source: &str) -> Vec<Message> {
    let line = |at: usize| source[..at].matches('\n').count() + 1;
    let mut messages = Vec::new();
    for marker in ["i18n", "N_"] {
        for (at, arguments) in calls(source, marker) {
            // Anything but a literal has nothing to extract here.
            if let Some((text, _)) = literal(arguments)
                && !text.is_empty()
            {
                let line = line(at);
                messages.push(Message {
                    text,
                    plural: None,
                    line,
                });
            }
        }
    }
    for (at, arguments) in calls(source, "ni18n") {
        if let Some((text, rest)) = literal(arguments)
            && let Some(second) = rest.trim_start().strip_prefix(',')
            && let Some((plural, _)) = literal(second.trim_start())
        {
            messages.push(Message {
                text,
                plural: Some(plural),
                line: line(at),
            });
        }
    }
    messages
}

/// Where `name(` is called, and the text after the parenthesis.
fn calls<'a>(source: &'a str, name: &'a str) -> impl Iterator<Item = (usize, &'a str)> {
    source.match_indices(name).filter_map(move |(at, _)| {
        let is_part_of_a_longer_name = source[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let arguments = source[at + name.len()..].trim_start().strip_prefix('(')?;
        (!is_part_of_a_longer_name).then(|| (at, arguments.trim_start()))
    })
}

/// The string literal `source` starts with, as the program sees it, and the
/// text after it.
fn literal(source: &str) -> Option<(String, &str)> {
    if let Some(raw) = source.strip_prefix('r') {
        let hashes = raw.len() - raw.trim_start_matches('#').len();
        let text = raw[hashes..].strip_prefix('"')?;
        return text
            .split_once(&format!("\"{}", "#".repeat(hashes)))
            .map(|(value, rest)| (value.to_owned(), rest));
    }

    let mut rest = source.strip_prefix('"')?;
    let mut value = String::new();
    loop {
        let next = rest.chars().next()?;
        rest = &rest[next.len_utf8()..];
        match next {
            '"' => return Some((value, rest)),
            '\\' => {
                let escape = rest.chars().next()?;
                rest = &rest[escape.len_utf8()..];
                match escape {
                    // Skips the line's end and the next line's indentation.
                    '\n' => rest = rest.trim_start_matches([' ', '\t', '\n', '\r']),
                    'u' => {
                        let (digits, after) = rest.strip_prefix('{')?.split_once('}')?;
                        let code = u32::from_str_radix(&digits.replace('_', ""), 16).ok()?;
                        value.push(char::from_u32(code)?);
                        rest = after;
                    }
                    'x' => {
                        value.push(u8::from_str_radix(rest.get(..2)?, 16).ok()?.into());
                        rest = &rest[2..];
                    }
                    'n' => value.push('\n'),
                    't' => value.push('\t'),
                    'r' => value.push('\r'),
                    '0' => value.push('\0'),
                    other => value.push(other),
                }
            }
            other => value.push(other),
        }
    }
}

/// The untranslated `Name=`, `GenericName=`, `Comment=` and `Keywords=`.
fn desktop_messages(source: &str) -> Vec<Message> {
    let keys = ["Name", "GenericName", "Comment", "Keywords"];
    source
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let (key, value) = line.split_once('=')?;
            let text = value.trim();
            (keys.contains(&key.trim()) && !text.is_empty()).then(|| Message {
                text: text.to_owned(),
                plural: None,
                line: index + 1,
            })
        })
        .collect()
}

/// The text of `<tag>text</tag>` on one line, for each of `tags`.
fn tagged_messages(source: &str, tags: &[&str]) -> Vec<Message> {
    let mut messages = Vec::new();
    for (index, line) in source.lines().enumerate() {
        for tag in tags {
            for part in line.split(&format!("<{tag}>")).skip(1) {
                let Some((text, _)) = part.split_once(&format!("</{tag}>")) else {
                    continue;
                };
                let text = text.trim();
                if !text.is_empty() && !text.contains('<') && !text.starts_with('&') {
                    messages.push(Message {
                        text: text.to_owned(),
                        plural: None,
                        line: index + 1,
                    });
                }
            }
        }
    }
    messages
}

fn render(entries: &BTreeMap<String, Entry>, date: &str) -> String {
    let mut out = format!(
        r#"# Translation template for Big Game Mode.
# Copyright (C) Rafael Ruscher
# This file is distributed under the same license as the bigame-mode package.
#
msgid ""
msgstr ""
"Project-Id-Version: bigame-mode\n"
"Report-Msgid-Bugs-To: https://github.com/biglinux/bigamemode/issues\n"
"POT-Creation-Date: {date}\n"
"PO-Revision-Date: YEAR-MO-DA HO:MI+ZONE\n"
"Last-Translator: FULL NAME <EMAIL@ADDRESS>\n"
"Language-Team: LANGUAGE <LL@li.org>\n"
"Language: \n"
"MIME-Version: 1.0\n"
"Content-Type: text/plain; charset=UTF-8\n"
"Content-Transfer-Encoding: 8bit\n"
"Plural-Forms: nplurals=INTEGER; plural=EXPRESSION;\n"
"#
    );
    let quoted = |text: &str| {
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\t', "\\t")
    };
    for (text, entry) in entries {
        out.push('\n');
        for reference in &entry.references {
            let _ = writeln!(out, "#: {reference}");
        }
        let _ = writeln!(out, "msgid \"{}\"", quoted(text));
        if let Some(plural) = &entry.plural {
            let _ = writeln!(out, "msgid_plural \"{}\"", quoted(plural));
            out.push_str("msgstr[0] \"\"\nmsgstr[1] \"\"\n");
        } else {
            out.push_str("msgstr \"\"\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(messages: &[Message]) -> Vec<(&str, Option<&str>, usize)> {
        messages
            .iter()
            .map(|m| (m.text.as_str(), m.plural.as_deref(), m.line))
            .collect()
    }

    /// The package build runs the tests, so a string missing from the
    /// template stops it.
    #[test]
    fn the_template_is_current() {
        let checked = check(&crate::repository().unwrap()).unwrap();
        assert_eq!(checked, ExitCode::SUCCESS);
    }

    #[test]
    fn a_message_is_the_string_the_program_asks_for() {
        let source = r##"
            i18n("plain");
            i18n (
                "two \
                 lines"
            );
            N_("\"\u{2192}\x41\tb\\"); i18n(r#"raw "x" \n"#); i18n(variable); i18n("");
            my_i18n("another function");
            ni18n("%n game", "%n games", count);
            ni18n(one, "not literal", count);
        "##;
        assert_eq!(
            texts(&rust_messages(source)),
            [
                ("plain", None, 2),
                ("two lines", None, 3),
                ("raw \"x\" \\n", None, 7),
                ("\"→A\tb\\", None, 7),
                ("%n game", Some("%n games"), 9),
            ]
        );
    }

    #[test]
    fn only_untranslated_entries_are_read_from_data_files() {
        let desktop = "[Desktop Entry]\nName=Game\nName[pt_BR]=Jogo\nExec=game\nComment=\n";
        assert_eq!(texts(&desktop_messages(desktop)), [("Game", None, 2)]);
        let xml = "<p>One</p><p>Two <b>x</b></p>\n<p xml:lang=\"pt\">Um</p><li> Three </li>";
        assert_eq!(
            texts(&tagged_messages(xml, &METAINFO_TAGS)),
            [("One", None, 1), ("Three", None, 2)]
        );
    }
}
