//! The game's window and its focus: xdotool on X11, kdotool under KDE's
//! Wayland session, where xdotool sees only `XWayland` windows and cannot
//! tell which window has focus.

use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Result;

use super::{interrupt, variable};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Windows {
    Xdotool,
    Kdotool,
}

impl Windows {
    fn command(self, arguments: &[&str]) -> Command {
        let mut command = Command::new(match self {
            Self::Xdotool => "xdotool",
            Self::Kdotool => "kdotool",
        });
        command.args(arguments).stderr(Stdio::null());
        if variable("DISPLAY").is_none() {
            command.env("DISPLAY", ":0");
        }
        command
    }

    /// The first line `arguments` print, if they succeed and print one.
    fn ask(self, arguments: &[&str]) -> Option<String> {
        let output = self.command(arguments).output().ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let line = text.lines().next().filter(|l| !l.is_empty())?;
        output.status.success().then(|| line.to_owned())
    }

    /// The first window whose title matches the pattern `name`.
    pub fn find(self, name: &str) -> Option<String> {
        self.ask(&["search", "--name", name])
    }

    pub fn exists(self, window: &str) -> bool {
        self.command(&["getwindowname", window])
            .stdout(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn has_focus(self, window: &str) -> bool {
        self.ask(&["getactivewindow"]).as_deref() == Some(window)
    }

    /// Activates `window` and says whether it took the focus.
    pub fn activate(self, window: &str) -> Result<bool> {
        if !self.has_focus(window) {
            self.ask(&["windowactivate", window]);
        }
        interrupt::pause(Duration::from_secs(1))?;
        Ok(self.has_focus(window))
    }

    /// Holds `keys` through xdotool, long enough for a game that samples key
    /// state once per frame. Not ended by a signal: they are always released.
    pub fn hold(keys: &[&str]) -> Result<()> {
        let send = |action: &str, keys: &mut dyn Iterator<Item = &&str>| {
            let arguments: Vec<&str> = keys.flat_map(|key| [action, key]).collect();
            Self::Xdotool.command(&arguments).status()
        };
        send("keydown", &mut keys.iter())?;
        std::thread::sleep(Duration::from_millis(250));
        send("keyup", &mut keys.iter().rev())?;
        Ok(())
    }
}
