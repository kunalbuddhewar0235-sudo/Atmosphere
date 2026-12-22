//! Opaque C ABI for process-owned authenticated title sessions.
//!
//! The package descriptor is transferred by the caller and closed by Rust on
//! every path. Key buffers are borrowed only during creation and never retained.
//! Handles must be used serially: one run/stop/query call at a time; destroy
//! only after the last call has returned.

use crate::{
    authenticated_title_runtime::{
        AuthenticatedTitleRuntime, AuthenticatedTitleRuntimeConfig,
    },
    guest_process::GuestProcessState,
    guest_scheduler::GuestSchedulerStep,
    guest_thread_create::GuestThreadEntropySource,
    package::FileSource,
};
use std::{
    fs::File,
    io::Read,
    os::fd::FromRawFd,
};

pub const TITLE_SESSION_ABI_VERSION: u32 = 1;
pub const TITLE_SESSION_CONFIG_ABI_VERSION: u32 = 1;
pub const TITLE_SESSION_OK: i32 = 0;
pub const TITLE_SESSION_INVALID_FD: i32 = -1;
pub const TITLE_SESSION_NULL_OUTPUT: i32 = -2;
pub const TITLE_SESSION_INVALID_KEY_BUFFER: i32 = -3;
pub const TITLE_SESSION_KEY_BUFFER_TOO_LARGE: i32 = -4;
pub const TITLE_SESSION_SOURCE_OPEN_FAILED: i32 = -5;
pub const TITLE_SESSION_INVALID_CONFIG: i32 = -6;
pub const TITLE_SESSION_LOAD_FAILED: i32 = -7;
pub const TITLE_SESSION_ENTROPY_UNAVAILABLE: i32 = -8;
pub const TITLE_SESSION_INVALID_HANDLE: i32 = -9;
pub const TITLE_SESSION_NOT_TERMINAL: i32 = -10;
pub const TITLE_SESSION_RUN_FAILED: i32 = -11;
pub const TITLE_SESSION_QUERY_FAILED: i32 = -12;
pub const TITLE_SESSION_INVALID_INSTRUCTION_BUDGET: i32 = -13;

pub const MAXIMUM_PROD_KEYS_BYTES: usize = crate::nca_prod_keys::MAXIMUM_PROD_KEYS_BYTES;
pub const MAXIMUM_TITLE_KEYS_BYTES: usize = crate::nca_title_keys::MAXIMUM_TITLE_KEYS_BYTES;
pub const MAXIMUM_GUEST_MEMORY_BUDGET_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAXIMUM_SLICE_INSTRUCTION_BUDGET: u64 = 1_000_000;
pub const DEFAULT_SLICE_INSTRUCTION_BUDGET: u64 = 20_000;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsAuthenticatedTitleSessionConfig {
    pub abi_version: u32,
    pub struct_size: u32,
    pub guest_memory_budget_bytes: u64,
    pub program_id_offset: u32,
    pub filesystem_index: u32,
    pub module_base: u64,
    pub main_stack_base: u64,
    pub main_stack_size: u64,
}

impl PeanutsAuthenticatedTitleSessionConfig {
    pub fn default_for_abi() -> Self {
        let runtime = AuthenticatedTitleRuntimeConfig::default();
        Self {
            abi_version: TITLE_SESSION_CONFIG_ABI_VERSION,
            struct_size: core::mem::size_of::<Self>() as u32,
            guest_memory_budget_bytes: runtime.guest_memory_budget_bytes,
            program_id_offset: u32::from(runtime.program_id_offset),
            filesystem_index: runtime.filesystem_index as u32,
            module_base: runtime.module_base,
            main_stack_base: runtime.main_stack_base,
            main_stack_size: runtime.main_stack_size as u64,
        }
    }

    fn to_runtime(self) -> Result<AuthenticatedTitleRuntimeConfig, i32> {
        if self.abi_version != TITLE_SESSION_CONFIG_ABI_VERSION
            || self.struct_size as usize != core::mem::size_of::<Self>()
            || self.program_id_offset > u32::from(u8::MAX)
            || self.guest_memory_budget_bytes == 0
            || self.guest_memory_budget_bytes > MAXIMUM_GUEST_MEMORY_BUDGET_BYTES
            || self.main_stack_size > usize::MAX as u64
        {
            return Err(TITLE_SESSION_INVALID_CONFIG);
        }

        let mut runtime = AuthenticatedTitleRuntimeConfig::default();
        runtime.guest_memory_budget_bytes = self.guest_memory_budget_bytes;
        runtime.program_id_offset = self.program_id_offset as u8;
        runtime.filesystem_index = self.filesystem_index as usize;
        runtime.module_base = self.module_base;
        runtime.main_stack_base = self.main_stack_base;
        runtime.main_stack_size = self.main_stack_size as usize;
        Ok(runtime)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsAuthenticatedTitleSessionCreateReport {
    pub abi_version: u32,
    pub status: i32,
    pub process_state: u32,
    pub reserved: u32,
    pub program_id: u64,
    pub entry_point: u64,
    pub mapped_bytes: u64,
    pub mapped_segment_count: u32,
    pub reserved2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsAuthenticatedTitleSessionStepReport {
    pub abi_version: u32,
    pub status: i32,
    pub disposition: u32,
    pub process_state: u32,
    pub thread_id: u64,
    pub requeued: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsAuthenticatedTitleSessionQueryReport {
    pub abi_version: u32,
    pub status: i32,
    pub process_state: u32,
    pub reserved: u32,
    pub program_id: u64,
    pub entry_point: u64,
    pub mapped_bytes: u64,
    pub mapped_segment_count: u32,
    pub reserved2: u32,
}

struct SystemEntropy {
    source: File,
}

impl SystemEntropy {
    fn open() -> Result<Self, i32> {
        File::open("/dev/urandom")
            .map(|source| Self { source })
            .map_err(|_| TITLE_SESSION_ENTROPY_UNAVAILABLE)
    }
}

impl GuestThreadEntropySource for SystemEntropy {
    fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()> {
        self.source.read_exact(output).map_err(|_| ())
    }
}

/// Opaque process/session object. Its fields are never exposed to C/C++.
pub struct PeanutsAuthenticatedTitleSession {
    runtime: AuthenticatedTitleRuntime,
    entropy: SystemEntropy,
}

fn process_state_code(state: GuestProcessState) -> u32 {
    state as u32
}

fn create_report(
    runtime: &AuthenticatedTitleRuntime,
) -> Result<PeanutsAuthenticatedTitleSessionCreateReport, i32> {
    let state = runtime.process_state().map_err(|_| TITLE_SESSION_QUERY_FAILED)?;
    let module = runtime.loaded_module();
    Ok(PeanutsAuthenticatedTitleSessionCreateReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_OK,
        process_state: process_state_code(state),
        reserved: 0,
        program_id: runtime.program_id(),
        entry_point: runtime.entry_point(),
        mapped_bytes: module.mapped_bytes,
        mapped_segment_count: u32::try_from(module.mapped_segment_count)
            .map_err(|_| TITLE_SESSION_QUERY_FAILED)?,
        reserved2: 0,
    })
}

fn query_report(
    runtime: &AuthenticatedTitleRuntime,
) -> Result<PeanutsAuthenticatedTitleSessionQueryReport, i32> {
    let state = runtime.process_state().map_err(|_| TITLE_SESSION_QUERY_FAILED)?;
    let module = runtime.loaded_module();
    Ok(PeanutsAuthenticatedTitleSessionQueryReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_OK,
        process_state: process_state_code(state),
        reserved: 0,
        program_id: runtime.program_id(),
        entry_point: runtime.entry_point(),
        mapped_bytes: module.mapped_bytes,
        mapped_segment_count: u32::try_from(module.mapped_segment_count)
            .map_err(|_| TITLE_SESSION_QUERY_FAILED)?,
        reserved2: 0,
    })
}

fn step_report(
    step: GuestSchedulerStep,
    state: GuestProcessState,
) -> PeanutsAuthenticatedTitleSessionStepReport {
    PeanutsAuthenticatedTitleSessionStepReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_OK,
        disposition: step.disposition as u32,
        process_state: process_state_code(state),
        thread_id: step.thread_id,
        requeued: u32::from(step.requeued),
        reserved: 0,
    }
}

unsafe fn borrowed_key_bytes<'a>(
    pointer: *const u8,
    length: usize,
    maximum: usize,
    required: bool,
) -> Result<Option<&'a [u8]>, i32> {
    if length > maximum {
        return Err(TITLE_SESSION_KEY_BUFFER_TOO_LARGE);
    }
    if length == 0 {
        return if required {
            Err(TITLE_SESSION_INVALID_KEY_BUFFER)
        } else {
            Ok(None)
        };
    }
    if pointer.is_null() {
        return Err(TITLE_SESSION_INVALID_KEY_BUFFER);
    }
    // SAFETY: the caller must keep the declared readable bytes alive for this
    // synchronous function call.
    Ok(Some(unsafe { core::slice::from_raw_parts(pointer, length) }))
}

/// Create an authenticated NSP/PFS0 title session from a transferred FD.
///
/// SAFETY: owned_fd must be open and ownership is transferred to this function.
/// Key buffers must remain readable for their lengths until return. Output
/// pointers must be writable. The returned handle must be used serially and
/// destroyed exactly once after its last call has returned.
#[no_mangle]
pub unsafe extern "C" fn peanuts_authenticated_title_session_create_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_length: usize,
    title_keys: *const u8,
    title_keys_length: usize,
    config: *const PeanutsAuthenticatedTitleSessionConfig,
    output_handle: *mut *mut PeanutsAuthenticatedTitleSession,
    output_report: *mut PeanutsAuthenticatedTitleSessionCreateReport,
) -> i32 {
    if let Some(handle_output) = unsafe { output_handle.as_mut() } {
        *handle_output = core::ptr::null_mut();
    }
    if owned_fd < 0 {
        if let Some(report) = unsafe { output_report.as_mut() } {
            *report = PeanutsAuthenticatedTitleSessionCreateReport {
                abi_version: TITLE_SESSION_ABI_VERSION,
                status: TITLE_SESSION_INVALID_FD,
                ..PeanutsAuthenticatedTitleSessionCreateReport::default()
            };
        }
        return TITLE_SESSION_INVALID_FD;
    }

    // Adopt before validating other arguments so every early return closes FD.
    let file = unsafe { File::from_raw_fd(owned_fd) };

    let Some(handle_output) = (unsafe { output_handle.as_mut() }) else {
        drop(file);
        return TITLE_SESSION_NULL_OUTPUT;
    };
    *handle_output = core::ptr::null_mut();

    let Some(report_output) = (unsafe { output_report.as_mut() }) else {
        drop(file);
        return TITLE_SESSION_NULL_OUTPUT;
    };
    *report_output = PeanutsAuthenticatedTitleSessionCreateReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_SOURCE_OPEN_FAILED,
        ..PeanutsAuthenticatedTitleSessionCreateReport::default()
    };

    let prod_keys = match unsafe {
        borrowed_key_bytes(prod_keys, prod_keys_length, MAXIMUM_PROD_KEYS_BYTES, true)
    } {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            report_output.status = TITLE_SESSION_INVALID_KEY_BUFFER;
            return TITLE_SESSION_INVALID_KEY_BUFFER;
        },
        Err(status) => {
            report_output.status = status;
            return status;
        }
    };
    let title_keys = match unsafe {
        borrowed_key_bytes(title_keys, title_keys_length, MAXIMUM_TITLE_KEYS_BYTES, false)
    } {
        Ok(bytes) => bytes,
        Err(status) => {
            report_output.status = status;
            return status;
        }
    };

    let runtime_config = if config.is_null() {
        AuthenticatedTitleRuntimeConfig::default()
    } else {
        match unsafe { config.read() }.to_runtime() {
            Ok(value) => value,
            Err(status) => {
                report_output.status = status;
                return status;
            }
        }
    };

    let source = match FileSource::from_file(file) {
        Ok(source) => source,
        Err(_) => {
            report_output.status = TITLE_SESSION_SOURCE_OPEN_FAILED;
            return TITLE_SESSION_SOURCE_OPEN_FAILED;
        }
    };

    let runtime = match AuthenticatedTitleRuntime::load_from_pfs0_source(
        &source,
        prod_keys,
        title_keys,
        runtime_config,
    ) {
        Ok(runtime) => runtime,
        Err(_) => {
            report_output.status = TITLE_SESSION_LOAD_FAILED;
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let entropy = match SystemEntropy::open() {
        Ok(value) => value,
        Err(status) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            report_output.status = status;
            return status;
        }
    };

    let report = match create_report(&runtime) {
        Ok(value) => value,
        Err(status) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            report_output.status = status;
            return status;
        }
    };

    let handle = Box::new(PeanutsAuthenticatedTitleSession { runtime, entropy });
    *handle_output = Box::into_raw(handle);
    *report_output = report;
    TITLE_SESSION_OK
}

/// Execute one bounded CPU slice. Calls for one handle must be serialized.
///
/// SAFETY: handle must be live and output_report must be writable.
#[no_mangle]
pub unsafe extern "C" fn peanuts_authenticated_title_session_run_slice(
    handle: *mut PeanutsAuthenticatedTitleSession,
    instruction_budget: u64,
    output_report: *mut PeanutsAuthenticatedTitleSessionStepReport,
) -> i32 {
    let Some(report) = (unsafe { output_report.as_mut() }) else {
        return TITLE_SESSION_NULL_OUTPUT;
    };
    *report = PeanutsAuthenticatedTitleSessionStepReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_INVALID_HANDLE,
        ..PeanutsAuthenticatedTitleSessionStepReport::default()
    };
    let Some(session) = (unsafe { handle.as_mut() }) else {
        return TITLE_SESSION_INVALID_HANDLE;
    };
    if instruction_budget == 0 || instruction_budget > MAXIMUM_SLICE_INSTRUCTION_BUDGET {
        report.status = TITLE_SESSION_INVALID_INSTRUCTION_BUDGET;
        return TITLE_SESSION_INVALID_INSTRUCTION_BUDGET;
    }

    match session.runtime.run_next_slice(instruction_budget, &mut session.entropy) {
        Ok(step) => {
            let state = match session.runtime.process_state() {
                Ok(state) => state,
                Err(_) => {
                    report.status = TITLE_SESSION_QUERY_FAILED;
                    return TITLE_SESSION_QUERY_FAILED;
                }
            };
            *report = step_report(step, state);
            TITLE_SESSION_OK
        }
        Err(_) => {
            report.status = TITLE_SESSION_RUN_FAILED;
            TITLE_SESSION_RUN_FAILED
        }
    }
}

/// Read the process state and loaded module summary.
///
/// SAFETY: handle must be live and output_report must be writable.
#[no_mangle]
pub unsafe extern "C" fn peanuts_authenticated_title_session_query(
    handle: *mut PeanutsAuthenticatedTitleSession,
    output_report: *mut PeanutsAuthenticatedTitleSessionQueryReport,
) -> i32 {
    let Some(report) = (unsafe { output_report.as_mut() }) else {
        return TITLE_SESSION_NULL_OUTPUT;
    };
    *report = PeanutsAuthenticatedTitleSessionQueryReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_INVALID_HANDLE,
        ..PeanutsAuthenticatedTitleSessionQueryReport::default()
    };
    let Some(session) = (unsafe { handle.as_ref() }) else {
        return TITLE_SESSION_INVALID_HANDLE;
    };

    match query_report(&session.runtime) {
        Ok(value) => {
            *report = value;
            TITLE_SESSION_OK
        }
        Err(status) => {
            report.status = status;
            status
        }
    }
}

/// Stop a Ready session and release all process-owned memory. The caller must
/// stop invoking run_slice before calling this function.
///
/// SAFETY: handle must be a live handle returned by create.
#[no_mangle]
pub unsafe extern "C" fn peanuts_authenticated_title_session_stop(
    handle: *mut PeanutsAuthenticatedTitleSession,
) -> i32 {
    let Some(session) = (unsafe { handle.as_mut() }) else {
        return TITLE_SESSION_INVALID_HANDLE;
    };
    match session.runtime.stop_and_release() {
        Ok(()) => TITLE_SESSION_OK,
        Err(_) => TITLE_SESSION_NOT_TERMINAL,
    }
}

/// Destroy a stopped or faulted session. This refuses to free a live process.
///
/// SAFETY: handle must be live and must not be used again after a successful
/// return. Calls must be serialized.
#[no_mangle]
pub unsafe extern "C" fn peanuts_authenticated_title_session_destroy(
    handle: *mut PeanutsAuthenticatedTitleSession,
) -> i32 {
    let Some(session) = (unsafe { handle.as_mut() }) else {
        return TITLE_SESSION_INVALID_HANDLE;
    };
    if session.runtime.stop_and_release().is_err() {
        return TITLE_SESSION_NOT_TERMINAL;
    }
    // SAFETY: handle was created by Box::into_raw and this is the sole destroy
    // path. The serialized-call contract prevents concurrent use.
    unsafe { drop(Box::from_raw(handle)) };
    TITLE_SESSION_OK
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<usize>() == 8
        && core::mem::size_of::<PeanutsAuthenticatedTitleSessionConfig>() == 48
        && core::mem::size_of::<PeanutsAuthenticatedTitleSessionCreateReport>() == 48
        && core::mem::size_of::<PeanutsAuthenticatedTitleSessionStepReport>() == 32
        && core::mem::size_of::<PeanutsAuthenticatedTitleSessionQueryReport>() == 48
        && MAXIMUM_PROD_KEYS_BYTES == 1024 * 1024
        && MAXIMUM_TITLE_KEYS_BYTES == 1024 * 1024
        && MAXIMUM_GUEST_MEMORY_BUDGET_BYTES == 2 * 1024 * 1024 * 1024
        && MAXIMUM_SLICE_INSTRUCTION_BUDGET == 1_000_000
        && DEFAULT_SLICE_INSTRUCTION_BUDGET == 20_000
        && GuestProcessState::Ready as u32 == 3
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        os::fd::IntoRawFd,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

    fn temp_path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "peanuts-title-session-{}-{}.bin",
            std::process::id(),
            NEXT_FILE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn reports_stable_abi_layouts() {
        assert!(abi_self_check());
    }

    #[test]
    fn default_config_is_layout_versioned_and_matches_runtime_defaults() {
        let config = PeanutsAuthenticatedTitleSessionConfig::default_for_abi();
        assert_eq!(config.abi_version, TITLE_SESSION_CONFIG_ABI_VERSION);
        assert_eq!(config.struct_size as usize, core::mem::size_of::<PeanutsAuthenticatedTitleSessionConfig>());
        let runtime = config.to_runtime().unwrap();
        assert_eq!(runtime.guest_memory_budget_bytes, AuthenticatedTitleRuntimeConfig::default().guest_memory_budget_bytes);
        assert_eq!(runtime.filesystem_index, 0);
    }

    #[test]
    fn rejects_unsafe_memory_and_stack_configuration() {
        let mut config = PeanutsAuthenticatedTitleSessionConfig::default_for_abi();
        config.guest_memory_budget_bytes = MAXIMUM_GUEST_MEMORY_BUDGET_BYTES + 1;
        assert_eq!(config.to_runtime(), Err(TITLE_SESSION_INVALID_CONFIG));

        let mut config = PeanutsAuthenticatedTitleSessionConfig::default_for_abi();
        config.struct_size -= 1;
        assert_eq!(config.to_runtime(), Err(TITLE_SESSION_INVALID_CONFIG));
    }

    #[test]
    fn rejects_invalid_fd_without_touching_output_handle() {
        let mut handle = core::ptr::null_mut();
        let mut report = PeanutsAuthenticatedTitleSessionCreateReport::default();
        let status = unsafe {
            peanuts_authenticated_title_session_create_owned_fd(
                -1,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                core::ptr::null(),
                &mut handle,
                &mut report,
            )
        };
        assert_eq!(status, TITLE_SESSION_INVALID_FD);
        assert!(handle.is_null());
        assert_eq!(report.status, TITLE_SESSION_INVALID_FD);
    }

    #[test]
    fn closes_owned_fd_on_null_output_pointer() {
        let path = temp_path();
        let mut file = File::create(&path).unwrap();
        file.write_all(b"test").unwrap();
        file.sync_all().unwrap();
        drop(file);

        let fd = File::open(&path).unwrap().into_raw_fd();
        let status = unsafe {
            peanuts_authenticated_title_session_create_owned_fd(
                fd,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                core::ptr::null(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
        };
        assert_eq!(status, TITLE_SESSION_NULL_OUTPUT);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_missing_prod_keys_and_leaves_no_session_handle() {
        let path = temp_path();
        std::fs::write(&path, b"not a package").unwrap();
        let fd = File::open(&path).unwrap().into_raw_fd();
        let mut handle = core::ptr::null_mut();
        let mut report = PeanutsAuthenticatedTitleSessionCreateReport::default();
        let status = unsafe {
            peanuts_authenticated_title_session_create_owned_fd(
                fd,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                core::ptr::null(),
                &mut handle,
                &mut report,
            )
        };
        assert_eq!(status, TITLE_SESSION_INVALID_KEY_BUFFER);
        assert!(handle.is_null());
        assert_eq!(report.status, TITLE_SESSION_INVALID_KEY_BUFFER);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_oversized_key_buffer_before_parsing() {
        let path = temp_path();
        std::fs::write(&path, b"not a package").unwrap();
        let fd = File::open(&path).unwrap().into_raw_fd();
        let keys = vec![b'k'; MAXIMUM_PROD_KEYS_BYTES + 1];
        let mut handle = core::ptr::null_mut();
        let mut report = PeanutsAuthenticatedTitleSessionCreateReport::default();
        let status = unsafe {
            peanuts_authenticated_title_session_create_owned_fd(
                fd,
                keys.as_ptr(),
                keys.len(),
                core::ptr::null(),
                0,
                core::ptr::null(),
                &mut handle,
                &mut report,
            )
        };
        assert_eq!(status, TITLE_SESSION_KEY_BUFFER_TOO_LARGE);
        assert!(handle.is_null());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn null_handles_are_rejected_without_panicking() {
        let mut step = PeanutsAuthenticatedTitleSessionStepReport::default();
        assert_eq!(
            unsafe {
                peanuts_authenticated_title_session_run_slice(
                    core::ptr::null_mut(),
                    1,
                    &mut step,
                )
            },
            TITLE_SESSION_INVALID_HANDLE
        );
        let mut query = PeanutsAuthenticatedTitleSessionQueryReport::default();
        assert_eq!(
            unsafe {
                peanuts_authenticated_title_session_query(
                    core::ptr::null_mut(),
                    &mut query,
                )
            },
            TITLE_SESSION_INVALID_HANDLE
        );
        assert_eq!(
            unsafe { peanuts_authenticated_title_session_stop(core::ptr::null_mut()) },
            TITLE_SESSION_INVALID_HANDLE
        );
        assert_eq!(
            unsafe { peanuts_authenticated_title_session_destroy(core::ptr::null_mut()) },
            TITLE_SESSION_INVALID_HANDLE
        );
    }
}
