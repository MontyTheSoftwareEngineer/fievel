// Typing mute for touchpads (Linux only).
//
// Fievel exclusively grabs physical keyboards, which silences libinput's
// disable-while-typing: libinput no longer sees keystrokes on the device
// group attached to the touchpad, so it never pauses the pad and palm
// contacts drift the cursor while typing.
//
// This module restores that protection inside Fievel: while keyboard
// activity is recent it holds `EVIOCGRAB` on the discovered touchpads, so
// their events reach Fievel instead of the desktop, and it drops them. A
// configurable pause after the last key releases the pads back to the
// compositor. Outside the mute window libinput owns the device entirely,
// so gestures, tap-to-click, and every libinput setting are unaffected —
// unlike re-emitting the device through uinput, nothing needs retagging.

use super::{is_device_disconnected, is_ours};
use evdev::{AbsoluteAxisCode, Device, KeyCode};
use std::{
    fs, io,
    path::PathBuf,
    time::{Duration, Instant},
};

// A multitouch device that advertises a finger tool is a touchpad (or a
// touchscreen; muting those during typing follows the same intent, and the
// feature is opt-in). Pen tablets often also advertise a finger tool, so
// leave them alone.
pub fn is_touchpad(device: &Device) -> bool {
    let keys = match device.supported_keys() {
        Some(keys) => keys,
        None => return false,
    };
    let axes = match device.supported_absolute_axes() {
        Some(axes) => axes,
        None => return false,
    };
    !is_ours(device)
        && keys.contains(KeyCode::BTN_TOOL_FINGER)
        && !keys.contains(KeyCode::BTN_TOOL_PEN)
        && axes.contains(AbsoluteAxisCode::ABS_MT_SLOT)
        && axes.contains(AbsoluteAxisCode::ABS_MT_POSITION_X)
}

pub struct TypingMute {
    pads: Vec<(PathBuf, Device)>,
    timeout: Duration,
    // Some while keyboard activity keeps the pads muted.
    until: Option<Instant>,
    muted: bool,
}

impl TypingMute {
    // No pads are managed and every method is a no-op.
    pub fn disabled() -> Self {
        Self {
            pads: Vec::new(),
            timeout: Duration::ZERO,
            until: None,
            muted: false,
        }
    }

    // Opens every touchpad at startup and reports what will be muted.
    pub fn start(timeout: Duration) -> io::Result<Self> {
        let mut pads = Vec::new();
        for entry in fs::read_dir("/dev/input")? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("event") {
                continue;
            }
            let path = entry.path();
            match Device::open(&path) {
                Ok(device) if is_touchpad(&device) => {
                    eprintln!(
                        "Typing mute: {} ({})",
                        path.display(),
                        device.name().unwrap_or("unnamed")
                    );
                    pads.push((path, device));
                }
                Ok(_) => {}
                Err(error) => eprintln!("Cannot open {}: {error}", path.display()),
            }
        }
        pads.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, device) in &mut pads {
            device.set_nonblocking(true)?;
        }
        Ok(Self {
            pads,
            timeout,
            until: None,
            muted: false,
        })
    }

    // Records a keystroke; call for every press or autorepeat event.
    pub fn note_key(&mut self, now: Instant) {
        if !self.pads.is_empty() {
            self.until = Some(now + self.timeout);
        }
    }

    // Grabs pads while typing is active and releases them after the timeout.
    pub fn advance(&mut self, now: Instant) {
        if self.pads.is_empty() {
            return;
        }
        let want = self.until.is_some_and(|until| now < until);
        if want && !self.muted {
            self.pads.retain_mut(|(path, device)| match device.grab() {
                Ok(()) => true,
                Err(error) => {
                    eprintln!("Cannot grab {}: {error}", path.display());
                    false
                }
            });
            self.muted = !self.pads.is_empty();
        } else if !want && self.muted {
            self.release();
        }
        if self.muted {
            // Our file descriptors own the grabbed pads' events; drain them
            // so the kernel queues do not overflow, and retire pads that
            // disconnected mid-window.
            self.pads
                .retain_mut(|(path, device)| match device.fetch_events() {
                    Ok(events) => {
                        events.for_each(drop);
                        true
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        true
                    }
                    Err(error) if is_device_disconnected(&error) => {
                        eprintln!("Touchpad disconnected: {}", path.display());
                        false
                    }
                    Err(error) => {
                        eprintln!("Cannot read {}: {error}", path.display());
                        true
                    }
                });
            if self.pads.is_empty() {
                self.muted = false;
            }
        }
    }

    // Hands any held touchpad back to the desktop.
    pub fn release(&mut self) {
        for (path, device) in &mut self.pads {
            if let Err(error) = device.ungrab() {
                eprintln!("Failed to ungrab {}: {error}", path.display());
            }
        }
        self.muted = false;
    }
}

impl Drop for TypingMute {
    fn drop(&mut self) {
        if self.muted {
            self.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_guard_ignores_keys_and_never_mutes() {
        let mut guard = TypingMute::disabled();
        let now = Instant::now();
        guard.note_key(now);
        guard.advance(now + Duration::from_secs(1));
        assert!(!guard.muted);
    }

    #[test]
    fn typing_extends_the_mute_window_only_with_pads() {
        let mut guard = TypingMute {
            pads: Vec::new(),
            timeout: Duration::from_millis(300),
            until: None,
            muted: false,
        };
        let now = Instant::now();
        guard.note_key(now);
        assert!(
            guard.until.is_none(),
            "without pads the window stays closed"
        );
    }
}
