//! Experimental Rust-only Android NativeActivity entry point.
//!
//! This shell deliberately does not replace the current application launcher.
//! It establishes lifecycle, native-window and input-event ownership in Rust;
//! rendering, SAF integration and the production UI are separate phases.

#[cfg(target_os = "android")]
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
#[cfg(target_os = "android")]
use std::time::Duration;

/// Version of the narrow C ABI used by Android packaging smoke checks.
pub const ANDROID_SHELL_ABI_VERSION: u32 = 1;

#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_shell_abi_version() -> u32 {
    ANDROID_SHELL_ABI_VERSION
}

/// Android NativeActivity calls this exported Rust-ABI entry point on its
/// dedicated app thread. The NativeActivity class and glue implementation are
/// supplied by Android and android-activity; this crate contains no Kotlin or
/// Java source.
///
/// A NativeActivity does not provide full IME/text-input support. The current
/// shell therefore handles lifecycle/window and physical input events only.
/// Do not attach the production package picker or keyboard-dependent UI here
/// until the Rust UI and SAF/JNI adapters are implemented.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    let mut destroy_requested = false;
    let mut native_window_available = app.native_window().is_some();
    let mut input_events_seen = 0_u64;

    while !destroy_requested {
        app.poll_events(Some(Duration::from_millis(250)), |event| {
            match event {
                PollEvent::Main(MainEvent::InitWindow { .. }) => {
                    native_window_available = app.native_window().is_some();
                }
                PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                    native_window_available = false;
                }
                PollEvent::Main(MainEvent::InputAvailable) => {
                    if let Ok(mut input_events) = app.input_events_iter() {
                        while input_events.next(|_input| {
                            input_events_seen = input_events_seen.saturating_add(1);
                            InputStatus::Unhandled
                        }) {}
                    }
                }
                PollEvent::Main(MainEvent::Destroy) => {
                    destroy_requested = true;
                }
                PollEvent::Wake | PollEvent::Timeout => {}
                _ => {}
            }
        });
    }

    // Keep the event-loop state local to this Activity incarnation. Android
    // may destroy and recreate NativeActivity with a fresh AndroidApp value.
    let _final_state = (native_window_available, input_events_seen);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_abi_version_is_stable() {
        assert_eq!(peanuts_android_shell_abi_version(), 1);
    }
}
