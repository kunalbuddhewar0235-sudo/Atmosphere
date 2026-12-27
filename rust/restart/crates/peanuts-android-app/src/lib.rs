//! Rust NativeActivity entry point for the clean rewrite.

/// Version of the clean rewrite's native app contract.
pub const ANDROID_APP_ABI_VERSION: u32 = 1;

/// Returns the app contract version; also used by host CI.
pub const fn android_app_abi_version() -> u32 {
    ANDROID_APP_ABI_VERSION
}

/// Android NativeActivity event-loop entry point.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: android_activity::AndroidApp) {
    use android_activity::{MainEvent, PollEvent};
    use std::time::Duration;

    let mut destroy_requested = false;
    while !destroy_requested {
        app.poll_events(Some(Duration::from_millis(16)), |event| match event {
            PollEvent::Main(MainEvent::Destroy) => {
                destroy_requested = true;
            }
            PollEvent::Main(MainEvent::InitWindow { .. }) => {
                if let Some(window) = app.native_window() {
                    eprintln!(
                        "Peanuts Rust rewrite NativeActivity window: {}x{}",
                        window.width(),
                        window.height()
                    );
                }
            }
            PollEvent::Main(MainEvent::WindowResized { .. }) => {
                if let Some(window) = app.native_window() {
                    eprintln!(
                        "Peanuts Rust rewrite surface resized: {}x{}",
                        window.width(),
                        window.height()
                    );
                }
            }
            PollEvent::Main(MainEvent::TerminateWindow { .. }) => {
                eprintln!("Peanuts Rust rewrite surface detached");
            }
            _ => {}
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_app_contract_is_stable() {
        assert_eq!(android_app_abi_version(), 1);
    }
}
