//! Putting Tuning's settings back to their defaults: falcond's general
//! configuration and the launch settings, each file copied first.
//!
//! Only what Tuning shows changes; the rest of both files stays
//! ([`crate::config::change_blocking`], [`crate::video_config::change`]).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::{self, FalcondConfig};
use crate::video_config::{self, VideoConfig};

/// What [`restore`] wrote, part by part.
pub struct Restored {
    /// falcond's configuration.
    pub falcond: Result<()>,
    /// `Ok(Some(_))`: saved, but the running session was not updated.
    pub launch: Result<Option<anyhow::Error>>,
    /// lsfg-vk's entries, which follow its general switch.
    pub lsfg: Result<bool>,
}

/// Where the files are copied before [`restore`] changes them.
#[must_use]
pub fn copies_dir() -> PathBuf {
    crate::paths::state_home().join("bigame-mode/before-restore")
}

/// Put every setting Tuning shows back to its default. A file that cannot
/// be copied first is not changed.
#[must_use]
pub fn restore() -> Restored {
    let launch = VideoConfig::default();
    Restored {
        falcond: restore_falcond(),
        launch: restore_launch(&launch),
        lsfg: crate::fg::sync_global_enablement(&launch.frame_gen),
    }
}

fn restore_falcond() -> Result<()> {
    let was = config::read_or_defaults()?;
    let defaults = FalcondConfig::default();
    if was != defaults {
        copy_into(&copies_dir(), Path::new(config::CONFIG_PATH))?;
    }
    config::change_blocking(&was, &defaults)
}

fn restore_launch(defaults: &VideoConfig) -> Result<Option<anyhow::Error>> {
    let was = video_config::load();
    if was != *defaults {
        copy_into(&copies_dir(), &video_config::config_path())?;
    }
    video_config::change(&was, defaults)
}

/// Copy `file` into `dir` under its own name, over an earlier copy.
fn copy_into(dir: &Path, file: &Path) -> Result<()> {
    let name = file.file_name().context("file has no name")?;
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    crate::turbo_preset::write_atomic(&dir.join(name), &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_copied_before_it_changes() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("video.toml");
        let copies = dir.path().join("state/before-restore");
        assert!(copy_into(&copies, &file).is_err());
        for text in ["later = 1\n", "later = 2\n"] {
            std::fs::write(&file, text).unwrap();
            copy_into(&copies, &file).unwrap();
            let copy = std::fs::read_to_string(copies.join("video.toml")).unwrap();
            assert_eq!(copy, text);
        }
    }
}
