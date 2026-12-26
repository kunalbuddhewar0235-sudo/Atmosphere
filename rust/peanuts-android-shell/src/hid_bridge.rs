//! Pure-Rust Android `InputEvent` -> Horizon HID session bridge.
//!
//! Host-testable normalization, source classification, and hat-axis D-pad
//! transition tracking live here with zero heap allocations. The
//! `target_os = "android"` entry point forwards `android_activity::input`
//! events directly into `peanuts_graphics_core::android_title_session`.

#[cfg(target_os = "android")]
use android_activity::input::{Axis, InputEvent, KeyAction, MotionAction};
#[cfg(target_os = "android")]
use android_activity::InputStatus;
#[cfg(target_os = "android")]
use peanuts_graphics_core::android_title_session::{
    clear_title_hid_touches, update_title_hid_axes, update_title_hid_key, update_title_hid_touch,
};

/// Android `InputDevice.SOURCE_*` bitmasks matching `android-activity 0.6.2`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub const SOURCE_KEYBOARD: u32 = 0x0000_0101;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub const SOURCE_DPAD: u32 = 0x0000_0201;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub const SOURCE_GAMEPAD: u32 = 0x0000_0401;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub const SOURCE_TOUCHSCREEN: u32 = 0x0000_1002;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub const SOURCE_JOYSTICK: u32 = 0x0100_0010;

/// Android `KeyEvent.KEYCODE_DPAD_*` values matching `hid_input.rs`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
const KEYCODE_DPAD_UP: i32 = 19;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
const KEYCODE_DPAD_DOWN: i32 = 20;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
const KEYCODE_DPAD_LEFT: i32 = 21;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
const KEYCODE_DPAD_RIGHT: i32 = 22;

/// Small axial deadzone because NDK `AInputEvent` does not expose
/// `InputDevice.MotionRange.flat`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub const DEFAULT_STICK_DEADZONE: f32 = 0.04;

const HAT_LEFT: u8 = 1 << 0;
const HAT_RIGHT: u8 = 1 << 1;
const HAT_UP: u8 = 1 << 2;
const HAT_DOWN: u8 = 1 << 3;
const HAT_THRESHOLD: f32 = 0.5;
const MAX_TRACKED_HAT_DEVICES: usize = 8;

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub fn is_key_input_source(source_bits: u32) -> bool {
    (source_bits & SOURCE_GAMEPAD) == SOURCE_GAMEPAD
        || (source_bits & SOURCE_DPAD) == SOURCE_DPAD
        || (source_bits & SOURCE_KEYBOARD) == SOURCE_KEYBOARD
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub fn is_controller_motion_source(source_bits: u32) -> bool {
    (source_bits & SOURCE_JOYSTICK) == SOURCE_JOYSTICK
        || (source_bits & SOURCE_GAMEPAD) == SOURCE_GAMEPAD
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub fn is_touch_source(source_bits: u32) -> bool {
    (source_bits & SOURCE_TOUCHSCREEN) == SOURCE_TOUCHSCREEN
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub fn normalize_stick_axis(raw: f32, deadzone: f32) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    let clamped = raw.clamp(-1.0, 1.0);
    let dz = if deadzone.is_finite() {
        deadzone.clamp(0.0, 0.95)
    } else {
        0.0
    };
    let mag = clamped.abs();
    if mag <= dz {
        0.0
    } else {
        clamped.signum() * ((mag - dz) / (1.0 - dz))
    }
}

/// Prefer Android `AXIS_RX`/`AXIS_RY` (modern controllers), falling back to
/// `AXIS_Z`/`AXIS_RZ` (common generic/Xbox layouts) when RX/RY are neutral.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub fn select_right_stick_axes(rx: f32, ry: f32, z: f32, rz: f32, deadzone: f32) -> (f32, f32) {
    let nrx = normalize_stick_axis(rx, deadzone);
    let nry = normalize_stick_axis(ry, deadzone);
    if nrx != 0.0 || nry != 0.0 {
        (nrx, nry)
    } else {
        (
            normalize_stick_axis(z, deadzone),
            normalize_stick_axis(rz, deadzone),
        )
    }
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub fn normalize_trigger_axis(primary: f32, fallback: f32) -> f32 {
    let p = if primary.is_finite() {
        primary.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let f = if fallback.is_finite() {
        fallback.clamp(0.0, 1.0)
    } else {
        0.0
    };
    p.max(f)
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[inline]
pub fn hat_axes_to_mask(hat_x: f32, hat_y: f32) -> u8 {
    let mut mask = 0u8;
    if hat_x.is_finite() {
        if hat_x < -HAT_THRESHOLD {
            mask |= HAT_LEFT;
        } else if hat_x > HAT_THRESHOLD {
            mask |= HAT_RIGHT;
        }
    }
    if hat_y.is_finite() {
        if hat_y < -HAT_THRESHOLD {
            mask |= HAT_UP;
        } else if hat_y > HAT_THRESHOLD {
            mask |= HAT_DOWN;
        }
    }
    mask
}

/// Tracks per-device `AXIS_HAT_X`/`AXIS_HAT_Y` state so neutral hat values on
/// stick-only motion events never overwrite digital `KEYCODE_DPAD_*` presses.
#[derive(Default)]
pub struct HatDpadTracker {
    slots: [Option<(i32, u8)>; MAX_TRACKED_HAT_DEVICES],
}

impl HatDpadTracker {
    pub const fn new() -> Self {
        Self {
            slots: [None; MAX_TRACKED_HAT_DEVICES],
        }
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub fn reset(&mut self) {
        self.slots = [None; MAX_TRACKED_HAT_DEVICES];
    }

    /// Returns only `(android_keycode, pressed)` transitions for `device_id`.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub fn transitions(&mut self, device_id: i32, new_mask: u8) -> [Option<(i32, bool)>; 4] {
        let mut out = [None; 4];
        let existing = self
            .slots
            .iter()
            .position(|slot| slot.is_some_and(|(id, _)| id == device_id));
        let prev_mask = match existing {
            Some(index) => {
                let prev = self.slots[index].map_or(0, |(_, mask)| mask);
                if let Some((_, mask)) = self.slots[index].as_mut() {
                    *mask = new_mask;
                }
                prev
            }
            None => {
                if new_mask == 0 {
                    return out;
                }
                let target = self
                    .slots
                    .iter()
                    .position(Option::is_none)
                    .or_else(|| self.slots.iter().position(|slot| slot.is_some_and(|(_, m)| m == 0)));
                if let Some(index) = target {
                    self.slots[index] = Some((device_id, new_mask));
                    0
                } else {
                    return out;
                }
            }
        };

        let diff = prev_mask ^ new_mask;
        if diff == 0 {
            return out;
        }
        const MAP: [(u8, i32); 4] = [
            (HAT_LEFT, KEYCODE_DPAD_LEFT),
            (HAT_RIGHT, KEYCODE_DPAD_RIGHT),
            (HAT_UP, KEYCODE_DPAD_UP),
            (HAT_DOWN, KEYCODE_DPAD_DOWN),
        ];
        let mut write = 0usize;
        for (bit, keycode) in MAP {
            if (diff & bit) != 0 {
                out[write] = Some((keycode, (new_mask & bit) != 0));
                write += 1;
            }
        }
        out
    }
}

/// Forwards one `android_activity::input::InputEvent` directly to the active
/// Rust title session's HID state. Returns `InputStatus::Unhandled` for
/// unmapped keys (such as Back/Volume), unsupported actions, or when no title
/// session is active.
#[cfg(target_os = "android")]
pub fn forward_android_input_event(
    event: &InputEvent<'_>,
    session_handle: Option<u64>,
    surface_size: Option<(u32, u32)>,
    hat_tracker: &mut HatDpadTracker,
) -> InputStatus {
    let Some(handle) = session_handle else {
        return InputStatus::Unhandled;
    };

    match event {
        InputEvent::KeyEvent(key) => {
            let source_bits: u32 = key.source().into();
            if !is_key_input_source(source_bits) {
                return InputStatus::Unhandled;
            }
            let pressed = match key.action() {
                KeyAction::Down => true,
                KeyAction::Up => false,
                _ => return InputStatus::Unhandled,
            };
            let device_id = key.device_id();
            if device_id < -1 {
                return InputStatus::Unhandled;
            }
            let key_code = u32::from(key.key_code()) as i32;
            match update_title_hid_key(handle, device_id, key_code, pressed) {
                Ok(true) => InputStatus::Handled,
                _ => InputStatus::Unhandled,
            }
        }
        InputEvent::MotionEvent(motion) => {
            let source_bits: u32 = motion.source().into();
            if is_touch_source(source_bits) {
                let Some((width, height)) = surface_size else {
                    return InputStatus::Unhandled;
                };
                if width == 0 || height == 0 {
                    return InputStatus::Unhandled;
                }
                match motion.action() {
                    MotionAction::Down | MotionAction::PointerDown | MotionAction::Move => {
                        for pointer in motion.pointers() {
                            let pointer_id = pointer.pointer_id();
                            if pointer_id >= 0 {
                                let _ = update_title_hid_touch(
                                    handle,
                                    pointer_id as u32,
                                    pointer.x(),
                                    pointer.y(),
                                    width,
                                    height,
                                    true,
                                );
                            }
                        }
                        InputStatus::Handled
                    }
                    MotionAction::Up => {
                        for pointer in motion.pointers() {
                            let pointer_id = pointer.pointer_id();
                            if pointer_id >= 0 {
                                let _ = update_title_hid_touch(
                                    handle,
                                    pointer_id as u32,
                                    pointer.x(),
                                    pointer.y(),
                                    width,
                                    height,
                                    false,
                                );
                            }
                        }
                        InputStatus::Handled
                    }
                    MotionAction::PointerUp => {
                        let up_index = motion.pointer_index();
                        for (index, pointer) in motion.pointers().enumerate() {
                            let pointer_id = pointer.pointer_id();
                            if pointer_id >= 0 {
                                let _ = update_title_hid_touch(
                                    handle,
                                    pointer_id as u32,
                                    pointer.x(),
                                    pointer.y(),
                                    width,
                                    height,
                                    index != up_index,
                                );
                            }
                        }
                        InputStatus::Handled
                    }
                    MotionAction::Cancel => {
                        let _ = clear_title_hid_touches(handle);
                        InputStatus::Handled
                    }
                    _ => InputStatus::Unhandled,
                }
            } else if is_controller_motion_source(source_bits) {
                if motion.action() != MotionAction::Move || motion.pointer_count() == 0 {
                    return InputStatus::Unhandled;
                }
                let device_id = motion.device_id();
                if device_id < -1 {
                    return InputStatus::Unhandled;
                }
                let pointer = motion.pointer_at_index(0);
                let lx = normalize_stick_axis(pointer.axis_value(Axis::X), DEFAULT_STICK_DEADZONE);
                let ly = normalize_stick_axis(pointer.axis_value(Axis::Y), DEFAULT_STICK_DEADZONE);
                let (rx, ry) = select_right_stick_axes(
                    pointer.axis_value(Axis::Rx),
                    pointer.axis_value(Axis::Ry),
                    pointer.axis_value(Axis::Z),
                    pointer.axis_value(Axis::Rz),
                    DEFAULT_STICK_DEADZONE,
                );
                let lt = normalize_trigger_axis(
                    pointer.axis_value(Axis::Ltrigger),
                    pointer.axis_value(Axis::Brake),
                );
                let rt = normalize_trigger_axis(
                    pointer.axis_value(Axis::Rtrigger),
                    pointer.axis_value(Axis::Gas),
                );
                let _ = update_title_hid_axes(handle, device_id, lx, ly, rx, ry, lt, rt);

                let hat_mask = hat_axes_to_mask(
                    pointer.axis_value(Axis::HatX),
                    pointer.axis_value(Axis::HatY),
                );
                for transition in hat_tracker.transitions(device_id, hat_mask) {
                    if let Some((keycode, pressed)) = transition {
                        let _ = update_title_hid_key(handle, device_id, keycode, pressed);
                    }
                }
                InputStatus::Handled
            } else {
                InputStatus::Unhandled
            }
        }
        _ => InputStatus::Unhandled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_classification_handles_combined_bitmasks() {
        assert!(is_key_input_source(SOURCE_GAMEPAD));
        assert!(is_key_input_source(SOURCE_DPAD | SOURCE_KEYBOARD));
        assert!(is_key_input_source(SOURCE_GAMEPAD | SOURCE_JOYSTICK));
        assert!(!is_key_input_source(SOURCE_TOUCHSCREEN));

        assert!(is_controller_motion_source(SOURCE_JOYSTICK));
        assert!(is_controller_motion_source(SOURCE_GAMEPAD | SOURCE_KEYBOARD));
        assert!(!is_controller_motion_source(SOURCE_TOUCHSCREEN));

        assert!(is_touch_source(SOURCE_TOUCHSCREEN));
        assert!(!is_touch_source(SOURCE_JOYSTICK));
    }

    #[test]
    fn stick_and_trigger_normalization_clamp_and_apply_deadzone() {
        assert_eq!(normalize_stick_axis(f32::NAN, 0.04), 0.0);
        assert_eq!(normalize_stick_axis(0.03, 0.04), 0.0);
        assert_eq!(normalize_stick_axis(-0.04, 0.04), 0.0);
        assert_eq!(normalize_stick_axis(1.5, 0.04), 1.0);
        assert_eq!(normalize_stick_axis(-1.5, 0.04), -1.0);
        let mid = normalize_stick_axis(0.52, 0.04);
        assert!((mid - 0.5).abs() < 1e-5, "expected ~0.5, got {mid}");

        // Prefer RX/RY when active beyond deadzone; fall back to Z/RZ otherwise.
        assert_eq!(select_right_stick_axes(0.0, 0.0, 1.0, -1.0, 0.04), (1.0, -1.0));
        assert_eq!(select_right_stick_axes(0.02, -0.01, 0.0, 1.0, 0.04), (0.0, 1.0));
        assert_eq!(select_right_stick_axes(1.0, 0.0, -1.0, -1.0, 0.04), (1.0, 0.0));
        assert_eq!(select_right_stick_axes(0.0, 0.0, 0.0, 0.0, 0.04), (0.0, 0.0));

        assert_eq!(normalize_trigger_axis(f32::NAN, 0.75), 0.75);
        assert_eq!(normalize_trigger_axis(0.4, 0.9), 0.9);
        assert_eq!(normalize_trigger_axis(-0.5, 2.0), 1.0);
    }

    #[test]
    fn hat_tracker_emits_only_transitions_and_preserves_idle_dpad() {
        let mut tracker = HatDpadTracker::new();
        // Neutral stick-only event allocates nothing and emits nothing.
        assert_eq!(tracker.transitions(5, hat_axes_to_mask(0.0, 0.0)), [None; 4]);
        assert!(tracker.slots.iter().all(Option::is_none));

        // Press left+up.
        assert_eq!(
            tracker.transitions(5, hat_axes_to_mask(-1.0, -1.0)),
            [
                Some((KEYCODE_DPAD_LEFT, true)),
                Some((KEYCODE_DPAD_UP, true)),
                None,
                None,
            ]
        );
        // Holding same direction emits nothing.
        assert_eq!(tracker.transitions(5, hat_axes_to_mask(-0.9, -0.8)), [None; 4]);
        // Switching from left+up to right releases left+up and presses right.
        assert_eq!(
            tracker.transitions(5, hat_axes_to_mask(1.0, 0.0)),
            [
                Some((KEYCODE_DPAD_LEFT, false)),
                Some((KEYCODE_DPAD_RIGHT, true)),
                Some((KEYCODE_DPAD_UP, false)),
                None,
            ]
        );
        // Returning to neutral emits only right release.
        assert_eq!(
            tracker.transitions(5, hat_axes_to_mask(0.0, 0.0)),
            [Some((KEYCODE_DPAD_RIGHT, false)), None, None, None]
        );
        // Idle again: emits nothing.
        assert_eq!(tracker.transitions(5, hat_axes_to_mask(0.0, 0.0)), [None; 4]);

        // Releasing all slots via reset clears state cleanly.
        assert_eq!(
            tracker.transitions(7, hat_axes_to_mask(0.0, 1.0)),
            [Some((KEYCODE_DPAD_DOWN, true)), None, None, None]
        );
        tracker.reset();
        assert_eq!(tracker.transitions(7, hat_axes_to_mask(0.0, 0.0)), [None; 4]);
    }

    #[test]
    fn hat_tracker_reuses_released_slots_after_eight_devices() {
        let mut tracker = HatDpadTracker::new();
        for id in 0..8 {
            assert_eq!(
                tracker.transitions(id, hat_axes_to_mask(-1.0, 0.0)),
                [Some((KEYCODE_DPAD_LEFT, true)), None, None, None]
            );
        }
        // Release device 0 so its slot becomes reusable.
        assert_eq!(
            tracker.transitions(0, hat_axes_to_mask(0.0, 0.0)),
            [Some((KEYCODE_DPAD_LEFT, false)), None, None, None]
        );
        // Device 99 reuses the idle slot instead of dropping input.
        assert_eq!(
            tracker.transitions(99, hat_axes_to_mask(0.0, 1.0)),
            [Some((KEYCODE_DPAD_DOWN, true)), None, None, None]
        );
    }
}
