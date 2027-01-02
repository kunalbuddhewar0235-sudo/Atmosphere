//! Persistent Rust session ownership for authenticated NSP title execution.
//!
//! Android transfers a duplicated read-only package descriptor into this
//! module. Rust performs metadata-NCA/CNMT/Program-NCA/NPDM/NSO loading, retains
//! the process runtime behind a monotonic opaque handle, and exposes bounded
//! execution slices. One active title is allowed to bound device memory use.

use crate::{
    guest_gpu_memory_map::{GuestGpuBufferIdentity, GuestGpuMemoryObjectIdentity},
    parallel_runtime_contracts::ResourceAccess,
    authenticated_title_runtime::{
        AuthenticatedTitleRuntime, AuthenticatedTitleRuntimeConfig,
        AuthenticatedTitleRuntimeError, PendingDrawStageError, PendingGpuDrawBatch,
        DEFAULT_GUEST_MEMORY_BUDGET_BYTES,
    },
    guest_process::GuestProcessState,
    guest_memory_budget::{
        calculate_guest_memory_budget, split_guest_memory_backing_budget,
        GuestMemoryBudgetSample, GuestMemoryBudgetPlan, MAXIMUM_GUEST_MEMORY_BUDGET_BYTES,
    },
    guest_scheduler::GuestSchedulerDisposition,
    live_gpu_frame_coordinator::LiveTitleDrawBackend,
    maxwell_vulkan_graphics_pipeline::GraphicsDeviceLimits,
    nvdrv::{
        NvDrvDevice, NvDrvReply, MAX_NVHOST_GPFIFO_INLINE_BYTES,
    },
    nvhost_syncpoint::NvHostFence,
    hid_input::{HidInputError, HidInputSnapshot, HidInputState},
    guest_thread_create::GuestThreadEntropySource,
    nca_prod_keys::MAXIMUM_PROD_KEYS_BYTES,
    nca_title_keys::MAXIMUM_TITLE_KEYS_BYTES,
    package::FileSource,
};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs::File,
    io::Read,
    os::fd::FromRawFd,
    sync::{Mutex, MutexGuard, OnceLock},
};

pub const TITLE_SESSION_ABI_VERSION: u32 = 1;
/// Descriptor sentinel: inspect the base NSP as the update package too.
pub const TITLE_SESSION_UPDATE_SAME_AS_BASE_FD: i32 = -2;
/// PeanutsTitleSessionCreateReport.flags: key candidate used, with NCA
/// Sign1, exact Rights ID, and section HTree validation all passing.
pub const TITLE_SESSION_CREATE_FLAG_TICKET_KEY_CANDIDATE_USED: u32 = 1 << 0;

pub const TITLE_SESSION_OK: i32 = 0;
pub const TITLE_SESSION_INVALID_ARGUMENT: i32 = -1;
pub const TITLE_SESSION_INVALID_FD: i32 = -2;
pub const TITLE_SESSION_INVALID_KEYS: i32 = -3;
pub const TITLE_SESSION_SOURCE_OPEN_FAILED: i32 = -4;
pub const TITLE_SESSION_LOAD_FAILED: i32 = -5;
pub const TITLE_SESSION_ENTROPY_UNAVAILABLE: i32 = -6;
pub const TITLE_SESSION_REGISTRY_POISONED: i32 = -7;
pub const TITLE_SESSION_ALREADY_ACTIVE: i32 = -8;
pub const TITLE_SESSION_HANDLE_EXHAUSTED: i32 = -9;
pub const TITLE_SESSION_NOT_FOUND: i32 = -10;
pub const TITLE_SESSION_RUNTIME_FAILED: i32 = -11;
pub const TITLE_SESSION_INVALID_BUDGET: i32 = -12;
pub const TITLE_SESSION_INSUFFICIENT_MEMORY: i32 = -13;

pub const MAXIMUM_TITLE_INSTRUCTION_BUDGET_PER_SLICE: u64 = 1_000_000;
pub const MAXIMUM_ACTIVE_TITLE_SESSIONS: usize = 1;
pub const MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES: u64 = MAXIMUM_GUEST_MEMORY_BUDGET_BYTES;
pub const MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsTitleSessionCreateReport {
    pub abi_version: u32,
    pub status: i32,
    pub session_handle: u64,
    pub program_id: u64,
    pub entry_point: u64,
    pub guest_memory_budget_bytes: u64,
    /// Bit flags describing non-fatal, cryptographically constrained loader paths.
    pub flags: u32,
    pub reserved: u32,
}

/// Rust-computed guest-memory plan. Android passes only raw ActivityManager
/// readings; the budget policy and launch decision stay in this Rust module.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsGuestMemoryBudgetReport {
    pub abi_version: u32,
    pub status: i32,
    pub total_memory_bytes: u64,
    pub available_memory_bytes: u64,
    pub host_reserve_bytes: u64,
    pub guest_memory_budget_bytes: u64,
    pub effective_cap_bytes: u64,
    pub absolute_cap_bytes: u64,
    pub flags: u32,
    pub reserved: u32,
}

fn guest_memory_budget_report(plan: GuestMemoryBudgetPlan) -> PeanutsGuestMemoryBudgetReport {
    PeanutsGuestMemoryBudgetReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: plan.status,
        total_memory_bytes: plan.total_memory_bytes,
        available_memory_bytes: plan.available_memory_bytes,
        host_reserve_bytes: plan.host_reserve_bytes,
        guest_memory_budget_bytes: plan.guest_memory_budget_bytes,
        effective_cap_bytes: plan.effective_cap_bytes,
        absolute_cap_bytes: plan.absolute_cap_bytes,
        flags: plan.flags,
        reserved: 0,
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsTitleGpuMemoryObjectIdentity {
    pub memory_handle: u32,
    pub reserved: u32,
    pub generation: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsTitleGuestGpuBufferIdentity {
    pub memory_handle: u32,
    pub reserved: u32,
    pub allocation_generation: u64,
    pub allocation_offset: u64,
    pub content_revision: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsTitleSessionStepReport {
    pub abi_version: u32,
    pub status: i32,
    pub process_state: u32,
    pub disposition: u32,
    pub thread_id: u64,
    pub program_id: u64,
    pub entry_point: u64,
    pub slices_completed: u64,
    pub requeued: u32,
    pub reserved: u32,
}

struct OsSecureEntropy {
    source: File,
}

impl OsSecureEntropy {
    fn open() -> std::io::Result<Self> {
        File::open("/dev/urandom").map(|source| Self { source })
    }
}

impl GuestThreadEntropySource for OsSecureEntropy {
    fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()> {
        self.source.read_exact(output).map_err(|_| ())
    }
}

struct ActiveTitleSession {
    runtime: AuthenticatedTitleRuntime,
    entropy: OsSecureEntropy,
    slices_completed: u64,
}

static NEXT_SESSION_HANDLE: AtomicU64 = AtomicU64::new(1);
static SESSION_CREATION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

thread_local! {
    // The Android loader retrieves the error on the same worker thread that
    // performed the synchronous creation call. Thread-local storage prevents
    // a later session attempt from overwriting this caller's failure detail.
    static LAST_TITLE_SESSION_LOAD_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Take the detailed reason produced by the most recent failed authenticated
/// title load on the current thread.
pub fn take_last_title_session_load_error() -> Option<String> {
    LAST_TITLE_SESSION_LOAD_ERROR.with(|last_error| last_error.borrow_mut().take())
}

fn set_last_title_session_load_error(detail: Option<String>) {
    LAST_TITLE_SESSION_LOAD_ERROR.with(|last_error| {
        *last_error.borrow_mut() = detail;
    });
}
static SESSION_REGISTRY: OnceLock<Mutex<HashMap<u64, ActiveTitleSession>>> = OnceLock::new();

// Host input must not contend with the session registry: bounded guest CPU
// slices hold that registry mutex while executing. The independent input lock
// keeps Android dispatch responsive and is keyed by the one active title handle.
static HID_INPUT_SESSION_HANDLE: AtomicU64 = AtomicU64::new(0);
static HID_INPUT_STATE: OnceLock<Mutex<HidInputState>> = OnceLock::new();

struct SessionCreationReservation;

impl SessionCreationReservation {
    fn try_acquire() -> Result<Self, i32> {
        SESSION_CREATION_IN_PROGRESS
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| TITLE_SESSION_ALREADY_ACTIVE)?;

        let sessions = match registry().lock() {
            Ok(sessions) => sessions,
            Err(_) => {
                SESSION_CREATION_IN_PROGRESS.store(false, Ordering::Release);
                return Err(TITLE_SESSION_REGISTRY_POISONED);
            }
        };
        if !sessions.is_empty() {
            SESSION_CREATION_IN_PROGRESS.store(false, Ordering::Release);
            return Err(TITLE_SESSION_ALREADY_ACTIVE);
        }
        drop(sessions);
        Ok(Self)
    }
}

impl Drop for SessionCreationReservation {
    fn drop(&mut self) {
        SESSION_CREATION_IN_PROGRESS.store(false, Ordering::Release);
    }
}

fn registry() -> &'static Mutex<HashMap<u64, ActiveTitleSession>> {
    SESSION_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hid_input_state() -> &'static Mutex<HidInputState> {
    HID_INPUT_STATE.get_or_init(|| Mutex::new(HidInputState::default()))
}

fn lock_hid_input_for_session(
    session_handle: u64,
) -> Result<MutexGuard<'static, HidInputState>, i32> {
    if session_handle == 0
        || HID_INPUT_SESSION_HANDLE.load(Ordering::Acquire) != session_handle
    {
        return Err(TITLE_SESSION_NOT_FOUND);
    }
    let state = hid_input_state()
        .lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    if HID_INPUT_SESSION_HANDLE.load(Ordering::Acquire) != session_handle {
        return Err(TITLE_SESSION_NOT_FOUND);
    }
    Ok(state)
}

/// Apply a fresh Android memory observation to a live title. Invalid, low or
/// insufficient samples stop additional guest-page commitment at the already
/// committed floor; a ready sample restores capacity only up to the launch cap.
/// Cached unmapped pages are released before the new limit is applied.
pub fn apply_title_memory_pressure_sample(
    session_handle: u64,
    sample: GuestMemoryBudgetSample,
) -> Result<(i32, u64, u64, u64, u64, u64), i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let plan = calculate_guest_memory_budget(sample);
    let requested = if plan.status == 0 {
        // The title's guest CPU pages and native Adreno backing share one
        // aggregate host budget. Keep three quarters available to guest RAM;
        // the remaining quarter is reserved for the Vulkan-side allocator.
        split_guest_memory_backing_budget(plan.guest_memory_budget_bytes).0
    } else {
        0
    };
    let mut sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    if plan.status == 0 {
        session.runtime.restore_memory_pool_applet_limit();
    } else {
        // A low/invalid host sample clamps future Applet allocations to 16 MiB.
        // Existing leases remain live; PoolExhausted only means their current
        // usage is above the new limit and must drain before new allocations.
        match session.runtime.apply_memory_pool_low_memory_pressure() {
            Ok(()) | Err(AuthenticatedTitleRuntimeError::MemoryPools(
                crate::guest_memory_pools::GuestMemoryPoolError::PoolExhausted,
            )) => {}
            Err(_) => return Err(TITLE_SESSION_RUNTIME_FAILED),
        }
    }
    let released = session.runtime.trim_cached_guest_memory()
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)?;
    let (previous, applied, committed) = session.runtime
        .set_guest_memory_backing_budget(requested)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)?;
    Ok((plan.status, released, previous, requested, applied, committed))
}

/// Release the title's bounded pool of currently unused guest backing pages.
/// The registry lock serializes the trim with CPU slices and session teardown.
pub fn trim_cached_guest_memory(session_handle: u64) -> Result<u64, i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.trim_cached_guest_memory()
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

/// Copy a readable range from a live title's process-owned GuestMemory.
/// The registry mutex serializes this snapshot against the bounded CPU slice
/// and process teardown; the revision is captured with the copied bytes.
pub fn copy_guest_memory_with_revision(
    session_handle: u64,
    guest_address: u64,
    output: &mut [u8],
) -> Result<u64, i32> {
    if session_handle == 0 || output.is_empty()
        || output.len() > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.read_guest_memory_with_revision(guest_address, output)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

/// Query a readable guest range's current region revision without copying.
pub fn guest_memory_revision(
    session_handle: u64,
    guest_address: u64,
    length: usize,
) -> Result<u64, i32> {
    if session_handle == 0 || length == 0
        || length > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.guest_memory_revision(guest_address, length)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

/// Add one guest Tegra GPU VA region to the active process's own address space.
pub fn add_guest_gpu_va_region(
    session_handle: u64,
    base: u64,
    page_size: u32,
    page_count: u64,
) -> Result<(), i32> {
    if session_handle == 0 || base == 0 || page_size == 0 || page_count == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.add_gpu_va_region(base, page_size, page_count)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn reserve_guest_gpu_va(
    session_handle: u64,
    pages: u64,
    page_size: u32,
    alignment: u64,
) -> Result<u64, i32> {
    if session_handle == 0 || pages == 0 || page_size == 0 || alignment == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.reserve_gpu_va(pages, page_size, alignment)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn free_guest_gpu_va(
    session_handle: u64,
    gpu_va: u64,
    pages: u64,
    page_size: u32,
) -> Result<(), i32> {
    if session_handle == 0 || gpu_va == 0 || pages == 0 || page_size == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.free_gpu_va(gpu_va, pages, page_size)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn register_title_guest_gpu_memory(
    session_handle: u64,
    memory_handle: u32,
    guest_cpu_base: u64,
    byte_len: u64,
    access: u8,
) -> Result<GuestGpuMemoryObjectIdentity, i32> {
    if session_handle == 0 || memory_handle == 0 || guest_cpu_base == 0 || byte_len == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let access = match access {
        0 => ResourceAccess::ReadOnly,
        1 => ResourceAccess::WriteOnly,
        2 => ResourceAccess::ReadWrite,
        _ => return Err(TITLE_SESSION_INVALID_ARGUMENT),
    };
    if !access.permits(ResourceAccess::ReadOnly) {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.register_gpu_memory(memory_handle, guest_cpu_base, byte_len, access)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn map_title_guest_gpu_buffer(
    session_handle: u64,
    identity: GuestGpuMemoryObjectIdentity,
    buffer_offset: u64,
    mapping_size: u64,
    gpu_va: u64,
) -> Result<(), i32> {
    if session_handle == 0 || identity.memory_handle == 0 || identity.generation == 0
        || mapping_size == 0 || gpu_va == 0
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.map_gpu_buffer(identity, buffer_offset, mapping_size, gpu_va)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn unmap_title_guest_gpu_buffer(
    session_handle: u64,
    gpu_va: u64,
) -> Result<(), i32> {
    if session_handle == 0 || gpu_va == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.unmap_gpu_buffer(gpu_va)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn unregister_title_guest_gpu_memory(
    session_handle: u64,
    identity: GuestGpuMemoryObjectIdentity,
) -> Result<(), i32> {
    if session_handle == 0 || identity.memory_handle == 0 || identity.generation == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.unregister_gpu_memory(identity)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}


fn hid_input_error_status(error: HidInputError) -> i32 {
    match error {
        HidInputError::InvalidInput => TITLE_SESSION_INVALID_ARGUMENT,
        HidInputError::DeviceLimit | HidInputError::TouchLimit => TITLE_SESSION_RUNTIME_FAILED,
    }
}

pub fn update_title_hid_key(
    session_handle: u64, device_id: i32, android_key_code: i32, pressed: bool,
) -> Result<bool, i32> {
    let mut state = lock_hid_input_for_session(session_handle)?;
    state.update_android_key(device_id, android_key_code, pressed)
        .map_err(hid_input_error_status)
}

pub fn update_title_hid_axes(
    session_handle: u64, device_id: i32,
    left_x: f32, left_y: f32, right_x: f32, right_y: f32,
    left_trigger: f32, right_trigger: f32,
) -> Result<(), i32> {
    let mut state = lock_hid_input_for_session(session_handle)?;
    state.update_android_axes(
        device_id, left_x, left_y, right_x, right_y, left_trigger, right_trigger,
    ).map_err(hid_input_error_status)
}

pub fn update_title_hid_touch(
    session_handle: u64, pointer_id: u32, x: f32, y: f32,
    width: u32, height: u32, active: bool,
) -> Result<(), i32> {
    let mut state = lock_hid_input_for_session(session_handle)?;
    state.update_touch(pointer_id, x, y, width, height, active)
        .map_err(hid_input_error_status)
}

pub fn remove_title_hid_input_device(session_handle: u64, device_id: i32) -> Result<(), i32> {
    let mut state = lock_hid_input_for_session(session_handle)?;
    state.remove_device(device_id).map_err(hid_input_error_status)
}

pub fn clear_title_hid_touches(session_handle: u64) -> Result<(), i32> {
    let mut state = lock_hid_input_for_session(session_handle)?;
    state.clear_touches();
    Ok(())
}

/// Release controller buttons, axes and touches after Android loses the input
/// surface. Touch End state is retained for the next guest HID sample.
pub fn reset_title_hid_input(session_handle: u64) -> Result<(), i32> {
    let mut state = lock_hid_input_for_session(session_handle)?;
    state.clear_all();
    Ok(())
}

/// Rust-only snapshot consumed by the subsequent Horizon HID service adapter.
pub fn title_hid_input_snapshot(session_handle: u64) -> Result<HidInputSnapshot, i32> {
    let state = lock_hid_input_for_session(session_handle)?;
    Ok(state.snapshot())
}

/// Snapshot actual Application/Applet/System pool usage and launch-time ceilings
/// for the active title. Diagnostic UI uses this instead of estimating live use.
pub fn title_memory_pool_snapshot(
    session_handle: u64,
) -> Result<(
    crate::guest_memory_pools::GuestMemoryPoolSnapshot,
    crate::guest_memory_pools::GuestMemoryPoolPlan,
), i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    let snapshot = session.runtime.memory_pool_snapshot()
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)?;
    let plan = session.runtime.memory_pool_plan()
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)?;
    Ok((snapshot, plan))
}

pub unsafe fn peanuts_title_session_hid_update_key(
    session_handle: u64, device_id: i32, android_key_code: i32,
    pressed: u32, output_mapped: *mut u32,
) -> i32 {
    if output_mapped.is_null() || pressed > 1 { return TITLE_SESSION_INVALID_ARGUMENT; }
    unsafe { output_mapped.write(0) };
    match update_title_hid_key(session_handle, device_id, android_key_code, pressed != 0) {
        Ok(mapped) => {
            unsafe { output_mapped.write(if mapped { 1 } else { 0 }) };
            TITLE_SESSION_OK
        }
        Err(status) => status,
    }
}

pub fn peanuts_title_session_hid_update_axes(
    session_handle: u64, device_id: i32,
    left_x: f32, left_y: f32, right_x: f32, right_y: f32,
    left_trigger: f32, right_trigger: f32,
) -> i32 {
    match update_title_hid_axes(
        session_handle, device_id, left_x, left_y, right_x, right_y, left_trigger, right_trigger,
    ) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

pub fn peanuts_title_session_hid_update_touch(
    session_handle: u64, pointer_id: u32, x: f32, y: f32,
    width: u32, height: u32, active: u32,
) -> i32 {
    if active > 1 { return TITLE_SESSION_INVALID_ARGUMENT; }
    match update_title_hid_touch(
        session_handle, pointer_id, x, y, width, height, active != 0,
    ) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

pub fn peanuts_title_session_hid_remove_device(
    session_handle: u64, device_id: i32,
) -> i32 {
    match remove_title_hid_input_device(session_handle, device_id) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

pub fn peanuts_title_session_hid_clear_touches(session_handle: u64) -> i32 {
    match clear_title_hid_touches(session_handle) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

pub fn nvdrv_open_title_device(
    session_handle: u64,
    device_kind: u32,
) -> Result<u32, i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let device = match device_kind {
        0 => NvDrvDevice::NvMap,
        1 => NvDrvDevice::NvHostAsGpu,
        2 => NvDrvDevice::NvHostGpu,
        3 => NvDrvDevice::NvHostCtrl,
        _ => return Err(TITLE_SESSION_INVALID_ARGUMENT),
    };
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.nvdrv_open(device)
        .map_err(|error| runtime_error_status(&error))
}

/// Execute one Switch Ioctl2 request: a small fixed header and a separate
/// bounded inline input buffer. Only SUBMIT_GPFIFO2 currently uses this path.
pub fn nvdrv_title_ioctl2(
    session_handle: u64,
    fd: u32,
    command: u32,
    input: &[u8],
    inline_input: &[u8],
) -> Result<NvDrvReply, i32> {
    if session_handle == 0 || input.len() != 24
        || inline_input.is_empty()
        || inline_input.len() > MAX_NVHOST_GPFIFO_INLINE_BYTES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.nvdrv_ioctl2(fd, command, input, inline_input)
        .map_err(|error| runtime_error_status(&error))
}

pub fn nvdrv_title_ioctl(
    session_handle: u64,
    fd: u32,
    command: u32,
    input: &[u8],
) -> Result<NvDrvReply, i32> {
    if session_handle == 0 || input.is_empty() || input.len() > 64 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.nvdrv_ioctl(fd, command, input)
        .map_err(|error| runtime_error_status(&error))
}

pub fn nvdrv_close_title_device(session_handle: u64, fd: u32) -> Result<(), i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.nvdrv_close(fd)
        .map_err(|error| runtime_error_status(&error))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TitleDrawSessionError {
    InvalidArgument,
    SessionNotFound,
    RegistryPoisoned,
    RuntimeStatus(i32),
    Stage(PendingDrawStageError),
}

/// Returns the currently active authenticated title session handle, if one is
/// live (at most one active title session is permitted at a time).
pub fn active_title_session_handle() -> Option<u64> {
    let handle = HID_INPUT_SESSION_HANDLE.load(Ordering::Acquire);
    (handle != 0).then_some(handle)
}

/// Atomically drain and stage pending Maxwell draws from `session_handle`
/// without advancing any `nvhost` syncpoint `min_value`.
pub fn drain_title_pending_maxwell_draws(
    session_handle: u64,
    limits: &GraphicsDeviceLimits,
) -> Result<Option<PendingGpuDrawBatch>, TitleDrawSessionError> {
    if session_handle == 0 {
        return Err(TitleDrawSessionError::InvalidArgument);
    }
    let mut sessions = registry()
        .lock()
        .map_err(|_| TitleDrawSessionError::RegistryPoisoned)?;
    let session = sessions
        .get_mut(&session_handle)
        .ok_or(TitleDrawSessionError::SessionNotFound)?;
    session
        .runtime
        .drain_and_stage_pending_maxwell_draws(limits)
        .map_err(TitleDrawSessionError::Stage)
}

/// Retire `submission_ids` on `session_handle` after the real Vulkan fence
/// has signaled (`vkWaitForFences` returned `Ok(())`).
pub fn complete_title_gpu_submissions(
    session_handle: u64,
    submission_ids: &[u64],
) -> Result<Vec<NvHostFence>, TitleDrawSessionError> {
    if session_handle == 0 {
        return Err(TitleDrawSessionError::InvalidArgument);
    }
    let mut sessions = registry()
        .lock()
        .map_err(|_| TitleDrawSessionError::RegistryPoisoned)?;
    let session = sessions
        .get_mut(&session_handle)
        .ok_or(TitleDrawSessionError::SessionNotFound)?;
    session
        .runtime
        .complete_gpu_submissions(submission_ids)
        .map_err(|error| TitleDrawSessionError::RuntimeStatus(runtime_error_status(&error)))
}

/// Cancel `submission_ids` on `session_handle` without advancing syncpoint
/// `min_value`.
pub fn fail_title_gpu_submissions(
    session_handle: u64,
    submission_ids: &[u64],
) -> Result<(), TitleDrawSessionError> {
    if session_handle == 0 {
        return Err(TitleDrawSessionError::InvalidArgument);
    }
    let mut sessions = registry()
        .lock()
        .map_err(|_| TitleDrawSessionError::RegistryPoisoned)?;
    let session = sessions
        .get_mut(&session_handle)
        .ok_or(TitleDrawSessionError::SessionNotFound)?;
    session
        .runtime
        .fail_gpu_submissions(submission_ids)
        .map_err(|error| TitleDrawSessionError::RuntimeStatus(runtime_error_status(&error)))
}

/// Production `LiveTitleDrawBackend` backed by the single-active-title session
/// registry.
#[derive(Clone, Copy, Debug, Default)]
pub struct AndroidTitleSessionDrawBackend;

impl LiveTitleDrawBackend for AndroidTitleSessionDrawBackend {
    type Error = TitleDrawSessionError;

    fn active_session_handle(&self) -> Option<u64> {
        active_title_session_handle()
    }

    fn drain_pending_draws(
        &mut self,
        session_handle: u64,
        limits: &GraphicsDeviceLimits,
    ) -> Result<Option<PendingGpuDrawBatch>, Self::Error> {
        drain_title_pending_maxwell_draws(session_handle, limits)
    }

    fn complete_submissions(
        &mut self,
        session_handle: u64,
        submission_ids: &[u64],
    ) -> Result<Vec<NvHostFence>, Self::Error> {
        complete_title_gpu_submissions(session_handle, submission_ids)
    }

    fn fail_submissions(
        &mut self,
        session_handle: u64,
        submission_ids: &[u64],
    ) -> Result<(), Self::Error> {
        match fail_title_gpu_submissions(session_handle, submission_ids) {
            // A missing session has already passed through successful
            // stop_and_release, which destroys its guest submission state.
            // Treat that terminal cleanup as an idempotent cancellation so a
            // stale batch cannot block the next authenticated title.
            Err(TitleDrawSessionError::SessionNotFound) => Ok(()),
            result => result,
        }
    }
}

pub fn copy_guest_gpu_memory_with_revision(
    session_handle: u64,
    guest_gpu_va: u64,
    output: &mut [u8],
) -> Result<u64, i32> {
    if session_handle == 0 || guest_gpu_va == 0 || output.is_empty()
        || output.len() > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.read_guest_gpu_memory_with_revision(guest_gpu_va, output)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn title_guest_gpu_memory_identity_and_revision(
    session_handle: u64,
    guest_gpu_va: u64,
    length: usize,
) -> Result<(GuestGpuBufferIdentity, u64), i32> {
    if session_handle == 0 || guest_gpu_va == 0 || length == 0
        || length > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.guest_gpu_memory_identity_and_revision(guest_gpu_va, length)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn copy_guest_gpu_memory_with_expected_identity(
    session_handle: u64,
    guest_gpu_va: u64,
    expected: GuestGpuBufferIdentity,
    output: &mut [u8],
) -> Result<u64, i32> {
    if session_handle == 0 || guest_gpu_va == 0 || output.is_empty()
        || output.len() > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.read_guest_gpu_memory_with_expected_identity(
        guest_gpu_va, expected, output,
    ).map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

pub fn title_guest_gpu_memory_revision(
    session_handle: u64,
    guest_gpu_va: u64,
    length: usize,
) -> Result<u64, i32> {
    if session_handle == 0 || guest_gpu_va == 0 || length == 0
        || length > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock().map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle).ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.guest_gpu_memory_revision(guest_gpu_va, length)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

fn next_session_handle() -> Option<u64> {
    NEXT_SESSION_HANDLE
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1).filter(|next| *next != 0)
        })
        .ok()
}

fn runtime_error_status(error: &AuthenticatedTitleRuntimeError) -> i32 {
    match error {
        AuthenticatedTitleRuntimeError::InvalidConfiguration => TITLE_SESSION_INVALID_ARGUMENT,
        AuthenticatedTitleRuntimeError::Memory(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::MemoryPools(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::Catalog(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::MetadataNcaDiscovery(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::PatchMetadataDiscovery(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::TitleContentResolve(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::UpdateDoesNotMatchBaseApplication => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::Pfs0(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::Process(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::ThreadPolicy(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::ServiceRegistrationFailed => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::NvDrv(_) => TITLE_SESSION_RUNTIME_FAILED,
        AuthenticatedTitleRuntimeError::Released => TITLE_SESSION_NOT_FOUND,
    }
}

fn process_state_code(state: GuestProcessState) -> u32 {
    state as u32
}

fn disposition_code(disposition: GuestSchedulerDisposition) -> u32 {
    disposition as u32
}

fn is_valid_instruction_budget(instruction_budget: u64) -> bool {
    (1..=MAXIMUM_TITLE_INSTRUCTION_BUDGET_PER_SLICE).contains(&instruction_budget)
}

fn write_create_report(output: &mut PeanutsTitleSessionCreateReport, status: i32) {
    *output = PeanutsTitleSessionCreateReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status,
        ..PeanutsTitleSessionCreateReport::default()
    };
}

/// Compute a device-aware title memory budget from raw Android memory readings.
///
/// low_memory and low_ram_device are strict 0/1 flags. The output is initialized
/// on every non-null path, including low-memory and invalid-sample cases.
pub unsafe fn peanuts_guest_memory_budget_plan(
    total_memory_bytes: u64,
    available_memory_bytes: u64,
    memory_threshold_bytes: u64,
    low_memory: u32,
    low_ram_device: u32,
    output: *mut PeanutsGuestMemoryBudgetReport,
) -> i32 {
    let Some(output) = (unsafe { output.as_mut() }) else {
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    *output = PeanutsGuestMemoryBudgetReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_INVALID_ARGUMENT,
        ..PeanutsGuestMemoryBudgetReport::default()
    };
    if low_memory > 1 || low_ram_device > 1 {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }

    let plan = calculate_guest_memory_budget(GuestMemoryBudgetSample {
        total_memory_bytes,
        available_memory_bytes,
        memory_threshold_bytes,
        low_memory: low_memory != 0,
        low_ram_device: low_ram_device != 0,
    });
    *output = guest_memory_budget_report(plan);
    plan.status
}

/// Trim unused guest backing pages for a live title session. Only the bounded
/// recycle cache is affected; committed guest pages and GPU-owned memory stay
/// resident. The session registry lock provides the CPU-slice teardown boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsTitleSessionMemoryPressureReport {
    pub abi_version: u32,
    pub status: i32,
    pub budget_status: i32,
    pub reserved: u32,
    pub released_cached_bytes: u64,
    pub previous_budget_bytes: u64,
    pub requested_budget_bytes: u64,
    pub applied_budget_bytes: u64,
    pub committed_bytes: u64,
}

/// Rebudget a live title from the latest Android ActivityManager sample.
pub unsafe fn peanuts_title_session_apply_memory_pressure(
    session_handle: u64,
    total_memory_bytes: u64,
    available_memory_bytes: u64,
    memory_threshold_bytes: u64,
    low_memory: u32,
    low_ram_device: u32,
    output: *mut PeanutsTitleSessionMemoryPressureReport,
) -> i32 {
    let Some(output) = (unsafe { output.as_mut() }) else {
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    *output = PeanutsTitleSessionMemoryPressureReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_INVALID_ARGUMENT,
        ..PeanutsTitleSessionMemoryPressureReport::default()
    };
    if low_memory > 1 || low_ram_device > 1 {
        output.status = TITLE_SESSION_INVALID_ARGUMENT;
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let sample = GuestMemoryBudgetSample {
        total_memory_bytes,
        available_memory_bytes,
        memory_threshold_bytes,
        low_memory: low_memory != 0,
        low_ram_device: low_ram_device != 0,
    };
    match apply_title_memory_pressure_sample(session_handle, sample) {
        Ok((budget_status, released, previous, requested, applied, committed)) => {
            *output = PeanutsTitleSessionMemoryPressureReport {
                abi_version: TITLE_SESSION_ABI_VERSION,
                status: TITLE_SESSION_OK,
                budget_status,
                reserved: 0,
                released_cached_bytes: released,
                previous_budget_bytes: previous,
                requested_budget_bytes: requested,
                applied_budget_bytes: applied,
                committed_bytes: committed,
            };
            TITLE_SESSION_OK
        }
        Err(status) => {
            output.status = status;
            status
        }
    }
}

pub unsafe fn peanuts_title_session_trim_cached_guest_memory(
    session_handle: u64,
    output_released_bytes: *mut u64,
) -> i32 {
    let Some(output) = (unsafe { output_released_bytes.as_mut() }) else {
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    *output = 0;
    match trim_cached_guest_memory(session_handle) {
        Ok(released) => {
            *output = released;
            TITLE_SESSION_OK
        }
        Err(status) => status,
    }
}

/// Backward-compatible single-NSP memory-sample entry point.
///
/// # Safety
/// Same ownership and pointer requirements as the base/update memory-sample API.
pub unsafe fn peanuts_title_session_create_from_pfs0_owned_fd_with_memory_sample(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    total_memory_bytes: u64,
    available_memory_bytes: u64,
    memory_threshold_bytes: u64,
    low_memory: u32,
    low_ram_device: u32,
    output: *mut PeanutsTitleSessionCreateReport,
    plan_output: *mut PeanutsGuestMemoryBudgetReport,
) -> i32 {
    unsafe {
        peanuts_title_session_create_from_base_and_update_pfs0_owned_fds_with_memory_sample(
            owned_fd, -1, prod_keys, prod_keys_size, title_keys, title_keys_size,
            total_memory_bytes, available_memory_bytes, memory_threshold_bytes,
            low_memory, low_ram_device, output, plan_output,
        )
    }
}

/// Adaptive title creation. The same Rust-computed plan is passed directly to
/// process-owned GuestMemory creation. A rejected plan closes the transferred
/// descriptor and returns before NSP parsing or guest-memory construction.
pub unsafe fn peanuts_title_session_create_from_base_and_update_pfs0_owned_fds_with_memory_sample(
    owned_fd: i32,
    update_owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    total_memory_bytes: u64,
    available_memory_bytes: u64,
    memory_threshold_bytes: u64,
    low_memory: u32,
    low_ram_device: u32,
    output: *mut PeanutsTitleSessionCreateReport,
    plan_output: *mut PeanutsGuestMemoryBudgetReport,
) -> i32 {
    set_last_title_session_load_error(None);
    if owned_fd < 0 {
        if update_owned_fd >= 0 {
            unsafe { drop(File::from_raw_fd(update_owned_fd)); }
        }
        if let Some(output) = unsafe { output.as_mut() } {
            write_create_report(output, TITLE_SESSION_INVALID_FD);
        }
        if let Some(plan) = unsafe { plan_output.as_mut() } {
            *plan = PeanutsGuestMemoryBudgetReport {
                abi_version: TITLE_SESSION_ABI_VERSION,
                status: TITLE_SESSION_INVALID_FD,
                ..PeanutsGuestMemoryBudgetReport::default()
            };
        }
        return TITLE_SESSION_INVALID_FD;
    }

    if output.is_null() {
        unsafe { drop(File::from_raw_fd(owned_fd)); }
        if update_owned_fd >= 0 && update_owned_fd != owned_fd {
            unsafe { drop(File::from_raw_fd(update_owned_fd)); }
        }
        if let Some(plan) = unsafe { plan_output.as_mut() } {
            *plan = PeanutsGuestMemoryBudgetReport {
                abi_version: TITLE_SESSION_ABI_VERSION,
                status: TITLE_SESSION_INVALID_ARGUMENT,
                ..PeanutsGuestMemoryBudgetReport::default()
            };
        }
        return TITLE_SESSION_INVALID_ARGUMENT;
    }

    let mut plan = PeanutsGuestMemoryBudgetReport::default();
    let plan_status = unsafe {
        peanuts_guest_memory_budget_plan(
            total_memory_bytes,
            available_memory_bytes,
            memory_threshold_bytes,
            low_memory,
            low_ram_device,
            &mut plan,
        )
    };
    if let Some(plan_output) = unsafe { plan_output.as_mut() } {
        *plan_output = plan;
    }
    if plan_status != TITLE_SESSION_OK {
        set_last_title_session_load_error(Some(format!(
            "GUEST_MEMORY_PLAN_REJECTED: status={plan_status}; total={total_memory_bytes}; available={available_memory_bytes}; threshold={memory_threshold_bytes}; low_memory={low_memory}; low_ram_device={low_ram_device}"
        )));
        unsafe { drop(File::from_raw_fd(owned_fd)); }
        if update_owned_fd >= 0 && update_owned_fd != owned_fd {
            unsafe { drop(File::from_raw_fd(update_owned_fd)); }
        }
        unsafe { write_create_report(&mut *output, plan_status); }
        return plan_status;
    }

    // Keep the report's total unchanged, but pass only the CPU-side share
    // into GuestMemoryPools. The Adreno allocator receives the disjoint GPU
    // quarter from the same plan through the shell's GPU-budget update path.
    let (cpu_guest_memory_budget_bytes, _) =
        split_guest_memory_backing_budget(plan.guest_memory_budget_bytes);
    let status = unsafe {
        peanuts_title_session_create_from_base_and_update_pfs0_owned_fds(
            owned_fd,
            update_owned_fd,
            prod_keys,
            prod_keys_size,
            title_keys,
            title_keys_size,
            cpu_guest_memory_budget_bytes,
            output,
        )
    };
    if status == TITLE_SESSION_OK {
        if let Some(report) = unsafe { output.as_mut() } {
            report.guest_memory_budget_bytes = plan.guest_memory_budget_bytes;
        }
    }
    status
}

/// Backward-compatible single-NSP entry point.
///
/// # Safety
/// Same ownership and pointer requirements as the base/update entry point.
pub unsafe fn peanuts_title_session_create_from_pfs0_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    guest_memory_budget_bytes: u64,
    output: *mut PeanutsTitleSessionCreateReport,
) -> i32 {
    unsafe {
        peanuts_title_session_create_from_base_and_update_pfs0_owned_fds(
            owned_fd, -1, prod_keys, prod_keys_size, title_keys, title_keys_size,
            guest_memory_budget_bytes, output,
        )
    }
}

/// Load a base NSP and an optional separate update NSP and retain its process
/// runtime. Use -1 for no update, or TITLE_SESSION_UPDATE_SAME_AS_BASE_FD
/// when the selected NSP contains both the base Application and Patch.
///
/// # Safety
/// Both nonnegative descriptors are independently owned and transferred to
/// this function. They are closed on every return path. Key pointers must
/// reference their declared readable byte ranges and output must be writable.
pub unsafe fn peanuts_title_session_create_from_base_and_update_pfs0_owned_fds(
    owned_fd: i32,
    update_owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    guest_memory_budget_bytes: u64,
    output: *mut PeanutsTitleSessionCreateReport,
) -> i32 {
    set_last_title_session_load_error(None);
    if owned_fd < 0 {
        if update_owned_fd >= 0 {
            unsafe { drop(File::from_raw_fd(update_owned_fd)); }
        }
        if let Some(output) = unsafe { output.as_mut() } {
            write_create_report(output, TITLE_SESSION_INVALID_FD);
        }
        return TITLE_SESSION_INVALID_FD;
    }
    let file = unsafe { File::from_raw_fd(owned_fd) };
    if update_owned_fd < TITLE_SESSION_UPDATE_SAME_AS_BASE_FD || update_owned_fd == owned_fd {
        drop(file);
        if update_owned_fd >= 0 && update_owned_fd != owned_fd {
            unsafe { drop(File::from_raw_fd(update_owned_fd)); }
        }
        set_last_title_session_load_error(Some("UPDATE_PACKAGE_DESCRIPTOR_INVALID".to_owned()));
        if let Some(output) = unsafe { output.as_mut() } {
            write_create_report(output, TITLE_SESSION_INVALID_ARGUMENT);
        }
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let update_same_as_base = update_owned_fd == TITLE_SESSION_UPDATE_SAME_AS_BASE_FD;
    let update_file = if update_owned_fd >= 0 {
        Some(unsafe { File::from_raw_fd(update_owned_fd) })
    } else {
        None
    };
    let Some(output_ref) = (unsafe { output.as_mut() }) else {
        drop(file);
        drop(update_file);
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    write_create_report(output_ref, TITLE_SESSION_INVALID_ARGUMENT);

    if prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
    {
        set_last_title_session_load_error(Some(format!(
            "KEY_INPUT_VALIDATION_FAILED: prod_keys_bytes={prod_keys_size}; title_keys_bytes={title_keys_size}"
        )));
        output_ref.status = TITLE_SESSION_INVALID_KEYS;
        return TITLE_SESSION_INVALID_KEYS;
    }

    // Reserve the single title slot before doing expensive authentication or
    // mapping. Concurrent starts cannot temporarily build multiple large
    // address spaces and then reject one only after allocation.
    let _creation_reservation = match SessionCreationReservation::try_acquire() {
        Ok(reservation) => reservation,
        Err(status) => {
            let detail_kind = if status == TITLE_SESSION_ALREADY_ACTIVE {
                "TITLE_SESSION_ALREADY_ACTIVE_OR_CREATION_IN_PROGRESS"
            } else {
                "SESSION_CREATION_RESERVATION_FAILED"
            };
            set_last_title_session_load_error(Some(format!(
                "{detail_kind}: status={status}"
            )));
            output_ref.status = status;
            return status;
        }
    };

    // Reject an already-active runtime before opening/parsing another package.
    // The creation reservation prevents a competing creator from inserting a
    // new session between this check and the final registry insertion.
    let has_active_session = match registry().lock() {
        Ok(sessions) => !sessions.is_empty(),
        Err(_) => {
            set_last_title_session_load_error(Some(
                "TITLE_SESSION_REGISTRY_POISONED_BEFORE_LOAD".to_owned(),
            ));
            output_ref.status = TITLE_SESSION_REGISTRY_POISONED;
            return TITLE_SESSION_REGISTRY_POISONED;
        }
    };
    if has_active_session {
        set_last_title_session_load_error(Some(
            "TITLE_SESSION_ALREADY_ACTIVE; STOP IT BEFORE LOADING ANOTHER".to_owned(),
        ));
        output_ref.status = TITLE_SESSION_ALREADY_ACTIVE;
        return TITLE_SESSION_ALREADY_ACTIVE;
    }

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };

    let source = match FileSource::from_file(file) {
        Ok(source) => source,
        Err(error) => {
            set_last_title_session_load_error(Some(format!(
                "BASE_PACKAGE_SOURCE_OPEN_FAILED: {error:?}"
            )));
            output_ref.status = TITLE_SESSION_SOURCE_OPEN_FAILED;
            return TITLE_SESSION_SOURCE_OPEN_FAILED;
        }
    };
    let update_source = match update_file {
        Some(file) => match FileSource::from_file(file) {
            Ok(source) => Some(source),
            Err(error) => {
                set_last_title_session_load_error(Some(format!(
                    "UPDATE_PACKAGE_SOURCE_OPEN_FAILED: {error:?}"
                )));
                output_ref.status = TITLE_SESSION_SOURCE_OPEN_FAILED;
                return TITLE_SESSION_SOURCE_OPEN_FAILED;
            }
        },
        None => None,
    };

    let memory_budget = if guest_memory_budget_bytes == 0 {
        DEFAULT_GUEST_MEMORY_BUDGET_BYTES
    } else {
        guest_memory_budget_bytes
    };
    if memory_budget == 0 || memory_budget > MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES {
        set_last_title_session_load_error(Some(format!(
            "GUEST_MEMORY_BUDGET_INVALID: {memory_budget}"
        )));
        output_ref.status = TITLE_SESSION_INVALID_ARGUMENT;
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let config = AuthenticatedTitleRuntimeConfig {
        guest_memory_budget_bytes: memory_budget,
        ..AuthenticatedTitleRuntimeConfig::default()
    };

    let update_source_ref: Option<&dyn crate::package::ReadAt> = if update_same_as_base {
        Some(&source)
    } else {
        update_source.as_ref().map(|source| source as &dyn crate::package::ReadAt)
    };
    let runtime = match AuthenticatedTitleRuntime::load_from_base_and_update_pfs0_sources(
        &source,
        update_source_ref,
        prod_key_bytes,
        title_key_bytes,
        config,
    ) {
        Ok(runtime) => runtime,
        Err(error) => {
            let status = runtime_error_status(&error);
            let detail = match &error {
                AuthenticatedTitleRuntimeError::MetadataNcaDiscovery(discovery) => {
                    discovery.diagnostic_summary()
                }
                AuthenticatedTitleRuntimeError::PatchMetadataDiscovery(discovery) => {
                    format!("PATCH_METADATA_DISCOVERY:{discovery:?}")
                }
                other => format!("{other:?}"),
            };
            set_last_title_session_load_error(Some(format!(
                "AUTHENTICATED_RUNTIME_LOAD_FAILED: {detail}"
            )));
            output_ref.status = status;
            return status;
        }
    };

    let entropy = match OsSecureEntropy::open() {
        Ok(entropy) => entropy,
        Err(_) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            set_last_title_session_load_error(Some(
                "TITLE_SESSION_SECURE_ENTROPY_UNAVAILABLE".to_owned(),
            ));
            output_ref.status = TITLE_SESSION_ENTROPY_UNAVAILABLE;
            return TITLE_SESSION_ENTROPY_UNAVAILABLE;
        }
    };

    let handle = match next_session_handle() {
        Some(handle) => handle,
        None => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            set_last_title_session_load_error(Some(
                "TITLE_SESSION_HANDLE_SPACE_EXHAUSTED".to_owned(),
            ));
            output_ref.status = TITLE_SESSION_HANDLE_EXHAUSTED;
            return TITLE_SESSION_HANDLE_EXHAUSTED;
        }
    };

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            set_last_title_session_load_error(Some(
                "TITLE_SESSION_REGISTRY_POISONED_DURING_PUBLISH".to_owned(),
            ));
            output_ref.status = TITLE_SESSION_REGISTRY_POISONED;
            return TITLE_SESSION_REGISTRY_POISONED;
        }
    };
    if sessions.len() >= MAXIMUM_ACTIVE_TITLE_SESSIONS {
        drop(sessions);
        let mut runtime = runtime;
        let _ = runtime.stop_and_release();
        output_ref.status = TITLE_SESSION_ALREADY_ACTIVE;
        return TITLE_SESSION_ALREADY_ACTIVE;
    }
    if sessions.contains_key(&handle) {
        drop(sessions);
        let mut runtime = runtime;
        let _ = runtime.stop_and_release();
        output_ref.status = TITLE_SESSION_HANDLE_EXHAUSTED;
        return TITLE_SESSION_HANDLE_EXHAUSTED;
    }
    // HashMap::insert may otherwise allocate infallibly at the final publish
    // step, after the complete title has already consumed guest memory. Admit
    // the single registry entry explicitly so OOM follows the normal rollback
    // path and releases all runtime/pool leases.
    if sessions.try_reserve(1).is_err() {
        drop(sessions);
        let mut runtime = runtime;
        let _ = runtime.stop_and_release();
        set_last_title_session_load_error(Some(
            "TITLE_SESSION_REGISTRY_ALLOCATION_FAILED".to_owned(),
        ));
        output_ref.status = TITLE_SESSION_LOAD_FAILED;
        return TITLE_SESSION_LOAD_FAILED;
    }

    let mut input_state = match hid_input_state().lock() {
        Ok(state) => state,
        Err(_) => {
            drop(sessions);
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            output_ref.status = TITLE_SESSION_REGISTRY_POISONED;
            return TITLE_SESSION_REGISTRY_POISONED;
        }
    };
    *input_state = HidInputState::default();

    let program_id = runtime.program_id();
    let entry_point = runtime.entry_point();
    let create_flags = if runtime.ticket_key_candidate_used() {
        TITLE_SESSION_CREATE_FLAG_TICKET_KEY_CANDIDATE_USED
    } else {
        0
    };
    sessions.insert(
        handle,
        ActiveTitleSession {
            runtime,
            entropy,
            slices_completed: 0,
        },
    );
    HID_INPUT_SESSION_HANDLE.store(handle, Ordering::Release);
    drop(input_state);

    *output_ref = PeanutsTitleSessionCreateReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_OK,
        session_handle: handle,
        program_id,
        entry_point,
        guest_memory_budget_bytes: memory_budget,
        flags: create_flags,
        reserved: 0,
    };
    TITLE_SESSION_OK
}

/// Execute one bounded CPU slice for a live title session.
///
/// # Safety
/// output must point to one writable step report structure.
pub unsafe fn peanuts_title_session_run_slice(
    session_handle: u64,
    instruction_budget: u64,
    output: *mut PeanutsTitleSessionStepReport,
) -> i32 {
    let Some(output_ref) = (unsafe { output.as_mut() }) else {
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    *output_ref = PeanutsTitleSessionStepReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_INVALID_ARGUMENT,
        ..PeanutsTitleSessionStepReport::default()
    };

    if session_handle == 0 {
        output_ref.status = TITLE_SESSION_NOT_FOUND;
        return TITLE_SESSION_NOT_FOUND;
    }
    if !is_valid_instruction_budget(instruction_budget) {
        output_ref.status = TITLE_SESSION_INVALID_BUDGET;
        return TITLE_SESSION_INVALID_BUDGET;
    }

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => {
            output_ref.status = TITLE_SESSION_REGISTRY_POISONED;
            return TITLE_SESSION_REGISTRY_POISONED;
        }
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        output_ref.status = TITLE_SESSION_NOT_FOUND;
        return TITLE_SESSION_NOT_FOUND;
    };

    let input_snapshot = {
        let mut input_state = match lock_hid_input_for_session(session_handle) {
            Ok(state) => state,
            Err(status) => {
                output_ref.status = status;
                return status;
            }
        };
        let snapshot = input_state.snapshot();
        input_state.retire_touch_end_states();
        snapshot
    };

    let step = match session.runtime.run_next_slice_with_hid_input(
        instruction_budget,
        &mut session.entropy,
        &input_snapshot,
    ) {
        Ok(step) => step,
        Err(error) => {
            let status = runtime_error_status(&error);
            output_ref.status = status;
            return status;
        }
    };
    session.slices_completed = session.slices_completed.saturating_add(1);
    let state = match session.runtime.process_state() {
        Ok(state) => state,
        Err(error) => {
            let status = runtime_error_status(&error);
            output_ref.status = status;
            return status;
        }
    };

    *output_ref = PeanutsTitleSessionStepReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_OK,
        process_state: process_state_code(state),
        disposition: disposition_code(step.disposition),
        thread_id: step.thread_id,
        program_id: session.runtime.program_id(),
        entry_point: session.runtime.entry_point(),
        slices_completed: session.slices_completed,
        requeued: u32::from(step.requeued),
        reserved: 0,
    };
    TITLE_SESSION_OK
}

/// Query state without advancing the guest CPU.
///
/// # Safety
/// output must point to one writable step report structure.
pub unsafe fn peanuts_title_session_query(
    session_handle: u64,
    output: *mut PeanutsTitleSessionStepReport,
) -> i32 {
    let Some(output_ref) = (unsafe { output.as_mut() }) else {
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    *output_ref = PeanutsTitleSessionStepReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_INVALID_ARGUMENT,
        ..PeanutsTitleSessionStepReport::default()
    };

    if session_handle == 0 {
        output_ref.status = TITLE_SESSION_NOT_FOUND;
        return TITLE_SESSION_NOT_FOUND;
    }

    let sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => {
            output_ref.status = TITLE_SESSION_REGISTRY_POISONED;
            return TITLE_SESSION_REGISTRY_POISONED;
        }
    };
    let Some(session) = sessions.get(&session_handle) else {
        output_ref.status = TITLE_SESSION_NOT_FOUND;
        return TITLE_SESSION_NOT_FOUND;
    };
    let state = match session.runtime.process_state() {
        Ok(state) => state,
        Err(error) => {
            let status = runtime_error_status(&error);
            output_ref.status = status;
            return status;
        }
    };

    *output_ref = PeanutsTitleSessionStepReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_OK,
        process_state: process_state_code(state),
        disposition: disposition_code(GuestSchedulerDisposition::Idle),
        thread_id: 0,
        program_id: session.runtime.program_id(),
        entry_point: session.runtime.entry_point(),
        slices_completed: session.slices_completed,
        requeued: 0,
        reserved: 0,
    };
    TITLE_SESSION_OK
}

/// Copy a bounded, readable range from the live title guest address space.
/// The output bytes and region revision are captured under the same session lock.
///
/// # Safety
/// output must reference output_size writable bytes and out_revision one
/// writable u64 for the duration of this call.
pub unsafe fn peanuts_title_session_read_guest_memory(
    session_handle: u64,
    guest_address: u64,
    output: *mut u8,
    output_size: usize,
    out_revision: *mut u64,
) -> i32 {
    if out_revision.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { out_revision.write(0) };
    if output.is_null() || output_size == 0
        || output_size > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
        || output_size > isize::MAX as usize
    {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let output = unsafe { core::slice::from_raw_parts_mut(output, output_size) };
    match copy_guest_memory_with_revision(session_handle, guest_address, output) {
        Ok(revision) => {
            unsafe { out_revision.write(revision) };
            TITLE_SESSION_OK
        }
        Err(status) => {
            output.fill(0);
            status
        }
    }
}

/// Query a guest-memory region revision without copying its bytes.
///
/// # Safety
/// out_revision must point to one writable u64.
pub unsafe fn peanuts_title_session_guest_memory_revision(
    session_handle: u64,
    guest_address: u64,
    length: usize,
    out_revision: *mut u64,
) -> i32 {
    if out_revision.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { out_revision.write(0) };
    match guest_memory_revision(session_handle, guest_address, length) {
        Ok(revision) => {
            unsafe { out_revision.write(revision) };
            TITLE_SESSION_OK
        }
        Err(status) => status,
    }
}

/// Add a per-title GPU virtual-address region.
pub unsafe fn peanuts_title_session_add_gpu_va_region(
    session_handle: u64,
    base: u64,
    page_size: u32,
    page_count: u64,
) -> i32 {
    match add_guest_gpu_va_region(session_handle, base, page_size, page_count) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

/// Reserve GPU VA in one title's own address space. output_gpu_va is cleared
/// before validation and is populated only when the reservation succeeds.
pub unsafe fn peanuts_title_session_reserve_gpu_va(
    session_handle: u64,
    pages: u64,
    page_size: u32,
    alignment: u64,
    output_gpu_va: *mut u64,
) -> i32 {
    if output_gpu_va.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { output_gpu_va.write(0) };
    match reserve_guest_gpu_va(session_handle, pages, page_size, alignment) {
        Ok(gpu_va) => {
            unsafe { output_gpu_va.write(gpu_va) };
            TITLE_SESSION_OK
        }
        Err(status) => status,
    }
}

pub unsafe fn peanuts_title_session_free_gpu_va(
    session_handle: u64,
    gpu_va: u64,
    pages: u64,
    page_size: u32,
) -> i32 {
    match free_guest_gpu_va(session_handle, gpu_va, pages, page_size) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

/// Register one readable process GuestMemory range as a generation-safe GPU
/// memory object. Write-only guest GPU sources are intentionally rejected by
/// this first readback/vertex-index mapping implementation.
pub unsafe fn peanuts_title_session_register_gpu_memory(
    session_handle: u64,
    memory_handle: u32,
    guest_cpu_base: u64,
    byte_len: u64,
    access: u8,
    output_identity: *mut PeanutsTitleGpuMemoryObjectIdentity,
) -> i32 {
    if output_identity.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { output_identity.write(PeanutsTitleGpuMemoryObjectIdentity::default()) };
    match register_title_guest_gpu_memory(
        session_handle, memory_handle, guest_cpu_base, byte_len, access,
    ) {
        Ok(identity) => {
            unsafe {
                output_identity.write(PeanutsTitleGpuMemoryObjectIdentity {
                    memory_handle: identity.memory_handle,
                    reserved: 0,
                    generation: identity.generation,
                });
            }
            TITLE_SESSION_OK
        }
        Err(status) => status,
    }
}

pub unsafe fn peanuts_title_session_map_gpu_buffer(
    session_handle: u64,
    memory_handle: u32,
    generation: u64,
    buffer_offset: u64,
    mapping_size: u64,
    gpu_va: u64,
) -> i32 {
    map_title_guest_gpu_buffer(
        session_handle,
        GuestGpuMemoryObjectIdentity { memory_handle, generation },
        buffer_offset,
        mapping_size,
        gpu_va,
    ).map_or_else(|status| status, |_| TITLE_SESSION_OK)
}

pub unsafe fn peanuts_title_session_unmap_gpu_buffer(
    session_handle: u64,
    gpu_va: u64,
) -> i32 {
    unmap_title_guest_gpu_buffer(session_handle, gpu_va)
        .map_or_else(|status| status, |_| TITLE_SESSION_OK)
}

pub unsafe fn peanuts_title_session_unregister_gpu_memory(
    session_handle: u64,
    memory_handle: u32,
    generation: u64,
) -> i32 {
    unregister_title_guest_gpu_memory(
        session_handle,
        GuestGpuMemoryObjectIdentity { memory_handle, generation },
    ).map_or_else(|status| status, |_| TITLE_SESSION_OK)
}

/// Copy a validated guest GPU-VA range into caller memory, returning the
/// captured GuestMemory revision. Outputs are zeroed on any error.
///
/// # Safety
/// output must reference output_size writable bytes and out_revision one
/// writable u64 for the duration of the call.
pub unsafe fn peanuts_title_session_read_guest_gpu_memory(
    session_handle: u64,
    guest_gpu_va: u64,
    output: *mut u8,
    output_size: usize,
    out_revision: *mut u64,
) -> i32 {
    if output.is_null() || out_revision.is_null() || output_size == 0
        || output_size > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
        || output_size > isize::MAX as usize
    {
        if !out_revision.is_null() {
            unsafe { out_revision.write(0) };
        }
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { out_revision.write(0) };
    let output = unsafe { core::slice::from_raw_parts_mut(output, output_size) };
    match copy_guest_gpu_memory_with_revision(session_handle, guest_gpu_va, output) {
        Ok(revision) if revision != 0 => {
            unsafe { out_revision.write(revision) };
            TITLE_SESSION_OK
        }
        Ok(_) => {
            output.fill(0);
            TITLE_SESSION_RUNTIME_FAILED
        }
        Err(status) => {
            output.fill(0);
            status
        }
    }
}

/// Query the exact guest allocation identity and current content revision
/// behind one mapped GPU-VA range without copying its bytes.
///
/// # Safety
/// output_identity must reference one writable PeanutsTitleGuestGpuBufferIdentity.
pub unsafe fn peanuts_title_session_guest_gpu_buffer_identity(
    session_handle: u64,
    guest_gpu_va: u64,
    length: usize,
    output_identity: *mut PeanutsTitleGuestGpuBufferIdentity,
) -> i32 {
    if output_identity.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { output_identity.write(PeanutsTitleGuestGpuBufferIdentity::default()) };
    match title_guest_gpu_memory_identity_and_revision(session_handle, guest_gpu_va, length) {
        Ok((identity, revision)) if revision != 0 => {
            unsafe {
                output_identity.write(PeanutsTitleGuestGpuBufferIdentity {
                    memory_handle: identity.memory_handle,
                    reserved: 0,
                    allocation_generation: identity.allocation_generation,
                    allocation_offset: identity.allocation_offset,
                    content_revision: revision,
                });
            }
            TITLE_SESSION_OK
        }
        Ok(_) => TITLE_SESSION_RUNTIME_FAILED,
        Err(status) => status,
    }
}

/// Read bytes only while the title still resolves the GPU VA to the exact
/// allocation generation and offset previously returned by the identity query.
///
/// # Safety
/// output must reference output_size writable bytes and out_revision one writable u64.
pub unsafe fn peanuts_title_session_read_guest_gpu_memory_with_identity(
    session_handle: u64,
    guest_gpu_va: u64,
    expected_memory_handle: u32,
    expected_allocation_generation: u64,
    expected_allocation_offset: u64,
    output: *mut u8,
    output_size: usize,
    out_revision: *mut u64,
) -> i32 {
    if output.is_null() || out_revision.is_null() || output_size == 0
        || output_size > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES
        || output_size > isize::MAX as usize
        || expected_memory_handle == 0
        || expected_allocation_generation == 0
    {
        if !out_revision.is_null() {
            unsafe { out_revision.write(0) };
        }
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { out_revision.write(0) };
    let output = unsafe { core::slice::from_raw_parts_mut(output, output_size) };
    let expected = GuestGpuBufferIdentity {
        memory_handle: expected_memory_handle,
        allocation_generation: expected_allocation_generation,
        allocation_offset: expected_allocation_offset,
    };
    match copy_guest_gpu_memory_with_expected_identity(
        session_handle, guest_gpu_va, expected, output,
    ) {
        Ok(revision) if revision != 0 => {
            unsafe { out_revision.write(revision) };
            TITLE_SESSION_OK
        }
        Ok(_) => {
            output.fill(0);
            TITLE_SESSION_RUNTIME_FAILED
        }
        Err(status) => {
            output.fill(0);
            status
        }
    }
}

/// Query content revision for a mapped guest GPU VA range without copying.
///
/// # Safety
/// out_revision must point to one writable u64.
pub unsafe fn peanuts_title_session_guest_gpu_memory_revision(
    session_handle: u64,
    guest_gpu_va: u64,
    length: usize,
    out_revision: *mut u64,
) -> i32 {
    if out_revision.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { out_revision.write(0) };
    match title_guest_gpu_memory_revision(session_handle, guest_gpu_va, length) {
        Ok(revision) => {
            unsafe { out_revision.write(revision) };
            TITLE_SESSION_OK
        }
        Err(status) => status,
    }
}

/// Open one process-owned nvdrv device: 0=/dev/nvmap, 1=/dev/nvhost-as-gpu,
/// 2=/dev/nvhost-gpu, 3=/dev/nvhost-ctrl. One active AS fd is supported until
/// GPU VA state is partitioned by AS identity.
pub unsafe fn peanuts_title_session_nvdrv_open(
    session_handle: u64,
    device_kind: u32,
    output_fd: *mut u32,
) -> i32 {
    if output_fd.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe { output_fd.write(0) };
    match nvdrv_open_title_device(session_handle, device_kind) {
        Ok(fd) => {
            unsafe { output_fd.write(fd) };
            TITLE_SESSION_OK
        }
        Err(status) => status,
    }
}

/// Execute one bounded nvdrv ioctl. Result code and output length are returned
/// separately from the session ABI status. Supported ioctl payloads are <=64 B.
///
/// # Safety
/// input/output must reference the declared byte lengths, and output_length and
/// nv_result must each point to writable values.
pub unsafe fn peanuts_title_session_nvdrv_ioctl(
    session_handle: u64,
    fd: u32,
    command: u32,
    input: *const u8,
    input_length: usize,
    output: *mut u8,
    output_capacity: usize,
    output_length: *mut usize,
    nv_result: *mut u32,
) -> i32 {
    if output_length.is_null() || nv_result.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe {
        output_length.write(0);
        nv_result.write(0);
    }
    if input.is_null() || output.is_null()
        || input_length == 0
        || input_length > 64
        || input_length > isize::MAX as usize
        || output_capacity < input_length
        || output_capacity > isize::MAX as usize
    {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let input = unsafe { core::slice::from_raw_parts(input, input_length) };
    let reply = match nvdrv_title_ioctl(session_handle, fd, command, input) {
        Ok(reply) => reply,
        Err(status) => return status,
    };
    if reply.output.len() > output_capacity || reply.output.len() > 64 {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    if !reply.output.is_empty() {
        unsafe {
            core::ptr::copy_nonoverlapping(reply.output.as_ptr(), output, reply.output.len());
        }
    }
    unsafe {
        output_length.write(reply.output.len());
        nv_result.write(reply.result as u32);
    }
    TITLE_SESSION_OK
}

/// Execute one bounded Switch Ioctl2 request. The fixed ioctl header and
/// inline GPFIFO entries are supplied in separate buffers, matching libnx's
/// Ioctl2 transport. The result code is separate from the session ABI status.
///
/// # Safety
/// All pointers must reference their declared readable/writable lengths. The
/// output buffer must not overlap either input buffer; output_length and
/// nv_result must point to writable values.
pub unsafe fn peanuts_title_session_nvdrv_ioctl2(
    session_handle: u64,
    fd: u32,
    command: u32,
    input: *const u8,
    input_length: usize,
    inline_input: *const u8,
    inline_input_length: usize,
    output: *mut u8,
    output_capacity: usize,
    output_length: *mut usize,
    nv_result: *mut u32,
) -> i32 {
    if output_length.is_null() || nv_result.is_null() {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe {
        output_length.write(0);
        nv_result.write(0);
    }
    if input.is_null() || output.is_null()
        || input_length != 24
        || inline_input.is_null()
        || inline_input_length == 0
        || inline_input_length > MAX_NVHOST_GPFIFO_INLINE_BYTES
        || inline_input_length > isize::MAX as usize
        || output_capacity < input_length
        || output_capacity > isize::MAX as usize
    {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let input = unsafe { core::slice::from_raw_parts(input, input_length) };
    let inline_input = unsafe { core::slice::from_raw_parts(inline_input, inline_input_length) };
    let reply = match nvdrv_title_ioctl2(
        session_handle, fd, command, input, inline_input,
    ) {
        Ok(reply) => reply,
        Err(status) => return status,
    };
    if reply.output.len() > output_capacity || reply.output.len() > 24 {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    if !reply.output.is_empty() {
        unsafe {
            core::ptr::copy_nonoverlapping(reply.output.as_ptr(), output, reply.output.len());
        }
    }
    unsafe {
        output_length.write(reply.output.len());
        nv_result.write(reply.result as u32);
    }
    TITLE_SESSION_OK
}

pub unsafe fn peanuts_title_session_nvdrv_close(
    session_handle: u64,
    fd: u32,
) -> i32 {
    match nvdrv_close_title_device(session_handle, fd) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

/// Stop and release the session, including guest process memory and all
/// thread/TLS/scheduler resources. The handle is invalidated only on success.
pub unsafe fn peanuts_title_session_stop_and_release(
    session_handle: u64,
) -> i32 {
    if session_handle == 0 {
        return TITLE_SESSION_NOT_FOUND;
    }

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        return TITLE_SESSION_NOT_FOUND;
    };
    match session.runtime.stop_and_release() {
        Ok(()) => {
            sessions.remove(&session_handle);
            if HID_INPUT_SESSION_HANDLE
                .compare_exchange(session_handle, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                if let Ok(mut input_state) = hid_input_state().lock() {
                    *input_state = HidInputState::default();
                }
            }
            TITLE_SESSION_OK
        }
        Err(error) => runtime_error_status(&error),
    }
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<usize>() == 8
        && core::mem::size_of::<PeanutsTitleSessionCreateReport>() == 48
        && core::mem::size_of::<PeanutsTitleSessionStepReport>() == 56
        && MAXIMUM_TITLE_INSTRUCTION_BUDGET_PER_SLICE == 1_000_000
        && MAXIMUM_ACTIVE_TITLE_SESSIONS == 1
        && MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES == 4 * 1024 * 1024 * 1024
        && core::mem::size_of::<PeanutsGuestMemoryBudgetReport>() == 64
        && core::mem::size_of::<PeanutsTitleSessionMemoryPressureReport>() == 56
        && core::mem::offset_of!(PeanutsTitleSessionMemoryPressureReport, applied_budget_bytes) == 40
        && crate::guest_memory_budget::abi_self_check()
        && MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES == 64 * 1024 * 1024
        && core::mem::size_of::<PeanutsTitleGpuMemoryObjectIdentity>() == 16
        && core::mem::offset_of!(PeanutsTitleGpuMemoryObjectIdentity, generation) == 8
        && core::mem::size_of::<PeanutsTitleGuestGpuBufferIdentity>() == 32
        && core::mem::offset_of!(PeanutsTitleGuestGpuBufferIdentity, allocation_generation) == 8
        && core::mem::offset_of!(PeanutsTitleGuestGpuBufferIdentity, allocation_offset) == 16
        && core::mem::offset_of!(PeanutsTitleGuestGpuBufferIdentity, content_revision) == 24
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        os::fd::IntoRawFd,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);
    static SESSION_REGISTRY_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn temporary_package_path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "peanuts-title-session-{}-{}.nsp",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn create_temporary_file(bytes: &[u8]) -> (std::path::PathBuf, i32) {
        let path = temporary_package_path();
        let mut file = File::create(&path).unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        drop(file);
        let fd = File::open(&path).unwrap().into_raw_fd();
        (path, fd)
    }

    #[test]
    fn session_report_abis_are_stable() {
        assert!(abi_self_check());
    }

    #[test]
    fn title_load_error_diagnostics_are_isolated_per_thread() {
        set_last_title_session_load_error(Some("first-worker-error".to_owned()));

        let other_thread = std::thread::spawn(|| {
            assert_eq!(take_last_title_session_load_error(), None);
            set_last_title_session_load_error(Some("second-worker-error".to_owned()));
            assert_eq!(
                take_last_title_session_load_error().as_deref(),
                Some("second-worker-error"),
            );
        });
        other_thread.join().unwrap();

        assert_eq!(
            take_last_title_session_load_error().as_deref(),
            Some("first-worker-error"),
        );
    }

    #[test]
    fn opaque_handle_allocator_is_monotonic_and_nonzero() {
        let first = next_session_handle().unwrap();
        let second = next_session_handle().unwrap();
        assert_ne!(first, 0);
        assert!(second > first);
    }

    #[test]
    fn creation_reservation_prevents_parallel_large_address_space_allocations() {
        let _guard = SESSION_REGISTRY_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let first = SessionCreationReservation::try_acquire().unwrap();
        assert_eq!(
            SessionCreationReservation::try_acquire().err(),
            Some(TITLE_SESSION_ALREADY_ACTIVE)
        );
        drop(first);
        assert!(SessionCreationReservation::try_acquire().is_ok());
    }

    #[test]
    fn active_title_registry_snapshot_reads_real_pooled_runtime_and_clears_on_release() {
        let _guard = SESSION_REGISTRY_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(registry().lock().unwrap().is_empty());

        let runtime = crate::authenticated_title_runtime::tests::
            initialized_runtime_with_memory_pools();
        let entropy = OsSecureEntropy::open().unwrap();
        let handle = next_session_handle().unwrap();
        {
            let mut sessions = registry().lock().unwrap();
            sessions.insert(handle, ActiveTitleSession {
                runtime,
                entropy,
                slices_completed: 0,
            });
        }
        *hid_input_state().lock().unwrap() = HidInputState::default();
        HID_INPUT_SESSION_HANDLE.store(handle, Ordering::Release);

        let (snapshot, plan) = title_memory_pool_snapshot(handle).unwrap();
        assert!(snapshot.application_gameplay_used_bytes >= crate::guest_memory::PAGE_SIZE as u64);
        assert_eq!(snapshot.backing_budget_limit_bytes, plan.host_constrained_budget_bytes);
        assert!(snapshot.total_used_bytes <= snapshot.backing_budget_limit_bytes);
        assert_eq!(active_title_session_handle(), Some(handle));

        // Exercise the same public stepping API used by the Android CPU worker.
        // The fixture begins with a NOP and then exits through SVC #EXIT_PROCESS.
        let mut first_step = PeanutsTitleSessionStepReport::default();
        assert_eq!(
            unsafe { peanuts_title_session_run_slice(handle, 1, &mut first_step) },
            TITLE_SESSION_OK,
        );
        assert_eq!(first_step.status, TITLE_SESSION_OK);
        assert_eq!(first_step.slices_completed, 1);
        assert_eq!(
            first_step.process_state,
            u32::from(GuestProcessState::Ready as u8),
        );

        let mut exit_step = PeanutsTitleSessionStepReport::default();
        assert_eq!(
            unsafe { peanuts_title_session_run_slice(handle, 1, &mut exit_step) },
            TITLE_SESSION_OK,
        );
        assert_eq!(exit_step.slices_completed, 2);
        assert_eq!(
            exit_step.process_state,
            u32::from(GuestProcessState::Stopped as u8),
        );

        let (second_path, second_fd) = create_temporary_file(b"not a package");
        let keys = [b'k'];
        let mut second_report = PeanutsTitleSessionCreateReport::default();
        let second_status = unsafe {
            peanuts_title_session_create_from_pfs0_owned_fd(
                second_fd,
                keys.as_ptr(),
                keys.len(),
                core::ptr::null(),
                0,
                0,
                &mut second_report,
            )
        };
        assert_eq!(second_status, TITLE_SESSION_ALREADY_ACTIVE);
        assert_eq!(second_report.status, TITLE_SESSION_ALREADY_ACTIVE);
        assert!(take_last_title_session_load_error()
            .is_some_and(|detail| detail.contains("TITLE_SESSION_ALREADY_ACTIVE")));
        std::fs::remove_file(second_path).unwrap();

        assert_eq!(unsafe { peanuts_title_session_stop_and_release(handle) }, TITLE_SESSION_OK);
        assert_eq!(active_title_session_handle(), None);
        assert_eq!(title_memory_pool_snapshot(handle), Err(TITLE_SESSION_NOT_FOUND));
    }

    #[test]
    fn guest_memory_budget_has_a_device_safe_hard_ceiling() {
        assert_eq!(MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES, 4 * 1024 * 1024 * 1024);
        assert!(DEFAULT_GUEST_MEMORY_BUDGET_BYTES <= MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES);
    }

    #[test]
    fn title_launch_assigns_disjoint_cpu_gpu_shares_before_pool_planning() {
        let plan = calculate_guest_memory_budget(GuestMemoryBudgetSample {
            total_memory_bytes: 8 * 1024 * 1024 * 1024,
            available_memory_bytes: 7 * 1024 * 1024 * 1024,
            memory_threshold_bytes: 512 * 1024 * 1024,
            low_memory: false,
            low_ram_device: false,
        });
        assert_eq!(plan.status, TITLE_SESSION_OK);
        assert_eq!(plan.guest_memory_budget_bytes, 4 * 1024 * 1024 * 1024);

        let (cpu_budget, gpu_budget) = split_guest_memory_backing_budget(
            plan.guest_memory_budget_bytes,
        );
        assert_eq!(cpu_budget, 3 * 1024 * 1024 * 1024);
        assert_eq!(gpu_budget, 1024 * 1024 * 1024);

        let pools = crate::guest_memory_pools::GuestMemoryPoolPlan::calculate(
            cpu_budget,
            crate::guest_memory_pools::APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let cpu_pool_ceiling = pools.application_gameplay_bytes
            + pools.application_emergency_borrow_bytes
            + pools.applet_gameplay_bytes
            + pools.system_core_bytes
            + pools.system_mod_asset_heap_bytes;
        assert_eq!(cpu_pool_ceiling, cpu_budget);
        assert_eq!(cpu_pool_ceiling + gpu_budget, plan.guest_memory_budget_bytes);
    }

    #[test]
    fn adaptive_title_create_rejects_android_low_memory_before_package_parsing() {
        let (path, fd) = create_temporary_file(b"not a package");
        let keys = [b'k'];
        let mut report = PeanutsTitleSessionCreateReport::default();
        let mut plan = PeanutsGuestMemoryBudgetReport::default();
        let status = unsafe {
            peanuts_title_session_create_from_pfs0_owned_fd_with_memory_sample(
                fd,
                keys.as_ptr(),
                keys.len(),
                core::ptr::null(),
                0,
                8 * 1024 * 1024 * 1024,
                6 * 1024 * 1024 * 1024,
                512 * 1024 * 1024,
                1,
                0,
                &mut report,
                &mut plan,
            )
        };
        assert_eq!(status, TITLE_SESSION_INSUFFICIENT_MEMORY);
        assert_eq!(report.status, TITLE_SESSION_INSUFFICIENT_MEMORY);
        assert_eq!(plan.status, TITLE_SESSION_INSUFFICIENT_MEMORY);
        assert_eq!(plan.guest_memory_budget_bytes, 0);
        assert_ne!(plan.flags & crate::guest_memory_budget::MEMORY_PLAN_FLAG_LOW_MEMORY, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn guest_memory_snapshot_helper_rejects_missing_handles_and_oversized_ranges() {
        let mut output = [0u8; 4];
        assert_eq!(
            copy_guest_memory_with_revision(0, 0x1000, &mut output),
            Err(TITLE_SESSION_INVALID_ARGUMENT)
        );
        assert_eq!(
            copy_guest_memory_with_revision(u64::MAX, 0x1000, &mut output),
            Err(TITLE_SESSION_NOT_FOUND)
        );
        assert_eq!(
            guest_memory_revision(u64::MAX, 0x1000, 0),
            Err(TITLE_SESSION_INVALID_ARGUMENT)
        );
        assert_eq!(
            guest_memory_revision(u64::MAX, 0x1000, MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES + 1),
            Err(TITLE_SESSION_INVALID_ARGUMENT)
        );
    }

    #[test]
    fn instruction_slice_budget_is_nonzero_and_hard_bounded() {
        assert!(!is_valid_instruction_budget(0));
        assert!(is_valid_instruction_budget(1));
        assert!(is_valid_instruction_budget(100_000));
        assert!(is_valid_instruction_budget(MAXIMUM_TITLE_INSTRUCTION_BUDGET_PER_SLICE));
        assert!(!is_valid_instruction_budget(MAXIMUM_TITLE_INSTRUCTION_BUDGET_PER_SLICE + 1));
    }

    #[test]
    fn rejects_invalid_fd_and_initializes_output_report() {
        set_last_title_session_load_error(Some("stale diagnostic".to_owned()));
        let mut report = PeanutsTitleSessionCreateReport::default();
        let status = unsafe {
            peanuts_title_session_create_from_pfs0_owned_fd(
                -1,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                0,
                &mut report,
            )
        };
        assert_eq!(status, TITLE_SESSION_INVALID_FD);
        assert_eq!(report.abi_version, TITLE_SESSION_ABI_VERSION);
        assert_eq!(report.status, TITLE_SESSION_INVALID_FD);
        assert_eq!(report.session_handle, 0);
        assert_eq!(take_last_title_session_load_error(), None);
    }

    #[test]
    fn closes_transferred_fd_when_output_pointer_is_null() {
        let (path, fd) = create_temporary_file(b"not a package");
        let status = unsafe {
            peanuts_title_session_create_from_pfs0_owned_fd(
                fd,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                0,
                core::ptr::null_mut(),
            )
        };
        assert_eq!(status, TITLE_SESSION_INVALID_ARGUMENT);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_missing_prod_keys_before_package_parsing() {
        let (path, fd) = create_temporary_file(b"not a package");
        let mut report = PeanutsTitleSessionCreateReport::default();
        let status = unsafe {
            peanuts_title_session_create_from_pfs0_owned_fd(
                fd,
                core::ptr::null(),
                0,
                core::ptr::null(),
                0,
                0,
                &mut report,
            )
        };
        assert_eq!(status, TITLE_SESSION_INVALID_KEYS);
        assert_eq!(report.status, TITLE_SESSION_INVALID_KEYS);
        assert_eq!(report.session_handle, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_oversized_prod_keys_before_package_parsing() {
        let (path, fd) = create_temporary_file(b"not a package");
        let keys = vec![b'k'; MAXIMUM_PROD_KEYS_BYTES + 1];
        let mut report = PeanutsTitleSessionCreateReport::default();
        let status = unsafe {
            peanuts_title_session_create_from_pfs0_owned_fd(
                fd,
                keys.as_ptr(),
                keys.len(),
                core::ptr::null(),
                0,
                0,
                &mut report,
            )
        };
        assert_eq!(status, TITLE_SESSION_INVALID_KEYS);
        assert_eq!(report.status, TITLE_SESSION_INVALID_KEYS);
        assert_eq!(report.session_handle, 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_guest_memory_budget_above_device_limit() {
        let _guard = SESSION_REGISTRY_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (path, fd) = create_temporary_file(b"not a package");
        let keys = [b'k'];
        let mut report = PeanutsTitleSessionCreateReport::default();
        let status = unsafe {
            peanuts_title_session_create_from_pfs0_owned_fd(
                fd,
                keys.as_ptr(),
                keys.len(),
                core::ptr::null(),
                0,
                MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES + 1,
                &mut report,
            )
        };
        assert_eq!(status, TITLE_SESSION_INVALID_ARGUMENT);
        assert_eq!(report.status, TITLE_SESSION_INVALID_ARGUMENT);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_zero_and_unknown_handles_without_panicking() {
        let mut step = PeanutsTitleSessionStepReport::default();
        assert_eq!(
            unsafe { peanuts_title_session_run_slice(0, 1, &mut step) },
            TITLE_SESSION_NOT_FOUND
        );
        assert_eq!(
            unsafe { peanuts_title_session_run_slice(u64::MAX, 1, &mut step) },
            TITLE_SESSION_NOT_FOUND
        );
        assert_eq!(
            unsafe { peanuts_title_session_query(0, &mut step) },
            TITLE_SESSION_NOT_FOUND
        );
        assert_eq!(
            unsafe { peanuts_title_session_stop_and_release(0) },
            TITLE_SESSION_NOT_FOUND
        );
    }

    #[test]
    fn cancellation_for_a_removed_title_session_is_idempotent() {
        let mut backend = AndroidTitleSessionDrawBackend;
        assert!(matches!(
            backend.fail_submissions(u64::MAX, &[1, 2, 3]),
            Ok(())
        ));
    }

    #[test]
    fn status_mapping_keeps_terminal_and_loader_failures_distinct() {
        assert_eq!(
            runtime_error_status(&AuthenticatedTitleRuntimeError::Released),
            TITLE_SESSION_NOT_FOUND
        );
        assert_eq!(
            runtime_error_status(&AuthenticatedTitleRuntimeError::ServiceRegistrationFailed),
            TITLE_SESSION_LOAD_FAILED
        );
    }
}
