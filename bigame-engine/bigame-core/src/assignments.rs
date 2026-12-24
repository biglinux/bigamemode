//! The `key = value` lines of falcond's files.
//!
//! [`strict`] is what the privileged helper takes and writes: text falcond
//! reads in one way only. [`loose`] reads a file that is there already,
//! whoever wrote it.

/// Largest accepted configuration or profile payload (64 KiB).
///
/// Real profiles are a few hundred bytes. An unauthenticated peer never gets
/// this far — authorization comes first — so this bounds what an authorized
/// caller can make the helper write into a file falcond then parses as root.
const MAX_PAYLOAD: usize = 64 * 1024;

/// One `key = value` assignment of falcond's configuration format, read
/// strictly: the key, then the value as written.
///
/// falcond's parser (`otter_conf`) does not need a line break after a value:
/// it reads the next identifier on the same line. A reader that looks only
/// at the first `=` of a line would then see one key where falcond sees
/// two — `idle_inhibit = true start_script = "…"` hides a script hook. So
/// every line must be exactly one assignment, and a value is either a bare
/// word or a quoted string with no quote, backslash or `#` inside, after
/// which nothing may follow.
fn assignment(line: &str) -> Result<Option<(&str, &str)>, String> {
    // No other white space: falcond's parser stops at a no-break space.
    let blank = [' ', '\t'];
    let line = line.trim_matches(blank);
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let bad = || format!("not one plain `key = value` assignment: {line:?}");
    let (key, rest) = line.split_once('=').ok_or_else(bad)?;
    let key = key.trim_end_matches(blank);
    let first = key.chars().next().ok_or_else(bad)?;
    if !(first.is_ascii_lowercase() || first == '_')
        || !key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(bad());
    }
    let value = rest.trim_start_matches(blank);
    let plain = |s: &str| !s.contains(['"', '\\', '#']);
    let ok = if let Some(inner) = value.strip_prefix('"') {
        inner.strip_suffix('"').is_some_and(plain)
    } else {
        !value.is_empty()
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))
    };
    if !ok {
        return Err(bad());
    }
    Ok(Some((key, value)))
}

/// Settings falcond reads as a boolean.
const BOOL_KEYS: &[&str] = &[
    "enable_performance_mode",
    "performance_mode",
    "idle_inhibit",
    "dmem_protect",
    "disable_split_lock",
    "fg_perf_mode",
    "fg_hdr",
];

/// How often falcond may rescan the process list, in milliseconds: never a
/// busy loop, never effectively off.
const POLL_INTERVAL_MS: std::ops::RangeInclusive<u32> = 100..=600_000;

/// Whether `value` is one `key` can take, where that is known for certain:
/// booleans and falcond's scan interval. The rest keep the general grammar.
fn value_fits(key: &str, value: &str) -> Result<(), String> {
    if BOOL_KEYS.contains(&key) && !matches!(value, "true" | "false") {
        return Err(format!("{key} must be true or false"));
    }
    if key == "poll_interval_ms"
        && !value
            .parse::<u32>()
            .is_ok_and(|ms| POLL_INTERVAL_MS.contains(&ms))
    {
        return Err(format!(
            "poll_interval_ms must be between {} and {}",
            POLL_INTERVAL_MS.start(),
            POLL_INTERVAL_MS.end()
        ));
    }
    Ok(())
}

/// Every assignment of `content`, each key once, its value as written, when
/// falcond can read it in no other way.
///
/// # Errors
/// Returns an error for a text over [`MAX_PAYLOAD`], control characters, a
/// line that is not one plain assignment, a key given twice, or a value its
/// key cannot take.
pub fn strict(content: &str) -> Result<Vec<(&str, &str)>, String> {
    if content.len() > MAX_PAYLOAD {
        return Err(format!("payload exceeds {MAX_PAYLOAD} bytes"));
    }
    if content
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("content contains control characters".into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in content.lines() {
        let Some((key, value)) = assignment(line)? else {
            continue;
        };
        if !seen.insert(key) {
            return Err(format!("{key} is given more than once"));
        }
        value_fits(key, value.trim_matches('"'))?;
        out.push((key, value));
    }
    Ok(out)
}

/// The settings of `replaced`, a profile's file, that a save as `name` over
/// it may repeat with the very values they have, scripts and unknown keys
/// included.
///
/// None when falcond could read `replaced` otherwise, or match another
/// process by it: a script it runs for another game, or not at all, would
/// run for `name` after the save.
#[must_use]
pub fn kept_lines<'a>(name: &str, replaced: &'a str) -> Vec<(&'a str, &'a str)> {
    let quoted = format!("\"{name}\"");
    strict(replaced)
        .ok()
        .filter(|settings| settings.contains(&("name", &quoted)))
        .unwrap_or_default()
}

/// Every line of `content` with a `=`, as its key and its value as written,
/// without comments. A key given twice comes twice: falcond uses the last.
pub fn loose(content: &str) -> impl Iterator<Item = (&str, &str)> {
    content.lines().filter_map(|line| {
        let (key, value) = without_comment(line).split_once('=')?;
        Some((key.trim(), value.trim()))
    })
}

fn without_comment(line: &str) -> &str {
    let mut is_quoted = false;
    let comment = line.find(|c| {
        is_quoted ^= c == '"';
        c == '#' && !is_quoted
    });
    &line[..comment.unwrap_or(line.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_ends_a_value_only_outside_quotes() {
        let text =
            "# name = \"no\"\nname = \"C# Game\" # note\nperformance_mode = true # on\n\nword\n";
        assert_eq!(
            loose(text).collect::<Vec<_>>(),
            [("name", "\"C# Game\""), ("performance_mode", "true")]
        );
    }

    #[test]
    fn an_oversized_or_binary_text_is_refused() {
        let comment = |bytes: usize| "#".repeat(bytes);
        assert!(strict(&comment(MAX_PAYLOAD)).is_ok());
        assert!(strict(&comment(MAX_PAYLOAD + 1)).is_err());
        assert!(strict("# has\0nul").is_err());
    }

    #[test]
    fn only_a_plain_file_for_the_same_name_lends_its_lines() {
        let hook = ("start_script", "\"/opt/x\"");
        let plain = "name = \"Game.exe\"\nstart_script = \"/opt/x\"\n";
        assert!(kept_lines("Game.exe", plain).contains(&hook));
        for other in [
            "name = \"game.exe\"\nstart_script = \"/opt/x\"\n",
            "name = \"Game.exe\" # note\nstart_script = \"/opt/x\"\n",
            "name = \"Game.exe\"\nstart_script = \"/opt/x\"\nname = \"Game.exe\"\n",
            "",
        ] {
            assert!(kept_lines("Game.exe", other).is_empty(), "{other}");
        }
    }
}
