//! What `/proc/<pid>/stat` says of one process.

use std::path::Path;

/// The fields of one `stat` line that Big Game Mode uses (proc(5)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stat {
    /// The main thread's name, at most 15 bytes of it. The kernel cuts it in
    /// the middle of a letter, whose remains are left out.
    pub comm: String,
    pub state: char,
    pub parent: u32,
    pub flags: u64,
    /// User and system time, in clock ticks.
    pub cpu_ticks: u64,
    /// In clock ticks since boot.
    pub start_ticks: u64,
    pub rss_pages: u64,
}

impl Stat {
    pub(crate) fn of(pid: u32) -> Option<Self> {
        Self::read(&Path::new("/proc").join(pid.to_string()))
    }

    /// From a process's folder in a `/proc`-like tree.
    pub(crate) fn read(proc_dir: &Path) -> Option<Self> {
        Self::parse(&std::fs::read(proc_dir.join("stat")).ok()?)
    }

    fn parse(stat: &[u8]) -> Option<Self> {
        // The name is in parentheses and may hold spaces and parentheses.
        let open = stat.iter().position(|b| *b == b'(')?;
        let close = stat.iter().rposition(|b| *b == b')')?;
        let comm = String::from_utf8_lossy(stat.get(open + 1..close)?);
        let rest = std::str::from_utf8(&stat[close + 1..]).ok()?;
        let fields: Vec<&str> = rest.split_whitespace().collect();
        // Field `n` as proc(5) numbers them; the state is the third.
        let number = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
        Some(Self {
            comm: comm.trim_end_matches('\u{fffd}').to_owned(),
            state: fields.first()?.chars().next()?,
            parent: u32::try_from(number(4)?).ok()?,
            flags: number(9)?,
            cpu_ticks: number(14)?.checked_add(number(15)?)?,
            start_ticks: number(22)?,
            rss_pages: number(24)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REST: &str = "S 2238018 1 1 0 -1 4194304 1 0 0 0 1200 370 0 0 20 0 60 0 8123 9000 77 1";

    #[test]
    fn the_fields_are_read_past_any_name() {
        for (name, comm) in [
            ("SOTTR.exe".as_bytes(), "SOTTR.exe"),
            (b"my game (x) 1", "my game (x) 1"),
            // Cut by the kernel after the first byte of a two-byte letter.
            (b"\xd0\xb8\xd0\xb3\xd1\x80\xd0", "игр"),
        ] {
            let line = [b"2238202 (", name, b") ", REST.as_bytes()].concat();
            assert_eq!(
                Stat::parse(&line),
                Some(Stat {
                    comm: comm.into(),
                    state: 'S',
                    parent: 2_238_018,
                    flags: 4_194_304,
                    cpu_ticks: 1570,
                    start_ticks: 8123,
                    rss_pages: 77,
                })
            );
        }
        for broken in ["", "garbage", ")(", "7 (x) S 3 7 7"] {
            assert_eq!(Stat::parse(broken.as_bytes()), None, "{broken}");
        }
    }

    #[test]
    fn this_process_reads_itself() {
        let stat = Stat::of(std::process::id()).unwrap();
        assert_ne!(stat.parent, 0);
        assert!(stat.start_ticks > 0);
    }
}
