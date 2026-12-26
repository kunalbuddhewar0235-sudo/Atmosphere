//! Persistent FFI session ownership for authenticated NSP title execution.
//!
//! Android transfers a duplicated read-only package descriptor into this
//! module. Rust performs metadata-NCA/CNMT/Program-NCA/NPDM/NSO loading, retains
//! the process runtime behind a monotonic opaque handle, and exposes bounded
//! execution slices. One active title is allowed to bound device memory use.

use crate::{
    cnmt_catalog::reconcile_verified_cnmt_with_pfs0,
    cnmt_title_loader::VerifiedCnmt,
    metadata_nca_loader::{
        discover_verified_cnmt_from_pfs0_package,
        discover_verified_cnmt_from_xci_inspection,
    },
    title_catalog::{match_verified_cnmt_metadata, TitleContentKind},
    nca_romfs::open_program_nca_romfs_from_owned_package,
    romfs::RomFsReader,
    package::{pfs0::Pfs0Archive, ReadAt},
    guest_gpu_memory_map::{GuestGpuBufferIdentity, GuestGpuMemoryObjectIdentity},
    parallel_runtime_contracts::ResourceAccess,
    authenticated_title_runtime::{
        AuthenticatedTitleRuntime, AuthenticatedTitleRuntimeConfig,
        AuthenticatedTitleRuntimeError, PendingDrawStageError, PendingGpuDrawBatch,
        DEFAULT_GUEST_MEMORY_BUDGET_BYTES,
    },
    guest_process::GuestProcessState,
    guest_memory_budget::{calculate_guest_memory_budget, GuestMemoryBudgetSample, GuestMemoryBudgetPlan},
    guest_scheduler::GuestSchedulerDisposition,
    live_gpu_frame_coordinator::LiveTitleDrawBackend,
    maxwell_vulkan_graphics_pipeline::GraphicsDeviceLimits,
    maxwell_texture_upload::TextureDeviceCapabilities,
    maxwell_render_target::{write_back_guest_render_target_readbacks, GuestRenderTargetReadbackBatch},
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
    collections::HashMap,
    fs::File,
    io::Read,
    os::fd::FromRawFd,
    sync::{Mutex, MutexGuard, OnceLock},
};

pub const TITLE_SESSION_ABI_VERSION: u32 = 1;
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
pub const MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES: u64 =
    crate::guest_memory_budget::MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES;
pub const MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsTitleSessionCreateReport {
    pub abi_version: u32,
    pub status: i32,
    pub session_handle: u64,
    pub program_id: u64,
    pub entry_point: u64,
    /// Initial resident host-backing ceiling selected from Android memory data.
    /// The logical guest title pool is separately fixed to the Switch 1 ApplicationPool.
    pub guest_memory_budget_bytes: u64,
}

/// Rust-computed guest-memory plan. Android passes only raw ActivityManager
/// readings; the policy remains in Rust. guest_memory_budget_bytes is the
/// current resident-backing allowance; effective_cap_bytes and absolute_cap_bytes
/// identify the Switch ApplicationPool ceiling.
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

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsTitleSessionZstdRecompressionReport {
    pub abi_version: u32,
    pub status: i32,
    pub pages_examined: u32,
    pub pages_recompressed: u32,
    pub bytes_reclaimed: u64,
    pub reserved: u64,
}

pub const MAXIMUM_TITLE_SESSION_ZSTD_RECOMPRESSION_PAGES: u32 =
    crate::guest_memory::MAXIMUM_ZSTD_RECOMPRESSION_PAGES_PER_SWEEP as u32;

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
static SESSION_REGISTRY: OnceLock<Mutex<HashMap<u64, ActiveTitleSession>>> = OnceLock::new();

// Host input must not contend with the session registry: bounded guest CPU
// slices hold that registry mutex while executing. The independent input lock
// keeps Android dispatch responsive and is keyed by the one active title handle.
static HID_INPUT_SESSION_HANDLE: AtomicU64 = AtomicU64::new(0);
static HID_INPUT_STATE: OnceLock<Mutex<HidInputState>> = OnceLock::new();
static LAST_SESSION_ERROR: OnceLock<Mutex<String>> = OnceLock::new();

fn last_error_slot() -> &'static Mutex<String> {
    LAST_SESSION_ERROR.get_or_init(|| Mutex::new(String::new()))
}

pub fn record_session_error(detail: impl Into<String>) {
    if let Ok(mut slot) = last_error_slot().lock() {
        let mut msg = detail.into();
        if msg.len() > 2048 {
            msg.truncate(2048);
        }
        *slot = msg;
    }
}

pub fn clear_session_error() {
    if let Ok(mut slot) = last_error_slot().lock() {
        slot.clear();
    }
}

pub fn last_session_error() -> String {
    last_error_slot()
        .lock()
        .map(|slot| slot.clone())
        .unwrap_or_default()
}

/// Copy the most recent UTF-8 session error detail into `out_ptr` (up to `out_cap`
/// bytes) and return the number of bytes written.
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_last_error(
    out_ptr: *mut u8,
    out_cap: usize,
) -> usize {
    if out_ptr.is_null() || out_cap == 0 {
        return 0;
    }
    let msg = last_session_error();
    let bytes = msg.as_bytes();
    let n = bytes.len().min(out_cap);
    if n > 0 {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, n);
    }
    n
}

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
        plan.guest_memory_budget_bytes
    } else {
        0
    };
    let mut sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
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

/// Run the bounded second-tier Zstandard sweep on already-compressed guest
/// pages. Immediate memory-pressure reclamation remains LZ4-only.
pub fn recompress_idle_title_memory_zstd(
    session_handle: u64,
    maximum_pages: u32,
) -> Result<crate::guest_memory::GuestMemoryZstdRecompressionReport, i32> {
    if session_handle == 0 || maximum_pages == 0
        || maximum_pages > MAXIMUM_TITLE_SESSION_ZSTD_RECOMPRESSION_PAGES
    {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.recompress_idle_guest_memory_zstd(maximum_pages as usize)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

/// Apply a shared-envelope CPU backing limit without revoking live guest pages.
pub fn set_guest_memory_backing_budget(
    session_handle: u64,
    requested_bytes: u64,
) -> Result<(u64, u64, u64), i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.set_guest_memory_backing_budget(requested_bytes)
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

/// Query compressed/recycled guest backing still resident outside committed pages.
pub fn guest_memory_auxiliary_backing_bytes(session_handle: u64) -> Result<u64, i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.guest_memory_auxiliary_backing_bytes()
        .map_err(|_| TITLE_SESSION_RUNTIME_FAILED)
}

/// Query resident guest CPU backing for dynamic CPU/GPU budget coordination.
pub fn guest_memory_committed_bytes(session_handle: u64) -> Result<u64, i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let sessions = registry().lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions.get(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session.runtime.guest_memory_committed_bytes()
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

#[allow(clippy::too_many_arguments)] // Mirrors the Android joystick/trigger event tuple without lossy repacking.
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

/// Rust-only snapshot consumed by the subsequent Horizon HID service adapter.
pub fn title_hid_input_snapshot(session_handle: u64) -> Result<HidInputSnapshot, i32> {
    let state = lock_hid_input_for_session(session_handle)?;
    Ok(state.snapshot())
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_hid_update_key(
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

#[no_mangle]
pub extern "C" fn peanuts_title_session_hid_update_axes(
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

#[no_mangle]
pub extern "C" fn peanuts_title_session_hid_update_touch(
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

#[no_mangle]
pub extern "C" fn peanuts_title_session_hid_remove_device(
    session_handle: u64, device_id: i32,
) -> i32 {
    match remove_title_hid_input_device(session_handle, device_id) {
        Ok(()) => TITLE_SESSION_OK,
        Err(status) => status,
    }
}

#[no_mangle]
pub extern "C" fn peanuts_title_session_hid_clear_touches(session_handle: u64) -> i32 {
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
pub fn drain_title_pending_maxwell_draws_with_caps(
    session_handle: u64,
    limits: &GraphicsDeviceLimits,
    texture_caps: &TextureDeviceCapabilities,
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
    session.runtime
        .drain_and_stage_pending_maxwell_draws_with_caps(limits, texture_caps)
        .map_err(TitleDrawSessionError::Stage)
}

pub fn drain_title_pending_maxwell_draws(
    session_handle: u64,
    limits: &GraphicsDeviceLimits,
) -> Result<Option<PendingGpuDrawBatch>, TitleDrawSessionError> {
    drain_title_pending_maxwell_draws_with_caps(
        session_handle,
        limits,
        &TextureDeviceCapabilities::vulkan_1_1_adreno_baseline(),
    )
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

    fn drain_pending_draws_with_caps(
        &mut self,
        session_handle: u64,
        limits: &GraphicsDeviceLimits,
        texture_caps: &TextureDeviceCapabilities,
    ) -> Result<Option<PendingGpuDrawBatch>, Self::Error> {
        drain_title_pending_maxwell_draws_with_caps(session_handle, limits, texture_caps)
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
        fail_title_gpu_submissions(session_handle, submission_ids)
    }

    // Keep fetch_update for the crate's Rust 1.89 MSRV.
    #[allow(deprecated)]
    fn on_frame_presented(&mut self, session_handle: u64) {
        if let Err(status) = signal_title_vi_vsync(session_handle) {
            record_session_error(format!(
                "vi:u vsync / nvnflinger signal failed for session {session_handle}: status {status}"
            ));
        }
    }
}

/// Signal the guest `vi:u` vsync event and release the oldest queued
/// `nvnflinger` slot after a real Vulkan swapchain present completes.
pub fn signal_title_vi_vsync(session_handle: u64) -> Result<(), i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry()
        .lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions
        .get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session
        .runtime
        .signal_vi_vsync()
        .map_err(|error| {
            record_session_error(format!("vi:u signal_vi_vsync failed: {error:?}"));
            TITLE_SESSION_RUNTIME_FAILED
        })
}

/// Attach a host `AudrenAudioSink` (Android AAudio) to `session_handle`'s
/// `audren:u` service state. Serialized by the session registry mutex.
pub fn attach_title_audio_sink(
    session_handle: u64,
    sink: Box<dyn crate::horizon_audren::AudrenAudioSink>,
) -> Result<(), i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry()
        .lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions
        .get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session
        .runtime
        .attach_audio_sink(sink)
        .map_err(|error| {
            record_session_error(format!("audren attach_audio_sink failed: {error:?}"));
            TITLE_SESSION_RUNTIME_FAILED
        })
}

/// Detach and drop any host `AudrenAudioSink` bound to `session_handle` so
/// window termination cleanly stops and closes AAudio.
pub fn detach_title_audio_sink(session_handle: u64) -> Result<(), i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_INVALID_ARGUMENT);
    }
    let mut sessions = registry()
        .lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions
        .get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    session
        .runtime
        .detach_audio_sink()
        .map_err(|error| {
            record_session_error(format!("audren detach_audio_sink failed: {error:?}"));
            TITLE_SESSION_RUNTIME_FAILED
        })
}

/// Outcome of one pure-Rust guest CPU slice run by `peanuts-android-shell`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TitleSessionSliceOutcome {
    pub process_state: u32,
    pub disposition: u32,
    pub thread_id: u64,
    pub slices_completed: u64,
    pub requeued: bool,
}

/// Export the active single-title session handle (0 if none) so Kotlin UI can
/// reconcile state on `onResume` after `NativeActivity` exits.
#[no_mangle]
pub extern "C" fn peanuts_title_session_active_handle() -> u64 {
    active_title_session_handle().unwrap_or(0)
}

/// Advance the active authenticated title session by one bounded CPU slice
/// using the latest HID snapshot. Intended for the Rust `NativeActivity` loop.
pub fn run_title_session_slice(
    session_handle: u64,
    instruction_budget: u64,
) -> Result<TitleSessionSliceOutcome, i32> {
    if session_handle == 0 {
        return Err(TITLE_SESSION_NOT_FOUND);
    }
    if !is_valid_instruction_budget(instruction_budget) {
        return Err(TITLE_SESSION_INVALID_BUDGET);
    }
    let mut sessions = registry()
        .lock()
        .map_err(|_| TITLE_SESSION_REGISTRY_POISONED)?;
    let session = sessions
        .get_mut(&session_handle)
        .ok_or(TITLE_SESSION_NOT_FOUND)?;
    let input_snapshot = {
        let mut input_state = lock_hid_input_for_session(session_handle)?;
        let snapshot = input_state.snapshot();
        input_state.retire_touch_end_states();
        snapshot
    };
    let step = session
        .runtime
        .run_next_slice_with_hid_input(
            instruction_budget,
            &mut session.entropy,
            &input_snapshot,
        )
        .map_err(|error| runtime_error_status(&error))?;
    session.slices_completed = session.slices_completed.saturating_add(1);
    let state = session
        .runtime
        .process_state()
        .map_err(|error| runtime_error_status(&error))?;
    Ok(TitleSessionSliceOutcome {
        process_state: process_state_code(state),
        disposition: disposition_code(step.disposition),
        thread_id: step.thread_id,
        slices_completed: session.slices_completed,
        requeued: step.requeued,
    })
}

/// Pure-Rust wrapper around `peanuts_title_session_stop_and_release`.
pub fn stop_title_session(session_handle: u64) -> Result<(), i32> {
    let status = unsafe { peanuts_title_session_stop_and_release(session_handle) };
    if status == TITLE_SESSION_OK {
        Ok(())
    } else {
        Err(status)
    }
}

/// Write GPU-produced guest color/depth surface data back into the owning
/// title's GuestMemory. Call only after the submission's Vulkan fence signals,
/// and before completing the corresponding NvDrv syncpoint submissions.
pub fn write_title_guest_render_target_readbacks(
    session_handle: u64,
    readbacks: &GuestRenderTargetReadbackBatch,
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
    write_back_guest_render_target_readbacks(readbacks, &mut session.runtime)
        .map_err(|_| TitleDrawSessionError::RuntimeStatus(TITLE_SESSION_RUNTIME_FAILED))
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

#[allow(deprecated)] // fetch_update remains available on the crate's Rust 1.89 MSRV.
fn next_session_handle() -> Option<u64> {
    NEXT_SESSION_HANDLE
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1).filter(|next| *next != 0)
        })
        .ok()
}

fn runtime_error_status(error: &AuthenticatedTitleRuntimeError) -> i32 {
    record_session_error(format!("{error:?}"));
    match error {
        AuthenticatedTitleRuntimeError::InvalidConfiguration => TITLE_SESSION_INVALID_ARGUMENT,
        AuthenticatedTitleRuntimeError::Memory(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::Catalog(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::MetadataNcaDiscovery(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::Pfs0(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::XciPackage(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::Xci(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::Process(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::ThreadPolicy(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::RomFs(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::LayeredFs(_) => TITLE_SESSION_LOAD_FAILED,
        AuthenticatedTitleRuntimeError::CheatVm(_) => TITLE_SESSION_RUNTIME_FAILED,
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
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_guest_memory_budget_plan(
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
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_apply_memory_pressure(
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

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_trim_cached_guest_memory(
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

#[no_mangle]
/// # Safety
/// The output pointer must be aligned and writable for one report. The session
/// handle must be a live handle returned by the matching create API.
pub unsafe extern "C" fn peanuts_title_session_recompress_idle_guest_memory_zstd(
    session_handle: u64,
    maximum_pages: u32,
    output: *mut PeanutsTitleSessionZstdRecompressionReport,
) -> i32 {
    let Some(output) = (unsafe { output.as_mut() }) else {
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    *output = PeanutsTitleSessionZstdRecompressionReport {
        abi_version: TITLE_SESSION_ABI_VERSION,
        status: TITLE_SESSION_INVALID_ARGUMENT,
        ..PeanutsTitleSessionZstdRecompressionReport::default()
    };
    match recompress_idle_title_memory_zstd(session_handle, maximum_pages) {
        Ok(report) => {
            *output = PeanutsTitleSessionZstdRecompressionReport {
                abi_version: TITLE_SESSION_ABI_VERSION,
                status: TITLE_SESSION_OK,
                pages_examined: u32::try_from(report.pages_examined).unwrap_or(u32::MAX),
                pages_recompressed: u32::try_from(report.pages_recompressed).unwrap_or(u32::MAX),
                bytes_reclaimed: report.bytes_reclaimed,
                reserved: 0,
            };
            TITLE_SESSION_OK
        }
        Err(status) => {
            output.status = status;
            status
        }
    }
}

/// Adaptive title creation. The same Rust-computed plan is passed directly to
/// process-owned GuestMemory creation. A rejected plan closes the transferred
/// descriptor and returns before NSP parsing or guest-memory construction.
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_create_from_pfs0_owned_fd_with_memory_sample(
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
    if owned_fd < 0 {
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
        unsafe { drop(File::from_raw_fd(owned_fd)); }
        unsafe { write_create_report(&mut *output, plan_status); }
        return plan_status;
    }

    unsafe {
        peanuts_title_session_create_from_pfs0_owned_fd(
            owned_fd,
            prod_keys,
            prod_keys_size,
            title_keys,
            title_keys_size,
            plan.guest_memory_budget_bytes,
            output,
        )
    }
}

/// Device-aware XCI creation; it applies the same Rust memory-budget policy as NSP.
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_create_from_xci_owned_fd_with_memory_sample(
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
    if owned_fd < 0 {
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
        unsafe { drop(File::from_raw_fd(owned_fd)); }
        unsafe { write_create_report(&mut *output, plan_status); }
        return plan_status;
    }

    unsafe {
        peanuts_title_session_create_from_xci_owned_fd(
            owned_fd,
            prod_keys,
            prod_keys_size,
            title_keys,
            title_keys_size,
            plan.guest_memory_budget_bytes,
            output,
        )
    }
}

/// Load a complete NSP/PFS0 title and retain its process runtime.
///
/// # Safety
/// owned_fd must be an open descriptor transferred to this function; it is
/// closed on all return paths. Key pointers must reference their declared
/// readable byte ranges. output must point to one writable report structure.
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_create_from_pfs0_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    guest_memory_budget_bytes: u64,
    output: *mut PeanutsTitleSessionCreateReport,
) -> i32 {
    if owned_fd < 0 {
        if let Some(output) = unsafe { output.as_mut() } {
            write_create_report(output, TITLE_SESSION_INVALID_FD);
        }
        return TITLE_SESSION_INVALID_FD;
    }

    let file = unsafe { File::from_raw_fd(owned_fd) };
    let Some(output_ref) = (unsafe { output.as_mut() }) else {
        drop(file);
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    write_create_report(output_ref, TITLE_SESSION_INVALID_ARGUMENT);

    if prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
    {
        output_ref.status = TITLE_SESSION_INVALID_KEYS;
        return TITLE_SESSION_INVALID_KEYS;
    }

    // Reserve the single title slot before doing expensive authentication or
    // mapping. Concurrent starts cannot temporarily build multiple large
    // address spaces and then reject one only after allocation.
    let _creation_reservation = match SessionCreationReservation::try_acquire() {
        Ok(reservation) => reservation,
        Err(status) => {
            output_ref.status = status;
            return status;
        }
    };

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };

    let source = match FileSource::from_file(file) {
        Ok(source) => source,
        Err(_) => {
            output_ref.status = TITLE_SESSION_SOURCE_OPEN_FAILED;
            return TITLE_SESSION_SOURCE_OPEN_FAILED;
        }
    };

    let memory_budget = if guest_memory_budget_bytes == 0 {
        DEFAULT_GUEST_MEMORY_BUDGET_BYTES
    } else {
        guest_memory_budget_bytes
    };
    if memory_budget == 0 || memory_budget > MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES {
        output_ref.status = TITLE_SESSION_INVALID_ARGUMENT;
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let config = AuthenticatedTitleRuntimeConfig {
        guest_memory_budget_bytes: memory_budget,
        ..AuthenticatedTitleRuntimeConfig::default()
    };

    let runtime = match AuthenticatedTitleRuntime::load_from_owned_pfs0_source(
        std::sync::Arc::new(source),
        prod_key_bytes,
        title_key_bytes,
        config,
    ) {
        Ok(runtime) => runtime,
        Err(error) => {
            let status = runtime_error_status(&error);
            output_ref.status = status;
            return status;
        }
    };

    let entropy = match OsSecureEntropy::open() {
        Ok(entropy) => entropy,
        Err(_) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            output_ref.status = TITLE_SESSION_ENTROPY_UNAVAILABLE;
            return TITLE_SESSION_ENTROPY_UNAVAILABLE;
        }
    };

    let handle = match next_session_handle() {
        Some(handle) => handle,
        None => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            output_ref.status = TITLE_SESSION_HANDLE_EXHAUSTED;
            return TITLE_SESSION_HANDLE_EXHAUSTED;
        }
    };

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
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
    };
    TITLE_SESSION_OK
}

/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_create_from_xci_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    guest_memory_budget_bytes: u64,
    output: *mut PeanutsTitleSessionCreateReport,
) -> i32 {
    if owned_fd < 0 {
        if let Some(output) = unsafe { output.as_mut() } {
            write_create_report(output, TITLE_SESSION_INVALID_FD);
        }
        return TITLE_SESSION_INVALID_FD;
    }

    let file = unsafe { File::from_raw_fd(owned_fd) };
    let Some(output_ref) = (unsafe { output.as_mut() }) else {
        drop(file);
        return TITLE_SESSION_INVALID_ARGUMENT;
    };
    write_create_report(output_ref, TITLE_SESSION_INVALID_ARGUMENT);

    if prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
    {
        output_ref.status = TITLE_SESSION_INVALID_KEYS;
        return TITLE_SESSION_INVALID_KEYS;
    }

    // Reserve the single title slot before doing expensive authentication or
    // mapping. Concurrent starts cannot temporarily build multiple large
    // address spaces and then reject one only after allocation.
    let _creation_reservation = match SessionCreationReservation::try_acquire() {
        Ok(reservation) => reservation,
        Err(status) => {
            output_ref.status = status;
            return status;
        }
    };

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };

    let source = match FileSource::from_file(file) {
        Ok(source) => source,
        Err(_) => {
            output_ref.status = TITLE_SESSION_SOURCE_OPEN_FAILED;
            return TITLE_SESSION_SOURCE_OPEN_FAILED;
        }
    };

    let memory_budget = if guest_memory_budget_bytes == 0 {
        DEFAULT_GUEST_MEMORY_BUDGET_BYTES
    } else {
        guest_memory_budget_bytes
    };
    if memory_budget == 0 || memory_budget > MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES {
        output_ref.status = TITLE_SESSION_INVALID_ARGUMENT;
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let config = AuthenticatedTitleRuntimeConfig {
        guest_memory_budget_bytes: memory_budget,
        ..AuthenticatedTitleRuntimeConfig::default()
    };

    let runtime = match AuthenticatedTitleRuntime::load_from_owned_xci_source(
        std::sync::Arc::new(source),
        prod_key_bytes,
        title_key_bytes,
        config,
    ) {
        Ok(runtime) => runtime,
        Err(error) => {
            let status = runtime_error_status(&error);
            output_ref.status = status;
            return status;
        }
    };

    let entropy = match OsSecureEntropy::open() {
        Ok(entropy) => entropy,
        Err(_) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            output_ref.status = TITLE_SESSION_ENTROPY_UNAVAILABLE;
            return TITLE_SESSION_ENTROPY_UNAVAILABLE;
        }
    };

    let handle = match next_session_handle() {
        Some(handle) => handle,
        None => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
            output_ref.status = TITLE_SESSION_HANDLE_EXHAUSTED;
            return TITLE_SESSION_HANDLE_EXHAUSTED;
        }
    };

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => {
            let mut runtime = runtime;
            let _ = runtime.stop_and_release();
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
    };
    TITLE_SESSION_OK
}

/// Execute one bounded CPU slice for a live title session.
///
/// # Safety
/// output must point to one writable step report structure.
/// Reopen and authenticate both installed packages at mount time, then
/// attach the selected Update Program NCA through the package-level BKTR
/// pipeline. Descriptor ownership transfers to this function on entry.
#[cfg(unix)]
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_mount_bktr_update_from_pfs0_owned_fds(
    session_handle: u64,
    owned_base_fd: i32,
    owned_update_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    program_id_offset: u32,
) -> i32 {
    if owned_base_fd < 0 || owned_update_fd < 0 {
        if owned_base_fd >= 0 {
            drop(unsafe { File::from_raw_fd(owned_base_fd) });
        }
        if owned_update_fd >= 0 {
            drop(unsafe { File::from_raw_fd(owned_update_fd) });
        }
        return TITLE_SESSION_INVALID_FD;
    }
    let base_file = unsafe { File::from_raw_fd(owned_base_fd) };
    let update_file = unsafe { File::from_raw_fd(owned_update_fd) };

    if session_handle == 0
        || prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
        || program_id_offset > u8::MAX as u32
    {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };

    let base_source = match FileSource::from_file(base_file) {
        Ok(source) => std::sync::Arc::new(source),
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let update_source = match FileSource::from_file(update_file) {
        Ok(source) => std::sync::Arc::new(source),
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let base_source: std::sync::Arc<dyn ReadAt + Send + Sync> = base_source;
    let update_source: std::sync::Arc<dyn ReadAt + Send + Sync> = update_source;

    let base_archive = match Pfs0Archive::parse(base_source.as_ref()) {
        Ok(archive) => archive,
        Err(error) => {
            record_session_error(format!("base PFS0 parse failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let update_archive = match Pfs0Archive::parse(update_source.as_ref()) {
        Ok(archive) => archive,
        Err(error) => {
            record_session_error(format!("update PFS0 parse failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let base_cnmt = match discover_verified_cnmt_from_pfs0_package(
        base_source.as_ref(),
        prod_key_bytes,
        title_key_bytes,
        0,
    ) {
        Ok(cnmt) => cnmt,
        Err(error) => {
            record_session_error(format!("base Meta/CNMT authentication failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let update_cnmt = match discover_verified_cnmt_from_pfs0_package(
        update_source.as_ref(),
        prod_key_bytes,
        title_key_bytes,
        0,
    ) {
        Ok(cnmt) => cnmt,
        Err(error) => {
            record_session_error(format!("update Meta/CNMT authentication failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    if base_cnmt.extended_metadata_status() != crate::cnmt_extended_header::OK
        || update_cnmt.extended_metadata_status() != crate::cnmt_extended_header::OK
    {
        return TITLE_SESSION_LOAD_FAILED;
    }
    let base_match = match match_verified_cnmt_metadata(
        base_cnmt.summary(),
        base_cnmt.extended_metadata(),
        None,
    ) {
        Ok(matched) if matched.kind == TitleContentKind::BaseGame => matched,
        _ => return TITLE_SESSION_LOAD_FAILED,
    };
    let update_match = match match_verified_cnmt_metadata(
        update_cnmt.summary(),
        update_cnmt.extended_metadata(),
        Some(base_match.base_application_id),
    ) {
        Ok(matched) if matched.kind == TitleContentKind::Update => matched,
        _ => return TITLE_SESSION_LOAD_FAILED,
    };
    if update_match.base_application_id != base_match.base_application_id {
        return TITLE_SESSION_LOAD_FAILED;
    }

    let base_catalog = match reconcile_verified_cnmt_with_pfs0(&base_archive, &base_cnmt) {
        Ok(catalog) => catalog,
        Err(error) => {
            record_session_error(format!("base package/CNMT reconciliation failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let update_catalog = match reconcile_verified_cnmt_with_pfs0(&update_archive, &update_cnmt) {
        Ok(catalog) => catalog,
        Err(error) => {
            record_session_error(format!("update package/CNMT reconciliation failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let base_romfs_source = match open_program_nca_romfs_from_owned_package(
        base_source.clone(),
        &base_archive,
        &base_cnmt,
        &base_catalog,
        prod_key_bytes,
        title_key_bytes,
        program_id_offset as u8,
    ) {
        Ok(Some(source)) => source,
        Ok(None) => return TITLE_SESSION_LOAD_FAILED,
        Err(error) => {
            record_session_error(format!("base Program RomFS authentication failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let base_reader = match RomFsReader::open(base_romfs_source) {
        Ok(reader) => std::sync::Arc::new(reader),
        Err(error) => {
            record_session_error(format!("base Program RomFS parse failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        return TITLE_SESSION_NOT_FOUND;
    };
    match session.runtime.mount_verified_bktr_update(
        base_reader,
        base_source.clone(),
        &base_archive,
        &base_cnmt,
        &base_catalog,
        update_source.clone(),
        &update_archive,
        &update_cnmt,
        &update_catalog,
        prod_key_bytes,
        title_key_bytes,
        program_id_offset as u8,
        Vec::new(),
        Vec::new(),
    ) {
        Ok(()) => TITLE_SESSION_OK,
        Err(error) => runtime_error_status(&error),
    }
}


/// Authenticate an XCI base through its secure HFS0 partition, then mount
/// a separately authenticated NSP/PFS0 update using the package-level BKTR
/// pipeline. The secure partition is exposed as an external-entry catalog over
/// the original positional XCI source; no NCA/package bytes are copied.
/// Ownership of both file descriptors transfers to this function.
#[cfg(unix)]
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_mount_bktr_update_from_xci_owned_fds(
    session_handle: u64,
    owned_base_fd: i32,
    owned_update_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    program_id_offset: u32,
) -> i32 {
    if owned_base_fd < 0 || owned_update_fd < 0 {
        if owned_base_fd >= 0 {
            drop(unsafe { File::from_raw_fd(owned_base_fd) });
        }
        if owned_update_fd >= 0 {
            drop(unsafe { File::from_raw_fd(owned_update_fd) });
        }
        return TITLE_SESSION_INVALID_FD;
    }
    let base_file = unsafe { File::from_raw_fd(owned_base_fd) };
    let update_file = unsafe { File::from_raw_fd(owned_update_fd) };

    if session_handle == 0
        || prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
        || program_id_offset > u8::MAX as u32
    {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };

    let base_source = match FileSource::from_file(base_file) {
        Ok(source) => std::sync::Arc::new(source),
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let update_source = match FileSource::from_file(update_file) {
        Ok(source) => std::sync::Arc::new(source),
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let base_source: std::sync::Arc<dyn ReadAt + Send + Sync> = base_source;
    let update_source: std::sync::Arc<dyn ReadAt + Send + Sync> = update_source;

    // Verify the XCI card/secure partition, then project the validated
    // secure HFS0 entries into the existing bounded package-catalog interface.
    // The archive still references the original positional XCI source.
    let base_inspection = match crate::package::xci::XciReader::parse(base_source.as_ref()) {
        Ok(inspection) => inspection,
        Err(error) => {
            record_session_error(format!("base XCI validation failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let base_archive = match base_inspection.secure_package_archive() {
        Ok(archive) => archive,
        Err(error) => {
            record_session_error(format!("base XCI secure archive projection failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let update_archive = match Pfs0Archive::parse(update_source.as_ref()) {
        Ok(archive) => archive,
        Err(error) => {
            record_session_error(format!("update PFS0 parse failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let base_cnmt = match discover_verified_cnmt_from_xci_inspection(
        &base_inspection,
        prod_key_bytes,
        title_key_bytes,
        0,
    ) {
        Ok(cnmt) => cnmt,
        Err(error) => {
            record_session_error(format!("base XCI Meta/CNMT authentication failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let update_cnmt = match discover_verified_cnmt_from_pfs0_package(
        update_source.as_ref(),
        prod_key_bytes,
        title_key_bytes,
        0,
    ) {
        Ok(cnmt) => cnmt,
        Err(error) => {
            record_session_error(format!("update Meta/CNMT authentication failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    if base_cnmt.extended_metadata_status() != crate::cnmt_extended_header::OK
        || update_cnmt.extended_metadata_status() != crate::cnmt_extended_header::OK
    {
        return TITLE_SESSION_LOAD_FAILED;
    }
    let base_match = match match_verified_cnmt_metadata(
        base_cnmt.summary(),
        base_cnmt.extended_metadata(),
        None,
    ) {
        Ok(matched) if matched.kind == TitleContentKind::BaseGame => matched,
        _ => return TITLE_SESSION_LOAD_FAILED,
    };
    let update_match = match match_verified_cnmt_metadata(
        update_cnmt.summary(),
        update_cnmt.extended_metadata(),
        Some(base_match.base_application_id),
    ) {
        Ok(matched) if matched.kind == TitleContentKind::Update => matched,
        _ => return TITLE_SESSION_LOAD_FAILED,
    };
    if update_match.base_application_id != base_match.base_application_id {
        return TITLE_SESSION_LOAD_FAILED;
    }

    let base_catalog = match reconcile_verified_cnmt_with_pfs0(&base_archive, &base_cnmt) {
        Ok(catalog) => catalog,
        Err(error) => {
            record_session_error(format!("base package/CNMT reconciliation failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let update_catalog = match reconcile_verified_cnmt_with_pfs0(&update_archive, &update_cnmt) {
        Ok(catalog) => catalog,
        Err(error) => {
            record_session_error(format!("update package/CNMT reconciliation failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let base_romfs_source = match open_program_nca_romfs_from_owned_package(
        base_source.clone(),
        &base_archive,
        &base_cnmt,
        &base_catalog,
        prod_key_bytes,
        title_key_bytes,
        program_id_offset as u8,
    ) {
        Ok(Some(source)) => source,
        Ok(None) => return TITLE_SESSION_LOAD_FAILED,
        Err(error) => {
            record_session_error(format!("base Program RomFS authentication failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let base_reader = match RomFsReader::open(base_romfs_source) {
        Ok(reader) => std::sync::Arc::new(reader),
        Err(error) => {
            record_session_error(format!("base Program RomFS parse failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        return TITLE_SESSION_NOT_FOUND;
    };
    match session.runtime.mount_verified_bktr_update(
        base_reader,
        base_source.clone(),
        &base_archive,
        &base_cnmt,
        &base_catalog,
        update_source.clone(),
        &update_archive,
        &update_cnmt,
        &update_catalog,
        prod_key_bytes,
        title_key_bytes,
        program_id_offset as u8,
        Vec::new(),
        Vec::new(),
    ) {
        Ok(()) => TITLE_SESSION_OK,
        Err(error) => runtime_error_status(&error),
    }
}

/// Authenticate one DLC NSP/PFS0 through Meta NCA, CNMT and package
/// reconciliation, then attach its unique Data NCA RomFS to the live title's
/// isolated AOC namespace. The AOC index is derived from CNMT title identity.
/// The descriptor is owned and closed on every path.
#[cfg(unix)]
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_attach_dlc_from_pfs0_owned_fd(
    session_handle: u64,
    owned_dlc_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
) -> i32 {
    if owned_dlc_fd < 0 {
        return TITLE_SESSION_INVALID_FD;
    }
    let dlc_file = unsafe { File::from_raw_fd(owned_dlc_fd) };
    if session_handle == 0
        || prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
    {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }

    let base_title_id = {
        let sessions = match registry().lock() {
            Ok(sessions) => sessions,
            Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
        };
        let Some(session) = sessions.get(&session_handle) else {
            return TITLE_SESSION_NOT_FOUND;
        };
        match session.runtime.base_application_id() {
            Ok(title_id) => title_id,
            Err(error) => return runtime_error_status(&error),
        }
    };

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };
    let source = match FileSource::from_file(dlc_file) {
        Ok(source) => std::sync::Arc::new(source),
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let source: std::sync::Arc<dyn ReadAt + Send + Sync> = source;

    let archive = match Pfs0Archive::parse(source.as_ref()) {
        Ok(archive) => archive,
        Err(error) => {
            record_session_error(format!("DLC PFS0 parse failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let cnmt = match discover_verified_cnmt_from_pfs0_package(
        source.as_ref(),
        prod_key_bytes,
        title_key_bytes,
        0,
    ) {
        Ok(cnmt) => cnmt,
        Err(error) => {
            record_session_error(format!("DLC Meta/CNMT authentication failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    if cnmt.extended_metadata_status() != crate::cnmt_extended_header::OK
        || cnmt.summary().trailing_digest_present != 1
    {
        return TITLE_SESSION_LOAD_FAILED;
    }
    let matched = match match_verified_cnmt_metadata(
        cnmt.summary(),
        cnmt.extended_metadata(),
        Some(base_title_id),
    ) {
        Ok(matched) if matched.kind == TitleContentKind::Dlc
            && matched.base_application_id == base_title_id => matched,
        _ => {
            record_session_error("DLC CNMT does not belong to the active base Application ID");
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let catalog = match reconcile_verified_cnmt_with_pfs0(&archive, &cnmt) {
        Ok(catalog) => catalog,
        Err(error) => {
            record_session_error(format!("DLC package/CNMT reconciliation failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };

    let mut data_records = cnmt.content_records().iter()
        .filter(|record| record.content_type == crate::nca_romfs::CNMT_CONTENT_TYPE_DATA);
    let Some(data_record) = data_records.next() else {
        record_session_error("DLC CNMT has no Data content record");
        return TITLE_SESSION_LOAD_FAILED;
    };
    if data_records.next().is_some() {
        record_session_error("DLC CNMT contains multiple Data records; explicit multi-content AOC layout is required");
        return TITLE_SESSION_LOAD_FAILED;
    }

    let (dlc_index, reader) = match crate::mounted_title_fs::MountedTitleFileSystem::open_verified_dlc_reader(
        source.clone(),
        &archive,
        &cnmt,
        &catalog,
        prod_key_bytes,
        title_key_bytes,
        base_title_id,
        &data_record.content_id,
    ) {
        Ok(result) => result,
        Err(error) => {
            record_session_error(format!("DLC Data NCA authentication/mount failed: {error:?}"));
            return TITLE_SESSION_LOAD_FAILED;
        }
    };
    let _verified_match = matched;

    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        return TITLE_SESSION_NOT_FOUND;
    };
    match session.runtime.attach_verified_dlc_reader(dlc_index, reader) {
        Ok(()) => TITLE_SESSION_OK,
        Err(error) => runtime_error_status(&error),
    }
}

/// Attach a staged LayeredFS mod directory to the live authenticated title.
/// Path bytes are bounded UTF-8. The directory layer canonicalizes its root
/// and rejects traversal or symlink escapes for every file operation.
#[cfg(unix)]
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_attach_layeredfs_mod_directory(
    session_handle: u64,
    path_bytes: *const u8,
    path_len: usize,
) -> i32 {
    const MAXIMUM_MOD_PATH_BYTES: usize = 4096;
    if session_handle == 0 || path_bytes.is_null() || path_len == 0 || path_len > MAXIMUM_MOD_PATH_BYTES {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let bytes = unsafe { core::slice::from_raw_parts(path_bytes, path_len) };
    if bytes.contains(&0) { return TITLE_SESSION_INVALID_ARGUMENT; }
    let path = match core::str::from_utf8(bytes) {
        Ok(path) => std::path::Path::new(path),
        Err(_) => return TITLE_SESSION_INVALID_ARGUMENT,
    };
    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else { return TITLE_SESSION_NOT_FOUND; };
    match session.runtime.attach_layeredfs_mod_from_directory(path) {
        Ok(()) => TITLE_SESSION_OK,
        Err(error) => {
            record_session_error(format!("LayeredFS mod attach failed: {error:?}"));
            runtime_error_status(&error)
        }
    }
}

/// Replace the authenticated title's Atmosphère DMNT program. The title
/// runtime validates opcode framing and control-flow nesting before publishing
/// the replacement. It executes the enabled program before each guest slice.
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_set_cheat_program(
    session_handle: u64,
    program_words: *const u32,
    program_word_count: usize,
    enabled: u32,
) -> i32 {
    if session_handle == 0 || enabled > 1
        || program_word_count > crate::cheat_vm::MAX_PROGRAM_WORDS
        || (program_word_count != 0 && program_words.is_null())
    {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let words: &[u32] = if program_word_count == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(program_words, program_word_count) }
    };
    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        return TITLE_SESSION_NOT_FOUND;
    };
    match session.runtime.set_cheat_program(words, enabled != 0) {
        Ok(()) => TITLE_SESSION_OK,
        Err(error) => {
            record_session_error(format!("Atmosphere cheat program rejected: {error:?}"));
            TITLE_SESSION_RUNTIME_FAILED
        }
    }
}

/// Pause or resume the title-scoped Atmosphère DMNT VM. Guest execution
/// continues; only cheat instruction dispatch is stopped while paused.
#[no_mangle]
pub extern "C" fn peanuts_title_session_set_cheat_paused(
    session_handle: u64,
    paused: u32,
) -> i32 {
    if session_handle == 0 || paused > 1 {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        return TITLE_SESSION_NOT_FOUND;
    };
    match session.runtime.set_cheat_process_paused(paused != 0) {
        Ok(()) => TITLE_SESSION_OK,
        Err(error) => {
            record_session_error(format!("Atmosphere cheat pause control failed: {error:?}"));
            TITLE_SESSION_RUNTIME_FAILED
        }
    }
}

/// Bind one already mapped process memory extent to an Atmosphère memory area.
/// This registers metadata only; it never maps memory or relaxes GuestMemory
/// permissions. Types 1, 2 and 3 are heap, alias and ASLR respectively.
#[no_mangle]
pub extern "C" fn peanuts_title_session_register_cheat_memory_region(
    session_handle: u64,
    memory_type: u32,
    base: u64,
    size: u64,
) -> i32 {
    if session_handle == 0 || memory_type > u8::MAX as u32 {
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let mut sessions = match registry().lock() {
        Ok(sessions) => sessions,
        Err(_) => return TITLE_SESSION_REGISTRY_POISONED,
    };
    let Some(session) = sessions.get_mut(&session_handle) else {
        return TITLE_SESSION_NOT_FOUND;
    };
    match session.runtime.register_cheat_memory_region(memory_type as u8, base, size) {
        Ok(()) => TITLE_SESSION_OK,
        Err(error) => {
            record_session_error(format!("Atmosphere cheat memory region rejected: {error:?}"));
            TITLE_SESSION_RUNTIME_FAILED
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_run_slice(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_query(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_read_guest_memory(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_guest_memory_revision(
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

/// Fast header-only title readiness probe (no multi-GB SHA-256 hashing).
/// Takes ownership of `owned_fd` and writes UTF-8 JSON into `output`.
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_verify_title_readiness_pfs0_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    output: *mut u8,
    output_capacity: usize,
    out_len: *mut usize,
) -> i32 {
    if !out_len.is_null() {
        unsafe { out_len.write(0) };
    }
    if owned_fd < 0 {
        return TITLE_SESSION_INVALID_FD;
    }
    let file = unsafe { File::from_raw_fd(owned_fd) };
    if output.is_null()
        || output_capacity == 0
        || out_len.is_null()
        || prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
    {
        drop(file);
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };
    let source = match FileSource::from_file(file) {
        Ok(s) => s,
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let json = crate::title_program_loader::inspect_title_program_readiness_pfs0_json(
        &source,
        prod_key_bytes,
        title_key_bytes,
    );
    let bytes = json.as_bytes();
    let copy_len = bytes.len().min(output_capacity);
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), output, copy_len);
        out_len.write(copy_len);
    }
    if copy_len < bytes.len() {
        TITLE_SESSION_INVALID_ARGUMENT
    } else {
        TITLE_SESSION_OK
    }
}

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_verify_title_readiness_xci_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    output: *mut u8,
    output_capacity: usize,
    out_len: *mut usize,
) -> i32 {
    if !out_len.is_null() {
        unsafe { out_len.write(0) };
    }
    if owned_fd < 0 {
        return TITLE_SESSION_INVALID_FD;
    }
    let file = unsafe { File::from_raw_fd(owned_fd) };
    if output.is_null()
        || output_capacity == 0
        || out_len.is_null()
        || prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
    {
        drop(file);
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };
    let source = match FileSource::from_file(file) {
        Ok(s) => s,
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let json = crate::title_program_loader::inspect_title_program_readiness_xci_json(
        &source,
        prod_key_bytes,
        title_key_bytes,
    );
    let bytes = json.as_bytes();
    let copy_len = bytes.len().min(output_capacity);
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), output, copy_len);
        out_len.write(copy_len);
    }
    if copy_len < bytes.len() {
        TITLE_SESSION_INVALID_ARGUMENT
    } else {
        TITLE_SESSION_OK
    }
}


fn inspect_verified_package_cnmt_json(
    source: &FileSource,
    is_xci: bool,
    prod_keys: &[u8],
    title_keys: Option<&[u8]>,
) -> String {
    let verified = if is_xci {
        crate::metadata_nca_loader::discover_verified_cnmt_from_xci_package(
            source, prod_keys, title_keys, 0,
        )
    } else {
        crate::metadata_nca_loader::discover_verified_cnmt_from_pfs0_package(
            source, prod_keys, title_keys, 0,
        )
    };
    let cnmt = match verified {
        Ok(cnmt) => cnmt,
        Err(_) => {
            return "{\"ok\":false,\"stage\":\"metadataNcaOrCnmt\",\"errorCode\":-20}".to_owned();
        }
    };
    if cnmt.extended_metadata_status() != crate::cnmt_extended_header::OK {
        return format!(
            "{{\"ok\":false,\"stage\":\"cnmtExtendedHeader\",\"errorCode\":{}}}",
            cnmt.extended_metadata_status(),
        );
    }
    let extended = cnmt.extended_metadata();
    let matched = match crate::title_catalog::match_verified_cnmt_metadata(
        cnmt.summary(),
        extended,
        None,
    ) {
        Ok(matched) => matched,
        Err(_) => {
            return "{\"ok\":false,\"stage\":\"cnmtParentIdentity\",\"errorCode\":-21}".to_owned();
        }
    };
    let kind = match matched.kind {
        crate::title_catalog::TitleContentKind::BaseGame => "BASE",
        crate::title_catalog::TitleContentKind::Update => "UPDATE",
        crate::title_catalog::TitleContentKind::Dlc => "DLC",
    };
    let dlc_index = crate::title_catalog::dlc_index(matched.cnmt_title_id)
        .map_or_else(|| "null".to_owned(), |index| index.to_string());
    format!(
        "{{\"ok\":true,\"stage\":\"verifiedCnmt\",\"titleId\":\"{:016x}\",\"baseApplicationId\":\"{:016x}\",\"version\":{},\"kind\":\"{}\",\"contentMetaType\":{},\"applicationId\":\"{:016x}\",\"patchId\":\"{:016x}\",\"dataPatchId\":\"{:016x}\",\"dlcIndex\":{},\"trailingDigestPresent\":{},\"trailingDigestVerified\":{}}}",
        matched.cnmt_title_id,
        matched.base_application_id,
        matched.version,
        kind,
        cnmt.summary().content_meta_type,
        extended.application_id,
        extended.patch_id,
        extended.data_patch_id,
        dlc_index,
        cnmt.summary().trailing_digest_present != 0,
        cnmt.summary().trailing_digest_verified != 0,
    )
}

unsafe fn inspect_verified_package_cnmt_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    output: *mut u8,
    output_capacity: usize,
    out_len: *mut usize,
    is_xci: bool,
) -> i32 {
    if !out_len.is_null() {
        unsafe { out_len.write(0) };
    }
    if owned_fd < 0 {
        return TITLE_SESSION_INVALID_FD;
    }
    let file = unsafe { File::from_raw_fd(owned_fd) };
    if output.is_null()
        || output_capacity == 0
        || out_len.is_null()
        || prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
    {
        drop(file);
        return TITLE_SESSION_INVALID_ARGUMENT;
    }

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };
    let source = match FileSource::from_file(file) {
        Ok(source) => source,
        Err(_) => return TITLE_SESSION_SOURCE_OPEN_FAILED,
    };
    let json = inspect_verified_package_cnmt_json(
        &source,
        is_xci,
        prod_key_bytes,
        title_key_bytes,
    );
    let bytes = json.as_bytes();
    if bytes.len() > output_capacity {
        unsafe { out_len.write(bytes.len()) };
        return TITLE_SESSION_INVALID_ARGUMENT;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len());
        out_len.write(bytes.len());
    }
    TITLE_SESSION_OK
}

/// Authenticate a package's metadata NCA and return binary CNMT identity.
/// This is a bounded folder-index operation; it does not load Program NCA or
/// hash the complete package payload.
#[no_mangle]
pub unsafe extern "C" fn peanuts_inspect_verified_cnmt_pfs0_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    output: *mut u8,
    output_capacity: usize,
    out_len: *mut usize,
) -> i32 {
    unsafe {
        inspect_verified_package_cnmt_owned_fd(
            owned_fd, prod_keys, prod_keys_size, title_keys, title_keys_size,
            output, output_capacity, out_len, false,
        )
    }
}

/// XCI counterpart of the verified CNMT package inspection entry point.
#[no_mangle]
pub unsafe extern "C" fn peanuts_inspect_verified_cnmt_xci_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    output: *mut u8,
    output_capacity: usize,
    out_len: *mut usize,
) -> i32 {
    unsafe {
        inspect_verified_package_cnmt_owned_fd(
            owned_fd, prod_keys, prod_keys_size, title_keys, title_keys_size,
            output, output_capacity, out_len, true,
        )
    }
}

/// Add a per-title GPU virtual-address region.
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_add_gpu_va_region(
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
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_reserve_gpu_va(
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

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_free_gpu_va(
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
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_register_gpu_memory(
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

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_map_gpu_buffer(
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

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_unmap_gpu_buffer(
    session_handle: u64,
    gpu_va: u64,
) -> i32 {
    unmap_title_guest_gpu_buffer(session_handle, gpu_va)
        .map_or_else(|status| status, |_| TITLE_SESSION_OK)
}

#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_unregister_gpu_memory(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_read_guest_gpu_memory(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_guest_gpu_buffer_identity(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_read_guest_gpu_memory_with_identity(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_guest_gpu_memory_revision(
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
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_nvdrv_open(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_nvdrv_ioctl(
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
#[no_mangle]
pub unsafe extern "C" fn peanuts_title_session_nvdrv_ioctl2(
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

#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_nvdrv_close(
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
#[no_mangle]
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe extern "C" fn peanuts_title_session_stop_and_release(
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
        && core::mem::size_of::<PeanutsTitleSessionCreateReport>() == 40
        && core::mem::size_of::<PeanutsTitleSessionStepReport>() == 56
        && MAXIMUM_TITLE_INSTRUCTION_BUDGET_PER_SLICE == 1_000_000
        && MAXIMUM_ACTIVE_TITLE_SESSIONS == 1
        && MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES == 3285 * 1024 * 1024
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
    fn opaque_handle_allocator_is_monotonic_and_nonzero() {
        let first = next_session_handle().unwrap();
        let second = next_session_handle().unwrap();
        assert_ne!(first, 0);
        assert!(second > first);
    }

    #[test]
    fn creation_reservation_prevents_parallel_large_address_space_allocations() {
        let first = SessionCreationReservation::try_acquire().unwrap();
        assert_eq!(
            SessionCreationReservation::try_acquire().err(),
            Some(TITLE_SESSION_ALREADY_ACTIVE)
        );
        drop(first);
        assert!(SessionCreationReservation::try_acquire().is_ok());
    }

    #[test]
    fn title_default_budget_is_distinct_from_the_application_pool_ceiling() {
        use crate::guest_memory_budget::DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES;

        assert_eq!(
            crate::guest_memory_budget::SWITCH_STANDARD_DRAM_BYTES,
            4 * 1024 * 1024 * 1024
        );
        assert_eq!(MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES, 3285 * 1024 * 1024);
        assert_eq!(DEFAULT_GUEST_MEMORY_BUDGET_BYTES, DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES);
        assert_eq!(DEFAULT_GUEST_MEMORY_BUDGET_BYTES, 1024 * 1024 * 1024);
        assert_eq!(MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES % 4096, 0);
        assert!(DEFAULT_GUEST_MEMORY_BUDGET_BYTES <= MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES);
    }

    #[test]
    fn adaptive_title_create_rejects_android_low_memory_before_package_parsing() {
        let (path, fd) = create_temporary_file(b"not a package");
        let keys = *b"k";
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
        let (path, fd) = create_temporary_file(b"not a package");
        let keys = *b"k";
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
