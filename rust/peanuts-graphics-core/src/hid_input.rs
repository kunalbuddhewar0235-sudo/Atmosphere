//! Bounded Android-host input state owned by one authenticated title session.
//!
//! This is an ingress/state layer only. It is not the Horizon HID service or
//! the guest-visible HID shared-memory ABI.

use std::collections::BTreeMap;

pub const MAXIMUM_INPUT_DEVICES: usize = 8;
pub const MAXIMUM_TOUCH_POINTS: usize = 16;

const BUTTON_A: u64 = 1 << 0;
const BUTTON_B: u64 = 1 << 1;
const BUTTON_X: u64 = 1 << 2;
const BUTTON_Y: u64 = 1 << 3;
const BUTTON_STICK_L: u64 = 1 << 4;
const BUTTON_STICK_R: u64 = 1 << 5;
const BUTTON_L: u64 = 1 << 6;
const BUTTON_R: u64 = 1 << 7;
const BUTTON_ZL: u64 = 1 << 8;
const BUTTON_ZR: u64 = 1 << 9;
const BUTTON_PLUS: u64 = 1 << 10;
const BUTTON_MINUS: u64 = 1 << 11;
const BUTTON_LEFT: u64 = 1 << 12;
const BUTTON_UP: u64 = 1 << 13;
const BUTTON_RIGHT: u64 = 1 << 14;
const BUTTON_DOWN: u64 = 1 << 15;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HidTouchPoint {
    pub pointer_id: u32,
    pub x: u16,
    pub y: u16,
    pub active: bool,
    pub started: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HidInputSnapshot {
    pub sample_number: u64,
    pub buttons: u64,
    pub left_stick_x: i16,
    pub left_stick_y: i16,
    pub right_stick_x: i16,
    pub right_stick_y: i16,
    pub left_trigger: i16,
    pub right_trigger: i16,
    pub touches: [HidTouchPoint; MAXIMUM_TOUCH_POINTS],
    pub touch_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidInputError {
    InvalidInput,
    DeviceLimit,
    TouchLimit,
}

#[derive(Clone, Copy, Debug, Default)]
struct DeviceInput {
    buttons: u64,
    axis_sample_number: u64,
    left_stick_x: i16,
    left_stick_y: i16,
    right_stick_x: i16,
    right_stick_y: i16,
    left_trigger: i16,
    right_trigger: i16,
}

#[derive(Default)]
pub struct HidInputState {
    sample_number: u64,
    devices: BTreeMap<i32, DeviceInput>,
    touches: BTreeMap<u32, HidTouchPoint>,
}

impl HidInputState {
    fn next_sample_number(&mut self) -> u64 {
        self.sample_number = self.sample_number.wrapping_add(1).max(1);
        self.sample_number
    }

    fn device_mut_or_insert(&mut self, device_id: i32) -> Result<&mut DeviceInput, HidInputError> {
        if device_id < -1 {
            return Err(HidInputError::InvalidInput);
        }
        if !self.devices.contains_key(&device_id) && self.devices.len() >= MAXIMUM_INPUT_DEVICES {
            return Err(HidInputError::DeviceLimit);
        }
        Ok(self.devices.entry(device_id).or_default())
    }

    /// Translate one Android keycode; unknown keys are ignored.
    pub fn update_android_key(
        &mut self,
        device_id: i32,
        android_key_code: i32,
        pressed: bool,
    ) -> Result<bool, HidInputError> {
        if device_id < -1 {
            return Err(HidInputError::InvalidInput);
        }
        let Some(button) = android_key_to_switch_button(android_key_code) else {
            return Ok(false);
        };
        let changed = {
            if pressed {
                let device = self.device_mut_or_insert(device_id)?;
                let previous = device.buttons;
                device.buttons |= button;
                previous != device.buttons
            } else if let Some(device) = self.devices.get_mut(&device_id) {
                let previous = device.buttons;
                device.buttons &= !button;
                previous != device.buttons
            } else {
                false
            }
        };
        if changed {
            self.next_sample_number();
        }
        Ok(true)
    }

    /// Y axes are inverted so positive values represent upward movement.
    pub fn update_android_axes(
        &mut self,
        device_id: i32,
        left_x: f32,
        left_y: f32,
        right_x: f32,
        right_y: f32,
        left_trigger: f32,
        right_trigger: f32,
    ) -> Result<(), HidInputError> {
        if device_id < -1 {
            return Err(HidInputError::InvalidInput);
        }
        let lx = stick_component(left_x, false)?;
        let ly = stick_component(left_y, true)?;
        let rx = stick_component(right_x, false)?;
        let ry = stick_component(right_y, true)?;
        let lt = trigger_component(left_trigger)?;
        let rt = trigger_component(right_trigger)?;
        if !self.devices.contains_key(&device_id) && self.devices.len() >= MAXIMUM_INPUT_DEVICES {
            return Err(HidInputError::DeviceLimit);
        }
        let previous = self.devices.get(&device_id).copied().unwrap_or_default();
        let changed = previous.left_stick_x != lx
            || previous.left_stick_y != ly
            || previous.right_stick_x != rx
            || previous.right_stick_y != ry
            || previous.left_trigger != lt
            || previous.right_trigger != rt;
        let sample = if changed {
            self.next_sample_number()
        } else {
            previous.axis_sample_number
        };
        let device = self.device_mut_or_insert(device_id)?;
        device.left_stick_x = lx;
        device.left_stick_y = ly;
        device.right_stick_x = rx;
        device.right_stick_y = ry;
        device.left_trigger = lt;
        device.right_trigger = rt;
        if changed {
            device.axis_sample_number = sample;
        }
        Ok(())
    }

    /// Insert/update or remove one Android multi-touch pointer.
    pub fn update_touch(
        &mut self,
        pointer_id: u32,
        x: f32,
        y: f32,
        width: u32,
        height: u32,
        active: bool,
    ) -> Result<(), HidInputError> {
        if !active {
            if let Some(point) = self.touches.get_mut(&pointer_id) {
                if point.active {
                    point.active = false;
                    point.started = false;
                    self.next_sample_number();
                }
            }
            return Ok(());
        }
        if width == 0 || height == 0 {
            return Err(HidInputError::InvalidInput);
        }
        let normalized_x = normalize_coordinate(x, width)?;
        let normalized_y = normalize_coordinate(y, height)?;
        let previous = self.touches.get(&pointer_id).copied();
        if previous.is_none() && self.touches.len() >= MAXIMUM_TOUCH_POINTS {
            return Err(HidInputError::TouchLimit);
        }
        let started = previous.map_or(true, |point| !point.active || point.started);
        if previous.is_some_and(|point| {
            point.active && point.x == normalized_x && point.y == normalized_y
                && point.started == started
        }) {
            return Ok(());
        }
        self.next_sample_number();
        self.touches.insert(pointer_id, HidTouchPoint {
            pointer_id,
            x: normalized_x,
            y: normalized_y,
            active: true,
            started,
        });
        Ok(())
    }

    pub fn clear_touches(&mut self) {
        let mut changed = false;
        for point in self.touches.values_mut() {
            if point.active {
                point.active = false;
                point.started = false;
                changed = true;
            }
        }
        if changed {
            self.next_sample_number();
        }
    }

    /// Retire released pointers after one snapshot has been handed to the
    /// Horizon HID ring writer. This preserves the guest-visible End sample.
    pub fn retire_touch_end_states(&mut self) {
        let mut changed = false;
        for point in self.touches.values_mut() {
            if point.started {
                point.started = false;
                changed = true;
            }
            if !point.active {
                changed = true;
            }
        }
        self.touches.retain(|_, point| point.active);
        if changed {
            self.next_sample_number();
        }
    }

    pub fn remove_device(&mut self, device_id: i32) -> Result<(), HidInputError> {
        if device_id < -1 {
            return Err(HidInputError::InvalidInput);
        }
        if self.devices.remove(&device_id).is_some() {
            self.next_sample_number();
        }
        Ok(())
    }

    /// Stable copy for the future Horizon HID service adapter.
    pub fn snapshot(&self) -> HidInputSnapshot {
        let mut snapshot = HidInputSnapshot {
            sample_number: self.sample_number,
            ..HidInputSnapshot::default()
        };
        let mut newest_axes: Option<&DeviceInput> = None;
        for device in self.devices.values() {
            snapshot.buttons |= device.buttons;
            if device.axis_sample_number != 0
                && newest_axes.map_or(true, |current| {
                    device.axis_sample_number > current.axis_sample_number
                })
            {
                newest_axes = Some(device);
            }
        }
        if let Some(device) = newest_axes {
            snapshot.left_stick_x = device.left_stick_x;
            snapshot.left_stick_y = device.left_stick_y;
            snapshot.right_stick_x = device.right_stick_x;
            snapshot.right_stick_y = device.right_stick_y;
            snapshot.left_trigger = device.left_trigger;
            snapshot.right_trigger = device.right_trigger;
        }
        for point in self.touches.values().take(MAXIMUM_TOUCH_POINTS) {
            snapshot.touches[snapshot.touch_count as usize] = *point;
            snapshot.touch_count += 1;
        }
        snapshot
    }
}

fn android_key_to_switch_button(key_code: i32) -> Option<u64> {
    match key_code {
        19 => Some(BUTTON_UP),       // KEYCODE_DPAD_UP
        20 => Some(BUTTON_DOWN),     // KEYCODE_DPAD_DOWN
        21 => Some(BUTTON_LEFT),     // KEYCODE_DPAD_LEFT
        22 => Some(BUTTON_RIGHT),    // KEYCODE_DPAD_RIGHT
        23 | 96 => Some(BUTTON_A),   // DPAD_CENTER / BUTTON_A
        97 => Some(BUTTON_B),        // BUTTON_B
        99 => Some(BUTTON_X),        // BUTTON_X
        100 => Some(BUTTON_Y),       // BUTTON_Y
        102 => Some(BUTTON_L),       // BUTTON_L1
        103 => Some(BUTTON_R),       // BUTTON_R1
        104 => Some(BUTTON_ZL),      // BUTTON_L2
        105 => Some(BUTTON_ZR),      // BUTTON_R2
        106 => Some(BUTTON_STICK_L), // BUTTON_THUMBL
        107 => Some(BUTTON_STICK_R), // BUTTON_THUMBR
        108 => Some(BUTTON_PLUS),    // BUTTON_START
        109 => Some(BUTTON_MINUS),   // BUTTON_SELECT
        _ => None,
    }
}

fn stick_component(value: f32, invert: bool) -> Result<i16, HidInputError> {
    if !value.is_finite() {
        return Err(HidInputError::InvalidInput);
    }
    let normalized = (if invert { -value } else { value }).clamp(-1.0, 1.0);
    let scaled = if normalized < 0.0 {
        normalized * 32768.0
    } else {
        normalized * 32767.0
    };
    Ok(scaled.round() as i16)
}

fn trigger_component(value: f32) -> Result<i16, HidInputError> {
    if !value.is_finite() {
        return Err(HidInputError::InvalidInput);
    }
    Ok((value.clamp(0.0, 1.0) * 32767.0).round() as i16)
}

fn normalize_coordinate(value: f32, dimension: u32) -> Result<u16, HidInputError> {
    if !value.is_finite() {
        return Err(HidInputError::InvalidInput);
    }
    let extent = dimension as f32;
    let normalized = (value.clamp(0.0, extent) / extent) * 65535.0;
    Ok(normalized.round() as u16)
}
