//! Narrow C ABI for borrowing the existing renderer-owned Vulkan device.
//!
//! Rust imports function pointers for the caller's already-created VkInstance
//! and VkDevice. It never creates, destroys, or takes ownership of those
//! dispatchable handles. The returned VkBuffer is only for trusted renderer
//! code; guest code receives generation-qualified metadata, never raw handles.

use crate::parallel_runtime_contracts::GpuAllocationIdentity;

pub const RUST_GPU_MEMORY_ABI_VERSION: u32 = 1;

pub const RUST_GPU_MEMORY_RECLAMATION_ABI_VERSION: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeanutsRustGpuMemoryReclamationReport {
    pub abi_version: u32,
    pub status: i32,
    pub allocations_tested: u32,
    pub pool_blocks_before: u32,
    pub peak_pool_blocks: u32,
    pub pool_blocks_after: u32,
    pub pool_bytes_before: u64,
    pub peak_pool_bytes: u64,
    pub pool_bytes_after: u64,
    pub live_bytes_before: u64,
    pub live_bytes_after: u64,
}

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
}

/// Returns the exact bounded Vulkan shared-pool slack reserved by the Rust
/// allocator for a caller-supplied total GPU-memory budget. The Android cache
/// uses this value to keep its renderer-wide image/buffer ledger conservative.
#[no_mangle]
pub extern "C" fn peanuts_rust_gpu_memory_pool_reserve_for_budget(
    total_budget_bytes: u64,
) -> u64 {
    crate::ash_vulkan_memory::vulkan_memory_pool_reserve_for_budget(total_budget_bytes)
}

#[cfg(target_os = "android")]
mod android {
    use super::{
        PeanutsRustGpuAllocation, PeanutsRustGpuMemoryReclamationReport,
        RUST_GPU_MEMORY_ABI_VERSION, RUST_GPU_MEMORY_RECLAMATION_ABI_VERSION,
    };
    use crate::ash_vulkan_memory::{
        arm_next_vulkan_allocation_failure, AshVulkanBufferMemoryBackend,
        AshVulkanMemoryError, FallibleArc, VULKAN_ALLOC_FAILPOINT_MAX,
        create_ash_vulkan_tegra_gpu_memory_manager,
    };
    use crate::android_title_session::{
        copy_guest_gpu_memory_with_expected_identity, copy_guest_gpu_memory_with_revision,
        copy_guest_memory_with_revision, MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES,
    };
    use crate::parallel_runtime_contracts::{
        GpuWorkKind, PreparedGpuSubmission, ResourceAccess, MAX_SUBMISSION_RESOURCES,
    };
    use crate::tegra_gpu_memory::{GpuMemoryError, TegraGpuMemoryManager};
    use ash::{Device, Entry, Instance, vk};
    use std::alloc::{alloc, Layout};
    use std::ptr::NonNull;
    use ash::vk::Handle;
    use core::ffi::c_void;
    use core::ptr;
    use std::convert::TryFrom;
    use std::slice;

    const STATUS_OK: i32 = 0;
    const STATUS_INVALID_ARGUMENT: i32 = -1;
    const STATUS_CONTEXT_INVALID: i32 = -2;
    const STATUS_BACKEND_FAILURE: i32 = -3;
    const STATUS_STALE_ALLOCATION: i32 = -4;
    const STATUS_ALLOCATION_IN_USE: i32 = -5;
    const STATUS_CONTEXT_BUSY: i32 = -6;

    const DEFAULT_GPU_PAGE_SIZE: u32 = 0x1000;

    fn try_box_raw_with<T>(
        value: T,
        allocate: impl FnOnce(Layout) -> *mut u8,
    ) -> Result<*mut T, T> {
        let layout = Layout::new::<T>();
        let Some(pointer) = NonNull::new(allocate(layout).cast::<T>()) else {
            return Err(value);
        };
        // SAFETY: pointer is fresh and correctly aligned for T.
        unsafe { pointer.as_ptr().write(value) };
        Ok(pointer.as_ptr())
    }

    fn try_box_raw<T>(value: T) -> Result<*mut T, T> {
        try_box_raw_with(value, |layout| unsafe { alloc(layout) })
    }
    const MAX_SINGLE_BUFFER_BYTES: u64 = 256 * 1024 * 1024;

    /// The manager is dropped before the borrowed Ash dispatch tables.
    /// Vulkan objects themselves remain owned by the C++ renderer.
    struct RustGpuMemoryContext {
        manager: TegraGpuMemoryManager<AshVulkanBufferMemoryBackend>,
        _device: FallibleArc<Device>,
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
        // instance. It does not own or destroy the raw VkDevice. Its shared
        // control block is allocated fallibly so host OOM returns an FFI status.
        let device = match FallibleArc::try_new(unsafe {
            Device::load(instance.fp_v1_0(), device_handle)
        }) {
            Ok(device) => device,
            Err(_device) => return STATUS_BACKEND_FAILURE,
        };
        let manager = match create_ash_vulkan_tegra_gpu_memory_manager(
            FallibleArc::clone(&device),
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
            _device: device,
            _instance: instance,
            _entry: entry,
        };
        match try_box_raw(context) {
            Ok(pointer) => {
                unsafe { output_context.write(pointer.cast()) };
                STATUS_OK
            }
            Err(_context) => STATUS_BACKEND_FAILURE,
        }
    }

    /// Exercise real VkBuffer allocation, mapped writes/flush/readback, fragmented
    /// suballocation reuse and pool reclamation on the VkDevice borrowed by this context.
    /// The probe refuses to run while a prepared or submitted GPU workload exists.
    /// Arm one debug-build-only, one-shot failure in the production Ash Vulkan
    /// allocation path. The caller must use this only for a serialized device probe.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_inject_next_allocation_failure(
        raw_context: *mut c_void,
        failpoint: u32,
    ) -> i32 {
        if raw_context.is_null() || !cfg!(debug_assertions)
            || failpoint == 0 || failpoint > VULKAN_ALLOC_FAILPOINT_MAX
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let _ = context.manager.stats();
        if arm_next_vulkan_allocation_failure(failpoint) {
            STATUS_OK
        } else {
            STATUS_INVALID_ARGUMENT
        }
    }

    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_run_reclamation_test(
        raw_context: *mut c_void,
        output: *mut PeanutsRustGpuMemoryReclamationReport,
    ) -> i32 {
        if output.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe { output.write(PeanutsRustGpuMemoryReclamationReport::default()) };
        if raw_context.is_null() {
            unsafe {
                (*output).abi_version = RUST_GPU_MEMORY_RECLAMATION_ABI_VERSION;
                (*output).status = STATUS_INVALID_ARGUMENT;
            }
            return STATUS_INVALID_ARGUMENT;
        }
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let manager = &context.manager;
        let baseline = manager.stats();
        if baseline.prepared_submission_count != 0
            || baseline.submitted_resource_references != 0
        {
            unsafe {
                (*output).abi_version = RUST_GPU_MEMORY_RECLAMATION_ABI_VERSION;
                (*output).status = STATUS_CONTEXT_BUSY;
            }
            return STATUS_CONTEXT_BUSY;
        }
        let Some(pool_before) = manager.backing_pool_stats() else {
            unsafe {
                (*output).abi_version = RUST_GPU_MEMORY_RECLAMATION_ABI_VERSION;
                (*output).status = STATUS_BACKEND_FAILURE;
            }
            return STATUS_BACKEND_FAILURE;
        };

        const INITIAL_COUNT: usize = 8;
        const REPLACEMENT_COUNT: usize = 4;
        // Eight 1 MiB allocations force two new 4 MiB shared blocks. Half
        // are released and replaced by 512 KiB ranges to exercise fragmentation
        // before all test-only blocks are reclaimed to the baseline.
        const INITIAL_SIZE: u64 = 1024 * 1024;
        const REPLACEMENT_SIZE: u64 = 512 * 1024;
        const ALIGNMENT: u64 = 256;
        let mut allocations: Vec<Option<(crate::parallel_runtime_contracts::GpuAllocationIdentity, u64)>> =
            Vec::new();
        if allocations.try_reserve_exact(INITIAL_COUNT).is_err() {
            unsafe {
                (*output).abi_version = RUST_GPU_MEMORY_RECLAMATION_ABI_VERSION;
                (*output).status = STATUS_BACKEND_FAILURE;
            }
            return STATUS_BACKEND_FAILURE;
        }

        let mut peak_pool = pool_before;
        let mut operation_status = STATUS_OK;
        let operation = (|| -> Result<(), i32> {
            for index in 0..INITIAL_COUNT {
                let identity = manager.allocate(
                    INITIAL_SIZE, ALIGNMENT, ResourceAccess::ReadWrite,
                ).map_err(|_| STATUS_BACKEND_FAILURE)?;
                allocations.push(Some((identity, INITIAL_SIZE)));
                let payload = [0x30u8.wrapping_add(index as u8); 64];
                manager.write_cpu(identity, 0, &payload)
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                manager.flush_cpu_writes(identity, 0, payload.len() as u64)
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                let readback = manager.read_cpu(identity, 0, payload.len())
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                if readback.as_slice() != payload.as_slice() {
                    return Err(STATUS_BACKEND_FAILURE);
                }
                let (handle, native_size) = manager.require_native_resource_info(identity)
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                if handle == 0 || native_size < INITIAL_SIZE {
                    return Err(STATUS_BACKEND_FAILURE);
                }
                if let Some(stats) = manager.backing_pool_stats() {
                    peak_pool.block_count = peak_pool.block_count.max(stats.block_count);
                    peak_pool.allocated_bytes = peak_pool.allocated_bytes.max(stats.allocated_bytes);
                }
            }

            // Free alternating extents to create holes, then allocate smaller
            // extents that must reuse the fragmented pool partition.
            for index in (1..INITIAL_COUNT).step_by(2) {
                if let Some((identity, _)) = allocations[index] {
                    manager.release(identity).map_err(|_| STATUS_BACKEND_FAILURE)?;
                    allocations[index] = None;
                }
            }

            for index in 0..REPLACEMENT_COUNT {
                let identity = manager.allocate(
                    REPLACEMENT_SIZE, ALIGNMENT, ResourceAccess::ReadWrite,
                ).map_err(|_| STATUS_BACKEND_FAILURE)?;
                allocations[1 + index * 2] = Some((identity, REPLACEMENT_SIZE));
                let payload = [0xA0u8.wrapping_add(index as u8); 32];
                manager.write_cpu(identity, 0, &payload)
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                manager.flush_cpu_writes(identity, 0, payload.len() as u64)
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                let readback = manager.read_cpu(identity, 0, payload.len())
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                if readback.as_slice() != payload.as_slice() {
                    return Err(STATUS_BACKEND_FAILURE);
                }
                let (handle, native_size) = manager.require_native_resource_info(identity)
                    .map_err(|_| STATUS_BACKEND_FAILURE)?;
                if handle == 0 || native_size < REPLACEMENT_SIZE {
                    return Err(STATUS_BACKEND_FAILURE);
                }
                if let Some(stats) = manager.backing_pool_stats() {
                    peak_pool.block_count = peak_pool.block_count.max(stats.block_count);
                    peak_pool.allocated_bytes = peak_pool.allocated_bytes.max(stats.allocated_bytes);
                }
            }
            // A fully released block is reclaimed immediately. Check the recorded
            // high-water mark, not the current count after fragmentation/reuse.
            let observed_peak = manager.backing_pool_stats()
                .ok_or(STATUS_BACKEND_FAILURE)?;
            peak_pool.block_count = peak_pool.block_count.max(observed_peak.block_count);
            peak_pool.allocated_bytes = peak_pool.allocated_bytes.max(observed_peak.allocated_bytes);
            if peak_pool.block_count < pool_before.block_count.saturating_add(2)
                || peak_pool.allocated_bytes
                    < pool_before.allocated_bytes.saturating_add(2 * 4 * 1024 * 1024)
            {
                return Err(STATUS_BACKEND_FAILURE);
            }
            Ok(())
        })();

        if let Err(status) = operation {
            operation_status = status;
        }

        let mut cleanup_ok = true;
        for allocation in allocations.iter_mut() {
            if let Some((identity, _)) = *allocation {
                if manager.release(identity).is_ok() {
                    *allocation = None;
                } else {
                    cleanup_ok = false;
                }
            }
        }
        let after = manager.stats();
        let pool_after = manager.backing_pool_stats().unwrap_or_default();
        if !cleanup_ok
            || after.allocation_count != baseline.allocation_count
            || after.used_bytes != baseline.used_bytes
            || after.prepared_submission_count != baseline.prepared_submission_count
            || after.submitted_resource_references != baseline.submitted_resource_references
            || pool_after.block_count != pool_before.block_count
            || pool_after.allocated_bytes != pool_before.allocated_bytes
            || pool_after.idle_block_count != pool_before.idle_block_count
        {
            operation_status = STATUS_BACKEND_FAILURE;
        }

        let report = PeanutsRustGpuMemoryReclamationReport {
            abi_version: RUST_GPU_MEMORY_RECLAMATION_ABI_VERSION,
            status: operation_status,
            allocations_tested: (INITIAL_COUNT + REPLACEMENT_COUNT) as u32,
            pool_blocks_before: u32::try_from(pool_before.block_count).unwrap_or(u32::MAX),
            peak_pool_blocks: u32::try_from(peak_pool.block_count).unwrap_or(u32::MAX),
            pool_blocks_after: u32::try_from(pool_after.block_count).unwrap_or(u32::MAX),
            pool_bytes_before: pool_before.allocated_bytes,
            peak_pool_bytes: peak_pool.allocated_bytes,
            pool_bytes_after: pool_after.allocated_bytes,
            live_bytes_before: baseline.used_bytes,
            live_bytes_after: after.used_bytes,
        };
        unsafe { output.write(report) };
        operation_status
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

    /// Allocate a Rust-owned Vulkan buffer and copy a readable title-process
    /// range directly into its persistently mapped VkDeviceMemory. There is no
    /// intermediate snapshot Vec or C++ staging buffer.
    ///
    /// GuestMemory permission checks and content-revision capture execute while
    /// the title-session registry is locked. The Vulkan manager keeps the
    /// allocation dirty until the caller explicitly flushes/submits it.
    ///
    /// output and out_content_revision are cleared before validation.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_allocate_from_title_session(
        raw_context: *mut c_void,
        session_handle: u64,
        guest_address: u64,
        byte_len: u64,
        alignment: u64,
        access: u8,
        output: *mut PeanutsRustGpuAllocation,
        out_content_revision: *mut u64,
    ) -> i32 {
        if output.is_null() || out_content_revision.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe {
            output.write(PeanutsRustGpuAllocation::default());
            out_content_revision.write(0);
        }
        if raw_context.is_null()
            || byte_len == 0
            || byte_len > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES as u64
            || byte_len > MAX_SINGLE_BUFFER_BYTES
            || byte_len > isize::MAX as u64
            || alignment == 0
            || session_handle == 0
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(access) = access_from_abi(access) else {
            return STATUS_INVALID_ARGUMENT;
        };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let identity = match context.manager.allocate(byte_len, alignment, access) {
            Ok(identity) => identity,
            Err(error) => return memory_error_status(error),
        };

        let mut content_revision = 0u64;
        let source_result = context.manager.write_cpu_with(
            identity,
            0,
            byte_len,
            |destination| {
                match copy_guest_memory_with_revision(
                    session_handle,
                    guest_address,
                    destination,
                ) {
                    Ok(revision) if revision != 0 => {
                        content_revision = revision;
                        Ok(())
                    }
                    Ok(_) => Err(-11),
                    Err(status) => Err(status),
                }
            },
        );

        let write_status = match source_result {
            Ok(Ok(())) => STATUS_OK,
            Ok(Err(status)) => status,
            Err(error) => memory_error_status(error),
        };
        if write_status != STATUS_OK {
            let _ = context.manager.release(identity);
            return write_status;
        }

        let operation = (|| {
            context.manager.flush_cpu_writes(identity, 0, byte_len)
                .map_err(memory_error_status)?;
            let (buffer_handle, allocation_size) = context.manager
                .native_resource_info(identity)
                .map_err(memory_error_status)?
                .ok_or(STATUS_BACKEND_FAILURE)?;
            if buffer_handle == 0 || allocation_size < byte_len || content_revision == 0 {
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
                    out_content_revision.write(content_revision);
                }
                STATUS_OK
            }
            Err(status) => {
                let _ = context.manager.release(identity);
                status
            }
        }
    }

    /// Resolve a guest Tegra GPU VA through the title process's generation-safe
    /// GPU map, then copy the mapped GuestMemory bytes directly into a Rust-owned
    /// persistently mapped Vulkan allocation. This is the bridge used by the
    /// subsequent live Maxwell buffer-cache caller.
    #[no_mangle]
    pub unsafe extern "C" fn peanuts_rust_gpu_memory_allocate_from_title_gpu_va(
        raw_context: *mut c_void,
        session_handle: u64,
        guest_gpu_va: u64,
        expected_memory_handle: u32,
        expected_allocation_generation: u64,
        expected_allocation_offset: u64,
        byte_len: u64,
        alignment: u64,
        access: u8,
        output: *mut PeanutsRustGpuAllocation,
        out_content_revision: *mut u64,
    ) -> i32 {
        if output.is_null() || out_content_revision.is_null() {
            return STATUS_INVALID_ARGUMENT;
        }
        unsafe {
            output.write(PeanutsRustGpuAllocation::default());
            out_content_revision.write(0);
        }
        if raw_context.is_null()
            || session_handle == 0
            || guest_gpu_va == 0
            || expected_memory_handle == 0
            || expected_allocation_generation == 0
            || byte_len == 0
            || byte_len > MAXIMUM_TITLE_GPU_SNAPSHOT_BYTES as u64
            || byte_len > MAX_SINGLE_BUFFER_BYTES
            || byte_len > isize::MAX as u64
            || alignment == 0
        {
            return STATUS_INVALID_ARGUMENT;
        }
        let Some(access) = access_from_abi(access) else {
            return STATUS_INVALID_ARGUMENT;
        };
        let context = unsafe { &*raw_context.cast::<RustGpuMemoryContext>() };
        let identity = match context.manager.allocate(byte_len, alignment, access) {
            Ok(identity) => identity,
            Err(error) => return memory_error_status(error),
        };

        let mut content_revision = 0u64;
        let source_result = context.manager.write_cpu_with(
            identity,
            0,
            byte_len,
            |destination| {
                match copy_guest_gpu_memory_with_expected_identity(
                    session_handle,
                    guest_gpu_va,
                    crate::guest_gpu_memory_map::GuestGpuBufferIdentity {
                        memory_handle: expected_memory_handle,
                        allocation_generation: expected_allocation_generation,
                        allocation_offset: expected_allocation_offset,
                    },
                    destination,
                ) {
                    Ok(revision) if revision != 0 => {
                        content_revision = revision;
                        Ok(())
                    }
                    Ok(_) => Err(-11),
                    Err(status) => Err(status),
                }
            },
        );
        let write_status = match source_result {
            Ok(Ok(())) => STATUS_OK,
            Ok(Err(status)) => status,
            Err(error) => memory_error_status(error),
        };
        if write_status != STATUS_OK {
            let _ = context.manager.release(identity);
            return write_status;
        }

        let operation = (|| {
            context.manager.flush_cpu_writes(identity, 0, byte_len)
                .map_err(memory_error_status)?;
            let (buffer_handle, allocation_size) = context.manager
                .native_resource_info(identity)
                .map_err(memory_error_status)?
                .ok_or(STATUS_BACKEND_FAILURE)?;
            if buffer_handle == 0 || allocation_size < byte_len || content_revision == 0 {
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
                    out_content_revision.write(content_revision);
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
    peanuts_rust_gpu_memory_allocate,
    peanuts_rust_gpu_memory_allocate_from_title_session,
    peanuts_rust_gpu_memory_allocate_from_title_gpu_va,
    peanuts_rust_gpu_memory_cancel_submission,
    peanuts_rust_gpu_memory_commit_submission,
    peanuts_rust_gpu_memory_complete_all_after_device_idle,
    peanuts_rust_gpu_memory_complete_submission,
    peanuts_rust_gpu_memory_context_abandon_after_device_idle,
    peanuts_rust_gpu_memory_context_abandon_after_device_loss,
    peanuts_rust_gpu_memory_context_create,
    peanuts_rust_gpu_memory_context_destroy,
    peanuts_rust_gpu_memory_inject_next_allocation_failure,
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

    #[test]
    fn pool_reserve_ffi_matches_the_production_allocator_policy() {
        const MIB: u64 = 1024 * 1024;
        assert_eq!(peanuts_rust_gpu_memory_pool_reserve_for_budget(64 * MIB), 0);
        assert_eq!(peanuts_rust_gpu_memory_pool_reserve_for_budget(1024 * MIB), 32 * MIB);
        assert_eq!(peanuts_rust_gpu_memory_pool_reserve_for_budget(4 * 1024 * MIB), 64 * MIB);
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
