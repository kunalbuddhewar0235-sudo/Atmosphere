//! Bounded Android-host input state owned by one authenticated title session.
//!
//! This is an ingress/state layer only. It is not the Horizon HID service or
//! the guest-visible HID shared-memory ABI.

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

pub struct HidInputState {
    sample_number: u64,
    // Fixed-capacity slots avoid heap churn on Android's high-frequency
    // MotionEvent path. The supported controller/touch limits are compile-time.
    devices: [Option<(i32, DeviceInput)>; MAXIMUM_INPUT_DEVICES],
    touches: [Option<HidTouchPoint>; MAXIMUM_TOUCH_POINTS],
}

impl Default for HidInputState {
    fn default() -> Self {
        Self {
            sample_number: 0,
            devices: [None; MAXIMUM_INPUT_DEVICES],
            touches: [None; MAXIMUM_TOUCH_POINTS],
        }
    }
}

impl HidInputState {
    fn next_sample_number(&mut self) -> u64 {
        self.sample_number = self.sample_number.wrapping_add(1).max(1);
        self.sample_number
    }

    fn device_index(&self, device_id: i32) -> Option<usize> {
        self.devices.iter().position(|slot| {
            slot.is_some_and(|(existing_id, _)| existing_id == device_id)
        })
    }

    fn device_mut_or_insert(&mut self, device_id: i32) -> Result<&mut DeviceInput, HidInputError> {
        if device_id < -1 {
            return Err(HidInputError::InvalidInput);
        }
        let index = match self.device_index(device_id) {
            Some(index) => index,
            None => {
                let Some(index) = self.devices.iter().position(Option::is_none) else {
                    return Err(HidInputError::DeviceLimit);
                };
                self.devices[index] = Some((device_id, DeviceInput::default()));
                index
            }
        };
        self.devices[index]
            .as_mut()
            .map(|(_, device)| device)
            .ok_or(HidInputError::DeviceLimit)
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
        if pressed && self.device_index(device_id).is_none()
            && self.devices.iter().all(Option::is_some)
        {
            return Err(HidInputError::DeviceLimit);
        }

        let changed = {
            if pressed {
                let device = self.device_mut_or_insert(device_id)?;
                let previous = device.buttons;
                device.buttons |= button;
                previous != device.buttons
            } else if let Some(index) = self.device_index(device_id) {
                let Some((_, device)) = self.devices[index].as_mut() else {
                    return Err(HidInputError::DeviceLimit);
                };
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
        if self.device_index(device_id).is_none()
            && self.devices.iter().all(Option::is_some)
        {
            return Err(HidInputError::DeviceLimit);
        }
        let previous = self.device_index(device_id)
            .and_then(|index| self.devices[index].map(|(_, device)| device))
            .unwrap_or_default();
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
        let existing = self.touches.iter().position(|slot| {
            slot.is_some_and(|point| point.pointer_id == pointer_id)
        });
        if !active {
            if let Some(index) = existing {
                let Some(point) = self.touches[index].as_mut() else {
                    return Ok(());
                };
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
        let index = match existing {
            Some(index) => index,
            None => self.touches.iter().position(Option::is_none)
                .ok_or(HidInputError::TouchLimit)?,
        };
        let previous = self.touches[index];
        let started = previous.map_or(true, |point| !point.active);
        if previous.is_some_and(|point| {
            point.active && point.x == normalized_x && point.y == normalized_y
                && point.started == started
        }) {
            return Ok(());
        }
        self.next_sample_number();
        self.touches[index] = Some(HidTouchPoint {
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
        for slot in &mut self.touches {
            if let Some(point) = slot.as_mut() {
                if point.active {
                    point.active = false;
                    point.started = false;
                    changed = true;
                }
            }
        }
        if changed {
            self.next_sample_number();
        }
    }

    /// Release all host input when the Android surface is suspended or lost.
    /// Pressed buttons and axes are removed immediately; active touches become
    /// inactive so the next guest HID sample can publish their End transition.
    pub fn clear_all(&mut self) {
        let had_devices = self.devices.iter().any(Option::is_some);
        self.devices.fill(None);
        if had_devices {
            self.next_sample_number();
        }
        self.clear_touches();
    }

    /// Retire released pointers after one snapshot has been handed to the
    /// Horizon HID ring writer. This preserves the guest-visible End sample.
    pub fn retire_touch_end_states(&mut self) {
        let mut changed = false;
        for slot in &mut self.touches {
            if let Some(point) = slot.as_mut() {
                if point.started {
                    point.started = false;
                    changed = true;
                }
                if !point.active {
                    *slot = None;
                    changed = true;
                }
            }
        }
        if changed {
            self.next_sample_number();
        }
    }

    pub fn remove_device(&mut self, device_id: i32) -> Result<(), HidInputError> {
        if device_id < -1 {
            return Err(HidInputError::InvalidInput);
        }
        if let Some(index) = self.device_index(device_id) {
            self.devices[index] = None;
            self.next_sample_number();
        }
        Ok(())
    }

    /// Stable copy for the Horizon HID shared-memory publisher.
    pub fn snapshot(&self) -> HidInputSnapshot {
        let mut snapshot = HidInputSnapshot {
            sample_number: self.sample_number,
            ..HidInputSnapshot::default()
        };
        let mut newest_axes: Option<&DeviceInput> = None;
        for (_, device) in self.devices.iter().flatten() {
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
        for point in self.touches.iter().flatten() {
            let index = snapshot.touch_count as usize;
            if index >= MAXIMUM_TOUCH_POINTS {
                break;
            }
            snapshot.touches[index] = *point;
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_all_releases_controller_state_and_preserves_touch_end_sample() {
        let mut input = HidInputState::default();
        assert!(input.update_android_key(4, 96, true).unwrap());
        input.update_android_axes(4, 0.5, -0.5, 0.25, -0.25, 1.0, 0.5).unwrap();
        input.update_touch(3, 10.0, 20.0, 100, 100, true).unwrap();

        input.clear_all();
        let released = input.snapshot();
        assert_eq!(released.buttons, 0);
        assert_eq!(released.left_stick_x, 0);
        assert_eq!(released.left_stick_y, 0);
        assert_eq!(released.right_stick_x, 0);
        assert_eq!(released.right_stick_y, 0);
        assert_eq!(released.left_trigger, 0);
        assert_eq!(released.right_trigger, 0);
        assert_eq!(released.touch_count, 1);
        assert!(!released.touches[0].active);

        input.retire_touch_end_states();
        assert_eq!(input.snapshot().touch_count, 0);
    }

    #[test]
    fn touch_start_is_emitted_once_until_next_inactive_to_active_transition() {
        let mut input = HidInputState::default();

        input.update_touch(7, 10.0, 20.0, 100, 100, true).unwrap();
        let down = input.snapshot();
        assert_eq!(down.touch_count, 1);
        assert!(down.touches[0].active);
        assert!(down.touches[0].started);

        // Simulate more than one Android MotionEvent before the next guest
        // CPU slice snapshots the state and retires edge flags.
        input.update_touch(7, 20.0, 30.0, 100, 100, true).unwrap();
        let moved = input.snapshot();
        assert_eq!(moved.touch_count, 1);
        assert!(moved.touches[0].active);
        assert!(!moved.touches[0].started);

        input.update_touch(7, 20.0, 30.0, 100, 100, false).unwrap();
        let up = input.snapshot();
        assert_eq!(up.touch_count, 1);
        assert!(!up.touches[0].active);
        assert!(!up.touches[0].started);

        input.retire_touch_end_states();
        assert_eq!(input.snapshot().touch_count, 0);

        // A subsequent DOWN for the same Android pointer ID is a new edge.
        input.update_touch(7, 40.0, 50.0, 100, 100, true).unwrap();
        let second_down = input.snapshot();
        assert_eq!(second_down.touch_count, 1);
        assert!(second_down.touches[0].active);
        assert!(second_down.touches[0].started);
    }
}
