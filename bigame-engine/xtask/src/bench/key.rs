//! One key on a virtual keyboard (uinput), for sessions without an X server
//! to send keys through: the compositor delivers it to the focused window, so
//! the caller checks first that the game has focus.
//!
//! Needs write access to `/dev/uinput` (the `input` group on most
//! distributions).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::thread::sleep;
use std::time::Duration;

use anyhow::{Context, Result};

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;

/// The first key code of each row of letters.
const LETTER_ROWS: [(u16, &str); 3] = [(16, "qwertyuiop"), (30, "asdfghjkl"), (44, "zxcvbnm")];

/// The key code of a-z, 0-9, f1-f12 or a named key.
fn code(name: &str) -> Option<u16> {
    let name = name.to_ascii_lowercase();
    let named = match name.as_str() {
        "esc" => 1,
        "0" => 11,
        "enter" => 28,
        "space" => 57,
        "f11" => 87,
        "f12" => 88,
        "up" => 103,
        "left" => 105,
        "right" => 106,
        "down" => 108,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    if let Some(number) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=10).contains(&number).then_some(58 + number);
    }
    if name.len() != 1 {
        return None;
    }
    if let Ok(digit) = name.parse::<u16>() {
        return Some(1 + digit);
    }
    LETTER_ROWS.iter().find_map(|(first, row)| {
        let place = row.find(&name)?;
        Some(first + u16::try_from(place).ok()?)
    })
}

/// Whether this user may create a virtual keyboard.
pub fn available() -> bool {
    open().is_ok()
}

fn open() -> io::Result<File> {
    OpenOptions::new().write(true).open("/dev/uinput")
}

fn ioctl(device: &File, request: libc::c_ulong, value: u16) -> io::Result<()> {
    // SAFETY: these uinput requests take an integer argument, no pointer.
    let result = unsafe { libc::ioctl(device.as_raw_fd(), request, libc::c_int::from(value)) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Presses `name` and holds it: a game samples key state once per frame, and
/// a tap falls between two samples. Not ended by a signal, so the key is
/// always released.
pub fn press(name: &str, hold: Duration) -> Result<()> {
    let code = code(name).with_context(|| {
        format!("unknown key {name}: a-z, 0-9, f1-f12, enter, esc, space, up, down, left or right")
    })?;
    let mut device = open().context("open /dev/uinput")?;
    ioctl(&device, UI_SET_EVBIT, EV_KEY)?;
    ioctl(&device, UI_SET_KEYBIT, code)?;

    // struct uinput_user_dev: the name, the identity, and force feedback and
    // axes, which a keyboard has none of.
    let mut description = [0u8; size_of::<libc::uinput_user_dev>()];
    let label = b"bigame-bench-keyboard";
    description[..label.len()].copy_from_slice(label);
    for (at, value) in [3u16, 1, 1, 1].into_iter().enumerate() {
        let at = libc::UINPUT_MAX_NAME_SIZE + at * 2;
        description[at..at + 2].copy_from_slice(&value.to_ne_bytes());
    }
    device.write_all(&description)?;
    ioctl(&device, UI_DEV_CREATE, 0)?;
    // The compositor has to see the new device before it takes events.
    sleep(Duration::from_secs(1));

    let mut event = |kind: u16, code: u16, value: i32| {
        let mut event = [0u8; size_of::<libc::input_event>()];
        let at = size_of::<libc::timeval>();
        event[at..at + 2].copy_from_slice(&kind.to_ne_bytes());
        event[at + 2..at + 4].copy_from_slice(&code.to_ne_bytes());
        event[at + 4..at + 8].copy_from_slice(&value.to_ne_bytes());
        device.write_all(&event)
    };
    event(EV_KEY, code, 1)?;
    event(EV_SYN, 0, 0)?;
    sleep(hold);
    event(EV_KEY, code, 0)?;
    event(EV_SYN, 0, 0)?;
    // Closing the device removes it; the release has to be read before that.
    sleep(Duration::from_millis(200));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::code;

    /// The codes are those of linux/input-event-codes.h.
    #[test]
    fn keys_have_the_kernel_s_codes() {
        for (name, expected) in [
            ("q", 16),
            ("R", 19),
            ("p", 25),
            ("a", 30),
            ("l", 38),
            ("z", 44),
            ("m", 50),
            ("f", 33),
            ("1", 2),
            ("9", 10),
            ("0", 11),
            ("f1", 59),
            ("f10", 68),
            ("f11", 87),
            ("f12", 88),
            ("enter", 28),
            ("down", 108),
        ] {
            assert_eq!(code(name), Some(expected), "{name}");
        }
        for name in ["", "f0", "f13", "as", "é", "10", "shift"] {
            assert_eq!(code(name), None, "{name}");
        }
    }
}
