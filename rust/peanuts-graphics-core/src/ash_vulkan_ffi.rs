//! Narrow C ABI for borrowing the existing renderer-owned Vulkan device.
//!
//! Rust imports function pointers for the caller's already-created VkInstance
//! and VkDevice. It never creates, destroys, or takes ownership of those
//! dispatchable handles. The returned VkBuffer is only for trusted renderer
//! code; guest code receives generation-qualified metadata, never raw handles.

use crate::parallel_runtime_contracts::GpuAllocationIdentity;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeanutsRustGuestBufferCacheKey {
    pub memory_handle: u32,
    /// 0 = generation-safe memory-handle identity; 1 = synthetic legacy key.
    pub legacy: u32,
    pub allocation_generation: u64,
    pub allocation_offset: u64,
    pub byte_len: u64,
    pub legacy_key: u64,
    pub usage: u32,
    pub reserved: u32,
}

impl PeanutsRustGuestBufferCacheKey {
    fn internal(self) -> Option<crate::guest_buffer_cache::GuestBufferCacheKey> {
        if self.legacy > 1 || self.reserved != 0 {
            return None;
        }
        let key = crate::guest_buffer_cache::GuestBufferCacheKey {
            memory_handle: self.memory_handle,
            legacy: self.legacy != 0,
            allocation_generation: self.allocation_generation,
            allocation_offset: self.allocation_offset,
            byte_len: self.byte_len,
            legacy_key: self.legacy_key,
            usage: self.usage,
        };
        key.validate().ok().map(|_| key)
    }
}

/// Opaque generation-safe cache lease. Only buffer_handle is interpreted by
/// trusted C++ Vulkan recording code; entry_id and lease_token stay opaque.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeanutsRustGuestBufferCacheLease {
    pub abi_version: u32,
    pub status: i32,
    pub entry_id: u64,
    pub lease_token: u64,
    pub revision: u64,
    pub byte_len: u64,
    pub allocation_size: u64,
    pub buffer_handle: u64,
    /// Previous entry made stale when this revision replaced it; zero on hit.
    pub replaced_entry_id: u64,
}

impl PeanutsRustGuestBufferCacheLease {
    fn from_record(
        record: crate::guest_buffer_cache::GuestBufferCacheRecord,
        native: (u64, u64),
        replaced_entry_id: u64,
    ) -> Self {
        Self {
            abi_version: RUST_GPU_MEMORY_ABI_VERSION,
            status: 0,
            entry_id: record.entry_id,
            lease_token: record.lease_token,
            revision: record.revision,
            byte_len: record.key.byte_len,
            allocation_size: native.1,
            buffer_handle: native.0,
            replaced_entry_id,
        }
    }

    fn is_valid(self) -> bool {
        self.abi_version == RUST_GPU_MEMORY_ABI_VERSION
            && self.status == 0
            && self.entry_id != 0
            && self.lease_token != 0
            && self.revision != 0
            && self.byte_len != 0
            && self.buffer_handle != 0
            && self.allocation_size >= self.byte_len
    }
}


pub const RUST_GPU_MEMORY_ABI_VERSION: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeanutsRustGpuAllocation {
    pub abi_version: u32,
    pub status: i32,
    pub resource_id: u64,
    pub gpu_virtual_address: u64,
    pub byte_len: u64,
    pub allocation_size: u64,
    pub generation: u32,
    pub access: u8,
    pub reserved: [u8; 3],
    /// VkBuffer bit-pattern encoded as u64 for the arm64-only C ABI.
    pub buffer_handle: u64,
}

impl PeanutsRustGpuAllocation {
    pub fn identity(self) -> Option<GpuAllocationIdentity> {
        if self.reserved != [0; 3]
            || self.buffer_handle == 0
            || self.allocation_size < self.byte_len
        {
            return None;
        }
        let access = match self.access {
            0 => crate::parallel_runtime_contracts::ResourceAccess::ReadOnly,
            1 => crate::parallel_runtime_contracts::ResourceAccess::WriteOnly,
            2 => crate::parallel_runtime_contracts::ResourceAccess::ReadWrite,
            _ => return None,
        };
        let identity = GpuAllocationIdentity {
            resource_id: self.resource_id,
            gpu_virtual_address: self.gpu_virtual_address,
            byte_len: self.byte_len,
            generation: self.generation,
            access,
        };
        identity.validate().ok().map(|_| identity)
    }
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<PeanutsRustGpuAllocation>() == 56
        && core::mem::align_of::<PeanutsRustGpuAllocation>() == 8
        && core::mem::offset_of!(PeanutsRustGpuAllocation, buffer_handle) == 48
        && core::mem::size_of::<PeanutsRustGuestBufferCacheKey>() == 48
        && core::mem::align_of::<PeanutsRustGuestBufferCacheKey>() == 8
        && core::mem::size_of::<PeanutsRustGuestBufferCacheLease>() == 64
        && core::mem::align_of::<PeanutsRustGuestBufferCacheLease>() == 8
        && core::mem::offset_of!(PeanutsRustGuestBufferCacheLease, buffer_handle) == 48
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        PeanutsRustGpuAllocation, PeanutsRustGuestBufferCacheKey,
        PeanutsRustGuestBufferCacheLease, RUST_GPU_MEMORY_ABI_VERSION,
    };
    use crate::guest_buffer_cache::{GuestBufferCacheKey, GuestBufferCacheRegistry};
    use crate::ash_vulkan_memory::{
        AshVulkanBufferMemoryBackend, AshVulkanMemoryError,
        create_ash_vulkan_tegra_gpu_memory_manager,
    };
    use crate::parallel_runtime_contracts::{
        GpuWorkKind, PreparedGpuSubmission, ResourceAccess, MAX_SUBMISSION_RESOURCES,
    };
    use crate::tegra_gpu_memory::{GpuMemoryError, TegraGpuMemoryManager};
    use ash::{Device, Entry, Instance, vk};
    use ash::vk::Handle;
    use core::ffi::c_void;
    use core::ptr;
    use std::collections::BTreeSet;
    use std::convert::TryFrom;
    use std::slice;
    use std::sync::Arc;

    const STATUS_OK: i32 = 0;
    const STATUS_INVALID_ARGUMENT: i32 = -1;
    const STATUS_CONTEXT_INVALID: i32 = -2;
    const STATUS_BACKEND_FAILURE: i32 = -3;
    const STATUS_STALE_ALLOCATION: i32 = -4;
    const STATUS_ALLOCATION_IN_USE: i32 = -5;
    const STATUS_CONTEXT_BUSY: i32 = -6;

    const DEFAULT_GPU_PAGE_SIZE: u32 = 0x1000;
    const MAX_SINGLE_BUFFER_BYTES: u64 = 256 * 1024 * 1024;

    /// The manager is dropped before the borrowed Ash dispatch tables.
    /// Vulkan objects themselves remain owned by the C++ renderer.
    struct RustGpuMemoryContext {
        manager: TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
        guest_buffers: GuestBufferCacheRegistry,
        _device: Arc<Device>,
        _instance: Instance,
        _entry: Entry,
    }

    fn access_from_abi(value: u8) -> Option<ResourceAccess> {
        match value {
            0 => Some(ResourceAccess::ReadOnly),
            1 => Some(ResourceAccess::WriteOnly),
            2 => Some(ResourceAccess::ReadWrite),
            _ => None,
        }
    }

    fn memory_error_status(error: GpuMemoryError<AshVulkanMemoryError>) -> i32 {
        match error {
            GpuMemoryError::StaleAllocation => STATUS_STALE_ALLOCATION,
            GpuMemoryError::AllocationInUse => STATUS_ALLOCATION_IN_USE,
            _ => STATUS_BACKEND_FAILURE,
        }
    }

    /// Attach Rust buffer ownership to an existing renderer VkDevice.
    ///
    /// The VkInstance, VkPhysicalDevice and VkDevice must originate from the
    /// same live Vulkan renderer and remain alive until the context is destroyed.
    /// This function does not create or destroy any Vulkan dispatchable object.
    ///
    /// output_context is cleared before validation and populated only on success.
    /// The caller must release every allocation and destroy this context before
    /// destroying its Vulkan device.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_context_create(
        raw_instance: *mut c_void,
        raw_physical_device: *mut c_void,
        raw_device: *mut c_void,
        gpu_va_base: u64,
        page_size: u32,
        page_count: u64,
        budget_bytes: u64,
        output_context: *mut *mut c_void,
    ) -> i32 {
        if output_context.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output_context.write(ptr::null_mut()) };
        if raw_instance.is_null()
            || raw_physical_device.is_null()
            || raw_device.is_null()
            || core::mem::size_of::<usize>() != core::mem::size_of::<u64>()
            || page_size != DEFAULT_GPU_PAGE_SIZE
            || page_count == 0
            || budget_bytes == 0
            || budget_bytes > 1024 * 1024 * 1024
            || gpu_va_base % u64::from(page_size) != 0
        {
            return STATUS_INVALID_ARGUMENT;
        }

        let entry = Entry::linked();
        let instance_handle = vk::Instance::from_raw(raw_instance as usize as u64);
        let physical_device = vk::PhysicalDevice::from_raw(raw_physical_device as usize as u64);
        let device_handle = vk::Device::from_raw(raw_device as usize as u64);

        // SAFETY: raw handles are supplied by the active renderer and are
        // required by this ABI to remain live for the context's full lifetime.
        let instance = unsafe { Instance::load(entry.static_fn(), instance_handle) };
        let memory_properties = unsafe {
            instance.get_physical_device_memory_properties(physical_device)
        };
        let properties = unsafe {
            instance.get_physical_device_properties(physical_device)
        };
        let non_coherent_atom_size = properties.limits.non_coherent_atom_size;
        if non_coherent_atom_size == 0 {
            return STATUS_INVALID_ARGUMENT;
        }

        // The wrapper loads device dispatch functions from the supplied
        // instance. It does not own or destroy the raw VkDevice.
        let device = Arc::new(unsafe { Device::load(instance.fp_v1_0(), device_handle) });
        let manager = match create_ash_vulkan_tegra_gpu_memory_manager(
            Arc::clone(&device),
            memory_properties,
            non_coherent_atom_size,
            gpu_va_base,
            page_size,
            page_count,
            budget_bytes,
        ) {
            Ok(manager) => manager,
            Err(_) => return STATUS_BACKEND_FAILURE,
        };

        let context = RustGpuMemoryContext {
            manager,
            guest_buffers: GuestBufferCacheRegistry::new(),
            _device: device,
            _instance: instance,
            _entry: entry,
        };
        unsafe { output_context.write(Box::into_raw(Box::new(context)).cast()) };
        STATUS_OK
    }

    fn cache_record_lease(
        context: &RustGpuMemoryContext,
        record: crate::guest_buffer_cache::GuestBufferCacheRecord,
        replaced_entry_id: u64,
    ) -> Result<PeanutsRustGuestBufferCacheLease, i32> {
        let native = context.manager.native_resource_info(record.allocation)
            .map_err(memory_error_status)?
            .ok_or(STATUS_BACKEND_FAILURE)?;
        if native.0 == 0 || native.1 < record.key.byte_len {
            return Err(STATUS_BACKEND_FAILURE);
        }
        Ok(PeanutsRustGuestBufferCacheLease::from_record(
            record, native, replaced_entry_id))
    }

    fn resolve_cache_lease(
        context: &RustGpuMemoryContext,
        lease: PeanutsRustGuestBufferCacheLease,
    ) -> Result<crate::guest_buffer_cache::GuestBufferCacheRecord, i32> {
        if !lease.is_valid() {
            return Err(STATUS_INVALID_ARGUMENT);
        }
        let record = context.guest_buffers.resolve_lease(lease.lease_token)
            .map_err(|_| STATUS_STALE_ALLOCATION)?;
        if record.entry_id != lease.entry_id
            || record.revision != lease.revision
            || record.key.byte_len != lease.byte_len
        {
            return Err(STATUS_STALE_ALLOCATION);
        }
        let native = context.manager.native_resource_info(record.allocation)
            .map_err(memory_error_status)?
            .ok_or(STATUS_STALE_ALLOCATION)?;
        if native != (lease.buffer_handle, lease.allocation_size) {
            return Err(STATUS_STALE_ALLOCATION);
        }
        Ok(record)
    }

    /// Resolve a cache hit by full generation-safe identity, usage and revision.
    /// STATUS_CACHE_MISS means the caller must allocate/register a new revision.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_lookup(
        raw_context: *mut c_void,
        key: *const PeanutsRustGuestBufferCacheKey,
        revision: u64,
        output: *mut PeanutsRustGuestBufferCacheLease,
    ) -> i32 {
        const STATUS_CACHE_MISS: i32 = 1;
        if output.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output.write(PeanutsRustGuestBufferCacheLease::default()) };
        if raw_context.is_null() || key.is_null() || revision == 0 {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(key) = (unsafe { key.read() }).internal() else {
            return STATUS_INVALID_ARGUMENT;
        };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.guest_buffers.lookup(key, revision) {
            Ok(Some(record)) => match cache_record_lease(context, record, 0) {
                Ok(lease) => {
                    unsafe { output.write(lease) };
                    STATUS_OK
                }
                Err(status) => status,
            },
            Ok(None) => STATUS_CACHE_MISS,
            Err(_) => STATUS_INVALID_ARGUMENT,
        }
    }

    /// Allocate, upload, flush and register one immutable revision in the Rust
    /// cache. Superseded entries remain resolvable by their old lease token.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_allocate(
        raw_context: *mut c_void,
        key: *const PeanutsRustGuestBufferCacheKey,
        revision: u64,
        bytes: *const u8,
        byte_len: u64,
        alignment: u64,
        access: u8,
        output: *mut PeanutsRustGuestBufferCacheLease,
    ) -> i32 {
        if output.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output.write(PeanutsRustGuestBufferCacheLease::default()) };
        if raw_context.is_null() || key.is_null() || bytes.is_null()
            || revision == 0 || byte_len == 0 || byte_len > MAX_SINGLE_BUFFER_BYTES
            || byte_len > isize::MAX as u64 || alignment == 0
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(key) = (unsafe { key.read() }).internal() else {
            return STATUS_INVALID_ARGUMENT;
        };
        if key.byte_len != byte_len {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(access) = access_from_abi(access) else {
            return STATUS_INVALID_ARGUMENT;
        };
        let Some(byte_len_usize) = usize::try_from(byte_len).ok() else {
            return STATUS_INVALID_ARGUMENT;
        };
        // SAFETY: caller owns a readable byte slice for this synchronous call.
        let input = unsafe { slice::from_raw_parts(bytes, byte_len_usize) };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let identity = match context.manager.allocate(byte_len, alignment, access) {
            Ok(identity) => identity,
            Err(_) => return STATUS_BACKEND_FAILURE,
        };
        let operation = (|| {
            context.manager.write_cpu(identity, 0, input)
                .map_err(memory_error_status)?;
            context.manager.flush_cpu_writes(identity, 0, byte_len)
                .map_err(memory_error_status)?;
            Ok(())
        })();
        if let Err(status) = operation {
            let _ = context.manager.release(identity);
            return status;
        }
        match context.guest_buffers.register(key, revision, identity) {
            Ok((record, replaced)) => match cache_record_lease(
                context, record, replaced.unwrap_or(0)) {
                Ok(lease) => {
                    unsafe { output.write(lease) };
                    STATUS_OK
                }
                Err(status) => {
                    let _ = context.guest_buffers.release_lease(
                        record.lease_token, record.entry_id);
                    let _ = context.manager.release(identity);
                    status
                }
            },
            Err(_) => {
                let _ = context.manager.release(identity);
                STATUS_BACKEND_FAILURE
            }
        }
    }

    /// Retire one entry from future lookup. Existing opaque leases remain valid.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_retire_entry(
        raw_context: *mut c_void,
        entry_id: u64,
    ) -> i32 {
        if raw_context.is_null() || entry_id == 0 {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.guest_buffers.retire_entry(entry_id) {
            Ok(()) => STATUS_OK,
            Err(_) => STATUS_STALE_ALLOCATION,
        }
    }

    /// Retire all cache ranges owned by one guest allocation generation.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_retire_allocation(
        raw_context: *mut c_void,
        key: *const PeanutsRustGuestBufferCacheKey,
        output_retired_count: *mut usize,
    ) -> i32 {
        if raw_context.is_null() || key.is_null() || output_retired_count.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output_retired_count.write(0) };
        let Some(key) = (unsafe { key.read() }).internal() else {
            return STATUS_INVALID_ARGUMENT;
        };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.guest_buffers.retire_allocation(key) {
            Ok(ids) => {
                unsafe { output_retired_count.write(ids.len()) };
                STATUS_OK
            }
            Err(_) => STATUS_INVALID_ARGUMENT,
        }
    }

    /// Return whether a C++ cache entry has been superseded, evicted or
    /// invalidated by the authoritative Rust identity registry.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_is_retired(
        raw_context: *mut c_void,
        entry_id: u64,
        output_retired: *mut u32,
    ) -> i32 {
        if raw_context.is_null() || entry_id == 0 || output_retired.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output_retired.write(0) };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.guest_buffers.is_retired(entry_id) {
            Ok(retired) => {
                unsafe { output_retired.write(u32::from(retired)) };
                STATUS_OK
            }
            Err(_) => STATUS_STALE_ALLOCATION,
        }
    }

    /// Read one lease's CPU snapshot after the exact GPU-write fence is complete.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_read(
        raw_context: *mut c_void,
        lease: *const PeanutsRustGuestBufferCacheLease,
        offset: u64,
        output: *mut u8,
        output_size: usize,
    ) -> i32 {
        if raw_context.is_null() || lease.is_null() || output.is_null()
            || output_size == 0 || output_size > isize::MAX as usize
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let Some(lease) = (unsafe { lease.read() }).into() else {
            return STATUS_INVALID_ARGUMENT;
        };
        let record = match resolve_cache_lease(context, lease) {
            Ok(record) => record,
            Err(status) => return status,
        };
        let bytes = match context.manager.read_cpu(record.allocation, offset, output_size) {
            Ok(bytes) => bytes,
            Err(error) => return memory_error_status(error),
        };
        if bytes.len() != output_size {
            return STATUS_BACKEND_FAILURE;
        }
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), output, output_size) };
        STATUS_OK
    }

    /// Publish one submitted draw batch using only opaque lease tokens. The
    /// renderer calls this after vkQueueSubmit has succeeded.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_commit_submission(
        raw_context: *mut c_void,
        serial: u64,
        lease_tokens: *const u64,
        lease_count: usize,
    ) -> i32 {
        if raw_context.is_null() || serial == 0 || lease_tokens.is_null()
            || lease_count == 0 || lease_count > MAX_SUBMISSION_RESOURCES
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let tokens = unsafe { slice::from_raw_parts(lease_tokens, lease_count) };
        let mut seen = BTreeSet::new();
        let mut resource_ids = Vec::new();
        let mut writes = Vec::new();
        if resource_ids.try_reserve_exact(lease_count).is_err()
            || writes.try_reserve_exact(lease_count).is_err()
        {
            return STATUS_BACKEND_FAILURE;
        }
        for token in tokens {
            if *token == 0 || !seen.insert(*token) {
                return STATUS_INVALID_ARGUMENT;
            }
            let record = match context.guest_buffers.resolve_lease(*token) {
                Ok(record) => record,
                Err(_) => return STATUS_STALE_ALLOCATION,
            };
            resource_ids.push(record.allocation.resource_id);
            if record.allocation.access != ResourceAccess::ReadOnly {
                writes.push(record.allocation.resource_id);
            }
        }
        resource_ids.sort_unstable();
        writes.sort_unstable();
        let submission = PreparedGpuSubmission {
            serial,
            frame_sequence: serial,
            kind: GpuWorkKind::Draw,
            command_count: 1,
            resource_ids,
        };
        if let Err(error) = context.manager.prepare_submission(&submission, &writes) {
            return memory_error_status(error);
        }
        match context.manager.commit_submission(serial) {
            Ok(()) => STATUS_OK,
            Err(error) => {
                let _ = context.manager.cancel_submission(serial);
                memory_error_status(error)
            }
        }
    }

    /// Retire a lease only after its C++ shared_ptr and renderer fence watermark
    /// permit destruction. On failure the token remains valid for retry.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_guest_buffer_cache_release(
        raw_context: *mut c_void,
        lease: *const PeanutsRustGuestBufferCacheLease,
    ) -> i32 {
        if raw_context.is_null() || lease.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let lease = unsafe { lease.read() };
        let record = match resolve_cache_lease(context, lease) {
            Ok(record) => record,
            Err(status) => return status,
        };
        match context.manager.release(record.allocation) {
            Ok(()) => match context.guest_buffers.release_lease(
                lease.lease_token, lease.entry_id) {
                Ok(_) => STATUS_OK,
                Err(_) => STATUS_BACKEND_FAILURE,
            },
            Err(error) => memory_error_status(error),
        }
    }

    /// Upload immutable snapshot bytes into a Rust-owned VkBuffer allocated
    /// from the renderer's existing VkDevice. Output is zeroed on failure.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_allocate(
        raw_context: *mut c_void,
        bytes: *const u8,
        byte_len: u64,
        alignment: u64,
        access: u8,
        output: *mut PeanutsRustGpuAllocation,
    ) -> i32 {
        if output.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output.write(PeanutsRustGpuAllocation::default()) };
        if raw_context.is_null()
            || bytes.is_null()
            || byte_len == 0
            || byte_len > MAX_SINGLE_BUFFER_BYTES
            || byte_len > isize::MAX as u64
            || alignment == 0
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(access) = access_from_abi(access) else {
            return STATUS_INVALID_ARGUMENT;
        };
        let Some(byte_len_usize) = usize::try_from(byte_len).ok() else {
            return STATUS_INVALID_ARGUMENT;
        };
        // SAFETY: caller owns a readable byte slice of exactly byte_len bytes
        // for this synchronous call; data is copied before the function returns.
        let input = unsafe { slice::from_raw_parts(bytes, byte_len_usize) };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };

        let identity = match context.manager.allocate(byte_len, alignment, access) {
            Ok(identity) => identity,
            Err(_) => return STATUS_BACKEND_FAILURE,
        };
        let operation = (|| {
            context.manager.write_cpu(identity, 0, input)
                .map_err(memory_error_status)?;
            context.manager.flush_cpu_writes(identity, 0, byte_len)
                .map_err(memory_error_status)?;
            let (buffer_handle, allocation_size) = context.manager
                .native_resource_info(identity)
                .map_err(memory_error_status)?
                .ok_or(STATUS_BACKEND_FAILURE)?;
            if buffer_handle == 0 || allocation_size < byte_len {
                return Err(STATUS_BACKEND_FAILURE);
            }
            Ok((buffer_handle, allocation_size))
        })();

        match operation {
            Ok((buffer_handle, allocation_size)) => {
                unsafe {
                    output.write(PeanutsRustGpuAllocation {
                        abi_version: RUST_GPU_MEMORY_ABI_VERSION,
                        status: STATUS_OK,
                        resource_id: identity.resource_id,
                        gpu_virtual_address: identity.gpu_virtual_address,
                        byte_len: identity.byte_len,
                        allocation_size,
                        generation: identity.generation,
                        access: identity.access as u8,
                        reserved: [0; 3],
                        buffer_handle,
                    });
                }
                STATUS_OK
            }
            Err(status) => {
                let _ = context.manager.release(identity);
                status
            }
        }
    }

    /// Copy CPU-visible bytes from an allocation after Rust has verified
    /// the generation, native buffer handle, and GPU-write completion state.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_read(
        raw_context: *mut c_void,
        allocation: *const PeanutsRustGpuAllocation,
        offset: u64,
        output: *mut u8,
        output_size: usize,
    ) -> i32 {
        if raw_context.is_null() || allocation.is_null() || output.is_null()
            || output_size == 0 || output_size > isize::MAX as usize
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let info = unsafe { allocation.read() };
        if info.abi_version != RUST_GPU_MEMORY_ABI_VERSION || info.status != STATUS_OK {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(identity) = info.identity() else {
            return STATUS_INVALID_ARGUMENT;
        };
        match context.manager.native_resource_info(identity) {
            Ok(Some(native)) if native == (info.buffer_handle, info.allocation_size) => {}
            Ok(_) | Err(_) => return STATUS_STALE_ALLOCATION,
        }
        let bytes = match context.manager.read_cpu(identity, offset, output_size) {
            Ok(bytes) => bytes,
            Err(error) => return memory_error_status(error),
        };
        if bytes.len() != output_size {
            return STATUS_BACKEND_FAILURE;
        }
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), output, output_size) };
        STATUS_OK
    }

    /// Pin all unique Rust backing allocations before the renderer submits a
    /// draw batch. The C++ shared_ptr leases remain the native-object owners.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_prepare_submission(
        raw_context: *mut c_void,
        serial: u64,
        resource_ids: *const u64,
        resource_count: usize,
        gpu_write_resource_ids: *const u64,
        gpu_write_count: usize,
    ) -> i32 {
        if raw_context.is_null()
            || serial == 0
            || resource_ids.is_null()
            || resource_count == 0
            || resource_count > MAX_SUBMISSION_RESOURCES
            || gpu_write_count > resource_count
            || (gpu_write_count != 0 && gpu_write_resource_ids.is_null())
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let input_ids = unsafe { slice::from_raw_parts(resource_ids, resource_count) };
        let mut owned_ids = Vec::new();
        if owned_ids.try_reserve_exact(resource_count).is_err() {
            return STATUS_BACKEND_FAILURE;
        }
        owned_ids.extend_from_slice(input_ids);
        let mut owned_writes = Vec::new();
        if owned_writes.try_reserve_exact(gpu_write_count).is_err() {
            return STATUS_BACKEND_FAILURE;
        }
        if gpu_write_count != 0 {
            let writes = unsafe {
                slice::from_raw_parts(gpu_write_resource_ids, gpu_write_count)
            };
            owned_writes.extend_from_slice(writes);
        }
        let submission = PreparedGpuSubmission {
            serial,
            frame_sequence: serial,
            kind: GpuWorkKind::Draw,
            command_count: 1,
            resource_ids: owned_ids,
        };
        match context.manager.prepare_submission(&submission, &owned_writes) {
            Ok(()) => STATUS_OK,
            Err(error) => memory_error_status(error),
        }
    }

    /// Commit Rust pins only after vkQueueSubmit succeeds.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_commit_submission(
        raw_context: *mut c_void,
        serial: u64,
    ) -> i32 {
        if raw_context.is_null() || serial == 0 {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.manager.commit_submission(serial) {
            Ok(()) => STATUS_OK,
            Err(error) => memory_error_status(error),
        }
    }

    /// Roll back a prepared Rust reservation when the Vulkan queue rejects work.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_cancel_submission(
        raw_context: *mut c_void,
        serial: u64,
        output_completed_watermark: *mut u64,
    ) -> i32 {
        if raw_context.is_null() || serial == 0 || output_completed_watermark.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output_completed_watermark.write(0) };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.manager.cancel_submission(serial) {
            Ok(watermark) => {
                unsafe { output_completed_watermark.write(watermark) };
                STATUS_OK
            }
            Err(error) => memory_error_status(error),
        }
    }

    /// Retire one exact Rust submission fence. The manager returns its
    /// contiguous completion watermark, not merely the supplied serial.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_complete_submission(
        raw_context: *mut c_void,
        serial: u64,
        output_completed_watermark: *mut u64,
    ) -> i32 {
        if raw_context.is_null() || serial == 0 || output_completed_watermark.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output_completed_watermark.write(0) };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.manager.complete_submission(serial) {
            Ok(watermark) => {
                unsafe { output_completed_watermark.write(watermark) };
                STATUS_OK
            }
            Err(error) => memory_error_status(error),
        }
    }

    /// Complete all Rust submission pins after the C++ renderer has confirmed
    /// vkDeviceWaitIdle successfully.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_complete_all_after_device_idle(
        raw_context: *mut c_void,
        output_completed_watermark: *mut u64,
    ) -> i32 {
        if raw_context.is_null() || output_completed_watermark.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output_completed_watermark.write(0) };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        match context.manager.complete_all_after_device_idle() {
            Ok(watermark) => {
                unsafe { output_completed_watermark.write(watermark) };
                STATUS_OK
            }
            Err(error) => memory_error_status(error),
        }
    }

    /// Destroy all Rust-owned Vulkan backings after the caller successfully
    /// waited for vkDeviceWaitIdle. This runs before the borrowed VkDevice dies.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_context_abandon_after_device_idle(
        raw_context: *mut c_void,
    ) -> i32 {
        if raw_context.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        let mut context = unsafe { Box::from_raw(raw_context.cast::<RustGpuMemoryContext>()) };
        context.manager.abandon_backings_for_device_teardown();
        drop(context);
        STATUS_OK
    }

    /// Detach without issuing Vulkan calls after the device is lost. Native
    /// allocations are left for vkDestroyDevice to reclaim.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_context_abandon_after_device_loss(
        raw_context: *mut c_void,
    ) -> i32 {
        if raw_context.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        let mut context = unsafe { Box::from_raw(raw_context.cast::<RustGpuMemoryContext>()) };
        context.manager.forget_backings_after_device_loss();
        drop(context);
        STATUS_OK
    }

    /// Release an allocation after its C++ lease has been retired by the
    /// matching Vulkan fence. Rust additionally rejects stale identities and
    /// resources retained by Rust-tracked prepared/submitted work.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_release(
        raw_context: *mut c_void,
        allocation: *const PeanutsRustGpuAllocation,
    ) -> i32 {
        if raw_context.is_null() || allocation.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let info = unsafe { allocation.read() };
        if info.abi_version != RUST_GPU_MEMORY_ABI_VERSION
            || info.status != STATUS_OK
            || info.reserved != [0; 3]
            || info.buffer_handle == 0
            || info.allocation_size < info.byte_len
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(identity) = info.identity() else {
            return STATUS_INVALID_ARGUMENT;
        };
        // Verify the full opaque handle/requirement-size tuple against the
        // manager's live backing before accepting a copied or corrupted token.
        match context.manager.native_resource_info(identity) {
            Ok(Some(native)) if native == (info.buffer_handle, info.allocation_size) => {}
            Ok(_) | Err(_) => return STATUS_STALE_ALLOCATION,
        }
        match context.manager.release(identity) {
            Ok(()) => STATUS_OK,
            Err(error) => memory_error_status(error),
        }
    }

    /// Refuse destruction until every backing and queue pin is retired.
    /// The raw VkDevice remains the C++ renderer's responsibility.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_context_destroy(
        raw_context: *mut c_void,
    ) -> i32 {
        if raw_context.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let stats = context.manager.stats();
        if stats.allocation_count != 0
            || stats.prepared_submission_count != 0
            || stats.submitted_resource_references != 0
            || !context.guest_buffers.is_empty()
        {
            return STATUS_CONTEXT_BUSY;
        }
        let context = unsafe { Box::from_raw(raw_context.cast::<RustGpuMemoryContext>()) };
        drop(context);
        STATUS_OK
    }
}

#[cfg(target_os = "android")]
pub use android::{
    peanuts_rust_guest_buffer_cache_allocate,
    peanuts_rust_guest_buffer_cache_commit_submission,
    peanuts_rust_guest_buffer_cache_is_retired,
    peanuts_rust_guest_buffer_cache_lookup,
    peanuts_rust_guest_buffer_cache_read,
    peanuts_rust_guest_buffer_cache_release,
    peanuts_rust_guest_buffer_cache_retire_allocation,
    peanuts_rust_guest_buffer_cache_retire_entry,
    peanuts_rust_gpu_memory_allocate,
    peanuts_rust_gpu_memory_cancel_submission,
    peanuts_rust_gpu_memory_commit_submission,
    peanuts_rust_gpu_memory_complete_all_after_device_idle,
    peanuts_rust_gpu_memory_complete_submission,
    peanuts_rust_gpu_memory_context_abandon_after_device_idle,
    peanuts_rust_gpu_memory_context_abandon_after_device_loss,
    peanuts_rust_gpu_memory_context_create,
    peanuts_rust_gpu_memory_context_destroy,
    peanuts_rust_gpu_memory_prepare_submission,
    peanuts_rust_gpu_memory_read,
    peanuts_rust_gpu_memory_release,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocation_ffi_layout_matches_arm64_c_header() {
        assert!(abi_self_check());
    }

    fn valid_allocation() -> PeanutsRustGpuAllocation {
        PeanutsRustGpuAllocation {
            abi_version: RUST_GPU_MEMORY_ABI_VERSION,
            status: 0,
            resource_id: 1,
            gpu_virtual_address: 0x4000_0000,
            byte_len: 0x1000,
            allocation_size: 0x1000,
            generation: 1,
            access: 0,
            reserved: [0; 3],
            buffer_handle: 0x1234,
        }
    }

    #[test]
    fn invalid_access_byte_cannot_construct_a_gpu_identity() {
        let mut allocation = valid_allocation();
        allocation.access = 3;
        assert_eq!(allocation.identity(), None);
    }

    #[test]
    fn forged_handle_reserved_bytes_and_short_backing_are_rejected() {
        let mut allocation = valid_allocation();
        allocation.buffer_handle = 0;
        assert_eq!(allocation.identity(), None);

        allocation = valid_allocation();
        allocation.reserved[1] = 1;
        assert_eq!(allocation.identity(), None);

        allocation = valid_allocation();
        allocation.allocation_size = allocation.byte_len - 1;
        assert_eq!(allocation.identity(), None);
    }
}
