//! Rust NativeActivity entry point for the clean rewrite.

/// Version of the clean rewrite's native app contract.
pub const ANDROID_APP_ABI_VERSION: u32 = 1;

/// Guest page size used by the Android runtime.
pub const GUEST_PAGE_SIZE: usize = peanuts_memory::PAGE_SIZE;
/// NCA encrypted metadata size parsed by the Android runtime.
pub const NCA_METADATA_AREA_BYTES: usize = peanuts_package::NCA_ENCRYPTED_HEADER_BYTES;
/// Maximum configured guest memory budget.
pub const GUEST_MEMORY_BUDGET_BYTES: u64 = peanuts_runtime::MAX_GUEST_MEMORY_BUDGET_BYTES;
/// Size of the current AArch64 architectural state structure.
pub const A64_STATE_BYTES: usize = core::mem::size_of::<peanuts_cpu::A64State>();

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
        assert_eq!(GUEST_PAGE_SIZE, 4096);
        assert_eq!(NCA_METADATA_AREA_BYTES, 0xC00);
        assert_eq!(GUEST_MEMORY_BUDGET_BYTES, 4 * 1024 * 1024 * 1024);
        assert!(A64_STATE_BYTES >= 31 * core::mem::size_of::<u64>());
    }
}
