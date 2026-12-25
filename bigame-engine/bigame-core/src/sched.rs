//! The sched-ext schedulers a profile can ask for.

/// The names falcond 2.0.14 takes. It does not start with any other in its
/// configuration.
const FALCOND_2_0_14: [&str; 23] = [
    "beerland",
    "bpfland",
    "cake",
    "central",
    "cosmos",
    "flash",
    "flatcg",
    "flow",
    "lavd",
    "layered",
    "nest",
    "p2dq",
    "pair",
    "pandemonium",
    "qmap",
    "rlfifo",
    "rustland",
    "rusty",
    "sdt",
    "simple",
    "tickless",
    "userland",
    "vder",
];

/// Schedulers a falcond profile can name, with `"none"` first: those falcond
/// takes that are also installed. scx-scheds ships others.
#[must_use]
pub fn detect_installed() -> Vec<String> {
    let installed = installed_binaries(std::path::Path::new("/usr/bin"));
    choices(&installed, &known_to_falcond())
}

/// The schedulers falcond says it can switch to in its last status
/// (`AVAILABLE_SCX_SCHEDULERS`), or those falcond 2.0.14 takes when it has
/// not said: it never ran, or found no `scx_loader`.
#[must_use]
pub fn known_to_falcond() -> Vec<String> {
    let said = crate::status::last_written().map_or_else(Vec::new, |s| s.available_scx);
    if said.is_empty() {
        return FALCOND_2_0_14.map(str::to_owned).to_vec();
    }
    said.iter()
        .map(|name| name.strip_prefix("scx_").unwrap_or(name).to_owned())
        .collect()
}

fn installed_binaries(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.strip_prefix("scx_").map(str::to_owned)
                })
                .filter(|n| !n.is_empty() && n != "loader")
                .collect()
        })
        .unwrap_or_default()
}

/// `"none"`, then the installed schedulers falcond knows, sorted.
fn choices(installed: &[String], falcond_knows: &[String]) -> Vec<String> {
    let mut list: Vec<String> = installed
        .iter()
        .filter(|name| falcond_knows.contains(name))
        .cloned()
        .collect();
    list.sort();
    list.dedup();
    list.insert(0, "none".to_owned());
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn only_schedulers_falcond_knows_and_that_are_installed_are_offered() {
        // The lab laptop: scx-scheds 1.1.3, falcond 2.0.2.
        let installed = v(&[
            "beerland", "bpfland", "chaos", "flow", "lavd", "layered", "mlfq", "p2dq",
        ]);
        let falcond = v(&["beerland", "bpfland", "lavd", "p2dq", "rusty"]);
        assert_eq!(
            choices(&installed, &falcond),
            v(&["none", "beerland", "bpfland", "lavd", "p2dq"])
        );
    }

    #[test]
    fn without_falcond_s_list_only_names_it_takes_are_offered() {
        let d = tempfile::tempdir().unwrap();
        for f in ["scx_loader", "scx_lavd", "scx_bpfland", "scx_mlfq", "other"] {
            std::fs::write(d.path().join(f), "").unwrap();
        }
        let installed = installed_binaries(d.path());
        assert_eq!(
            choices(&installed, &v(&FALCOND_2_0_14)),
            v(&["none", "bpfland", "lavd"])
        );
    }
}
