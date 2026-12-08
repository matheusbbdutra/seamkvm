use anyhow::Result;
use evdev::{
    uinput::VirtualDevice, uinput::VirtualDeviceBuilder, AttributeSet, Device, EventType,
    InputEvent, Key, RelativeAxisType,
};
use seamkvm_core::protocol::NetInputEvent;
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Command;
use tracing::{debug, info, warn};

pub fn detect_screen_resolution(fallback_w: u32, fallback_h: u32) -> (u32, u32) {
    let Ok(out) = Command::new("hyprctl").args(["monitors", "-j"]).output() else {
        return (fallback_w, fallback_h);
    };
    if !out.status.success() {
        return (fallback_w, fallback_h);
    }
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return (fallback_w, fallback_h);
    };
    if let Some(arr) = json.as_array() {
        if let Some(first) = arr.first() {
            let w = first.get("width").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let h = first.get("height").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            if w > 0 && h > 0 {
                return (w, h);
            }
        }
    }
    (fallback_w, fallback_h)
}

pub struct VirtualInput {
    device: VirtualDevice,
    pressed_keys: HashSet<u16>,
}

impl VirtualInput {
    pub fn new() -> Result<Self> {
        let mut keys = AttributeSet::<Key>::new();
        for code in 1..255u16 {
            keys.insert(Key::new(code));
        }
        for code in 0x110..=0x117u16 {
            keys.insert(Key::new(code));
        }

        let mut rel_axes = AttributeSet::<RelativeAxisType>::new();
        rel_axes.insert(RelativeAxisType::REL_X);
        rel_axes.insert(RelativeAxisType::REL_Y);
        rel_axes.insert(RelativeAxisType::REL_WHEEL);
        rel_axes.insert(RelativeAxisType::REL_HWHEEL);

        let device = VirtualDeviceBuilder::new()?
            .name("seamkvm-virtual-input")
            .with_keys(&keys)?
            .with_relative_axes(&rel_axes)?
            .build()?;

        info!("created virtual uinput device: seamkvm-virtual-input");
        Ok(Self {
            device,
            pressed_keys: HashSet::new(),
        })
    }

    pub fn inject(&mut self, event: &NetInputEvent) -> Result<()> {
        match *event {
            NetInputEvent::RelMove { dx, dy } => {
                let mut evs = Vec::with_capacity(2);
                if dx != 0 {
                    evs.push(InputEvent::new(EventType::RELATIVE, RelativeAxisType::REL_X.0, dx));
                }
                if dy != 0 {
                    evs.push(InputEvent::new(EventType::RELATIVE, RelativeAxisType::REL_Y.0, dy));
                }
                if !evs.is_empty() {
                    self.device.emit(&evs)?;
                }
            }
            NetInputEvent::Wheel { delta, horizontal } => {
                let axis = if horizontal {
                    RelativeAxisType::REL_HWHEEL.0
                } else {
                    RelativeAxisType::REL_WHEEL.0
                };
                self.device.emit(&[InputEvent::new(EventType::RELATIVE, axis, delta)])?;
            }
            NetInputEvent::Button { code, pressed } => {
                let val = if pressed { 1 } else { 0 };
                if pressed {
                    self.pressed_keys.insert(code);
                } else {
                    self.pressed_keys.remove(&code);
                }
                self.device.emit(&[InputEvent::new(EventType::KEY, code, val)])?;
            }
            NetInputEvent::Key { code, value } => {
                if value == 0 {
                    self.pressed_keys.remove(&code);
                } else {
                    self.pressed_keys.insert(code);
                }
                self.device.emit(&[InputEvent::new(EventType::KEY, code, value)])?;
            }
            NetInputEvent::ReleaseAll => {
                self.release_all()?;
            }
        }
        Ok(())
    }

    pub fn release_all(&mut self) -> Result<()> {
        if self.pressed_keys.is_empty() {
            return Ok(());
        }
        let codes: Vec<u16> = self.pressed_keys.drain().collect();
        let evs: Vec<InputEvent> = codes
            .into_iter()
            .map(|c| InputEvent::new(EventType::KEY, c, 0))
            .collect();
        self.device.emit(&evs)?;
        debug!("released all held virtual keys");
        Ok(())
    }
}

pub fn open_physical_devices() -> Vec<(PathBuf, Device)> {
    let mut out = Vec::new();
    for (path, dev) in evdev::enumerate() {
        let name = dev.name().unwrap_or("");
        if name.starts_with("seamkvm") {
            continue;
        }
        let has_rel = dev
            .supported_relative_axes()
            .map_or(false, |r| r.contains(RelativeAxisType::REL_X));
        let has_keys = dev
            .supported_keys()
            .map_or(false, |k| k.contains(Key::KEY_A) || k.contains(Key::BTN_LEFT));
        if has_rel || has_keys {
            debug!("discovered physical input device: {} ({})", name, path.display());
            out.push((path, dev));
        }
    }
    if out.is_empty() {
        warn!("no physical input devices accessible (check group 'input' / permissions on /dev/input/event*)");
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    EmergencyEscape,
    ToggleLock,
    SwitchScreen,
}

#[derive(Default)]
pub struct ModifierTracker {
    ctrl: bool,
    alt: bool,
}

impl ModifierTracker {
    pub fn update(&mut self, code: u16, value: i32) -> Option<HotkeyAction> {
        let pressed = value == 1;
        let held = value != 0;
        match code {
            29 | 97 => self.ctrl = held,   // KEY_LEFTCTRL | KEY_RIGHTCTRL
            56 | 100 => self.alt = held,   // KEY_LEFTALT | KEY_RIGHTALT
            1 if pressed && self.ctrl && self.alt => return Some(HotkeyAction::EmergencyEscape),
            15 if pressed && self.ctrl && self.alt => return Some(HotkeyAction::SwitchScreen),
            70 if pressed => return Some(HotkeyAction::ToggleLock), // KEY_SCROLLLOCK
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_tracker_detects_escape_switch_and_scrolllock() {
        let mut tracker = ModifierTracker::default();
        assert_eq!(tracker.update(29, 1), None); // LeftCtrl down
        assert_eq!(tracker.update(56, 1), None); // LeftAlt down
        assert_eq!(tracker.update(1, 1), Some(HotkeyAction::EmergencyEscape));
        assert_eq!(tracker.update(15, 1), Some(HotkeyAction::SwitchScreen));
        assert_eq!(tracker.update(70, 1), Some(HotkeyAction::ToggleLock));
        assert_eq!(tracker.update(29, 0), None); // LeftCtrl up
        assert_eq!(tracker.update(1, 1), None);
    }
}
