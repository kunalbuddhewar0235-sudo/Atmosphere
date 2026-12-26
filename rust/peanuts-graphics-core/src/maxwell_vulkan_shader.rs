//! Narrow Vulkan loader ABI for creating a VkShaderModule from the SM53 SPIR-V slice.
//!
//! The caller supplies device and function pointers obtained from its Vulkan
//! loader. This module does not create descriptor layouts, pipelines, queues,
//! swapchains, or perform a dispatch. It keeps Vulkan handle ownership explicit.

use crate::maxwell_shader_spirv::{SpirvEmitError, SpirvShaderModule};
use crate::memory_pools::{
    reserve_active_memory_pool, MemoryPoolError, MemoryPoolKind, MemoryPoolLease,
};
use core::ffi::c_void;
use core::ptr;

pub type VkDevice = *mut c_void;
pub type VkShaderModule = *mut c_void;
pub type VkResult = i32;

pub const VK_SUCCESS: VkResult = 0;
pub const VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO: u32 = 16;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VkShaderModuleCreateInfo {
    pub s_type: u32,
    pub p_next: *const c_void,
    pub flags: u32,
    pub code_size: usize,
    pub p_code: *const u32,
}

pub type PfnVkCreateShaderModule = unsafe extern "system" fn(
    device: VkDevice,
    create_info: *const VkShaderModuleCreateInfo,
    allocator: *const c_void,
    shader_module: *mut VkShaderModule,
) -> VkResult;

pub type PfnVkDestroyShaderModule = unsafe extern "system" fn(
    device: VkDevice,
    shader_module: VkShaderModule,
    allocator: *const c_void,
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VulkanShaderModuleError {
    NullDevice,
    InvalidSpirv(SpirvEmitError),
    DriverError(VkResult),
    NullShaderModule,
    MemoryPool(MemoryPoolError),
    CacheAllocationFailure,
}

/// Creates a Vulkan shader module. The supplied VkDevice and PFN must belong to
/// the same live VkDevice/instance dispatch table. The returned handle is owned
/// by the caller and must be destroyed before its device is destroyed.
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe fn create_vulkan_shader_module(
    device: VkDevice,
    create_shader_module: PfnVkCreateShaderModule,
    spirv: &SpirvShaderModule,
) -> Result<VkShaderModule, VulkanShaderModuleError> {
    if device.is_null() {
        return Err(VulkanShaderModuleError::NullDevice);
    }
    spirv
        .validate()
        .map_err(VulkanShaderModuleError::InvalidSpirv)?;
    let words = spirv.words();
    if words.is_empty() {
        return Err(VulkanShaderModuleError::InvalidSpirv(
            SpirvEmitError::InvalidHeader,
        ));
    }

    let create_info = VkShaderModuleCreateInfo {
        s_type: VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        code_size: core::mem::size_of_val(words),
        p_code: words.as_ptr(),
    };
    let mut shader_module: VkShaderModule = ptr::null_mut();
    let result = unsafe {
        create_shader_module(
            device,
            &create_info,
            ptr::null(),
            &mut shader_module,
        )
    };
    if result != VK_SUCCESS {
        return Err(VulkanShaderModuleError::DriverError(result));
    }
    if shader_module.is_null() {
        return Err(VulkanShaderModuleError::NullShaderModule);
    }
    Ok(shader_module)
}

/// Destroys a shader module created by create_vulkan_shader_module.
/// A null handle is ignored; the device must still be live for non-null handles.
/// # Safety
/// Every non-null pointer must be correctly aligned and valid for its
/// declared read or write extent for the duration of the call. Opaque
/// handles must refer to live objects created by the matching API, and
/// mutable output ranges must not alias concurrently accessed state.
pub unsafe fn destroy_vulkan_shader_module(
    device: VkDevice,
    destroy_shader_module: PfnVkDestroyShaderModule,
    shader_module: VkShaderModule,
) {
    if !device.is_null() && !shader_module.is_null() {
        unsafe {
            destroy_shader_module(device, shader_module, ptr::null());
        }
    }
}

/// RAII owner for a Vulkan shader module.
///
/// # Safety
/// The device and destroy function must remain valid until this value is
/// dropped. The owner is intentionally not Clone or Copy; dropping it invokes
/// the matching Vulkan destroy function exactly once.
pub struct OwnedVulkanShaderModule {
    device: VkDevice,
    handle: VkShaderModule,
    destroy: PfnVkDestroyShaderModule,
    /// Accounts the SPIR-V payload retained for this device shader object.
    /// Vulkan driver-private compilation storage is opaque and cannot be measured.
    _pool_lease: Option<MemoryPoolLease>,
    _not_send_or_sync: core::marker::PhantomData<*mut ()>,
}

impl OwnedVulkanShaderModule {
    /// Creates a shader module and binds its destruction to this owner.
    ///
    /// # Safety
    /// The device and both function pointers must come from the same live
    /// Vulkan device dispatch table and the device must outlive the returned
    /// owner. The caller must ensure destruction occurs on a permitted thread.
    pub unsafe fn create(
        device: VkDevice,
        create_shader_module: PfnVkCreateShaderModule,
        destroy_shader_module: PfnVkDestroyShaderModule,
        spirv: &SpirvShaderModule,
    ) -> Result<Self, VulkanShaderModuleError> {
        spirv.validate().map_err(VulkanShaderModuleError::InvalidSpirv)?;
        let payload_bytes = core::mem::size_of_val(spirv.words()) as u64;
        let pool_lease = reserve_active_memory_pool(MemoryPoolKind::Application, payload_bytes)
            .map_err(VulkanShaderModuleError::MemoryPool)?;
        let handle = unsafe { create_vulkan_shader_module(device, create_shader_module, spirv)? };
        Ok(Self {
            device,
            handle,
            destroy: destroy_shader_module,
            _pool_lease: pool_lease,
            _not_send_or_sync: core::marker::PhantomData,
        })
    }

    pub fn raw_handle(&self) -> VkShaderModule {
        self.handle
    }
}

impl Drop for OwnedVulkanShaderModule {
    fn drop(&mut self) {
        unsafe { destroy_vulkan_shader_module(self.device, self.destroy, self.handle) };
        self.handle = ptr::null_mut();
    }
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<VkShaderModuleCreateInfo>() == 40
        && core::mem::align_of::<VkShaderModuleCreateInfo>() == 8
        && VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO == 16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_shader_spirv::{emit_sm53_fadd_spirv, SpirvShaderModule};
    use crate::maxwell_sm53_fadd::{lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions};
    use core::sync::atomic::{AtomicUsize, Ordering};

    static DESTROYED: AtomicUsize = AtomicUsize::new(0);
    static OWNED_DESTROYED: AtomicUsize = AtomicUsize::new(0);
    static OWNED_DESTROY_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn fake_create(
        device: VkDevice,
        info: *const VkShaderModuleCreateInfo,
        allocator: *const c_void,
        output: *mut VkShaderModule,
    ) -> VkResult {
        assert!(!device.is_null());
        assert!(allocator.is_null());
        let info = unsafe { &*info };
        assert_eq!(info.s_type, VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO);
        assert!(info.p_next.is_null());
        assert_eq!(info.flags, 0);
        assert!(info.code_size >= 20);
        assert_eq!(info.code_size % 4, 0);
        assert!(!info.p_code.is_null());
        assert_eq!(unsafe { *info.p_code }, 0x0723_0203);
        unsafe { *output = 0x1234_5678usize as VkShaderModule };
        VK_SUCCESS
    }

    unsafe extern "system" fn fake_create_failure(
        _device: VkDevice,
        _info: *const VkShaderModuleCreateInfo,
        _allocator: *const c_void,
        _output: *mut VkShaderModule,
    ) -> VkResult {
        -3
    }

    unsafe extern "system" fn fake_create_null_handle(
        _device: VkDevice,
        _info: *const VkShaderModuleCreateInfo,
        _allocator: *const c_void,
        output: *mut VkShaderModule,
    ) -> VkResult {
        unsafe { *output = ptr::null_mut() };
        VK_SUCCESS
    }

    unsafe extern "system" fn fake_destroy(
        device: VkDevice,
        shader_module: VkShaderModule,
        allocator: *const c_void,
    ) {
        assert!(!device.is_null());
        assert!(allocator.is_null());
        DESTROYED.store(shader_module as usize, Ordering::Relaxed);
    }

    unsafe extern "system" fn fake_destroy_owned(
        device: VkDevice,
        shader_module: VkShaderModule,
        allocator: *const c_void,
    ) {
        assert!(!device.is_null());
        assert!(allocator.is_null());
        OWNED_DESTROYED.store(shader_module as usize, Ordering::Relaxed);
        OWNED_DESTROY_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    fn valid_fixture() -> SpirvShaderModule {
        let words: [u64; 2] = [
            0xaaaa_0000_0000_0000,
            0x5c58_0000_0020_0003,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let module = lower_sm53_fadd_compute_program(
            &bytes,
            MaxwellSm53FAddOptions::default(),
        )
        .unwrap();
        emit_sm53_fadd_spirv(&module).unwrap()
    }

    #[test]
    fn passes_a_validated_spirv_word_buffer_to_the_vulkan_abi() {
        let device = 1usize as VkDevice;
        let shader = unsafe {
            create_vulkan_shader_module(device, fake_create, &valid_fixture()).unwrap()
        };
        assert_eq!(shader as usize, 0x1234_5678);
        unsafe { destroy_vulkan_shader_module(device, fake_destroy, shader) };
        assert_eq!(DESTROYED.load(Ordering::Relaxed), shader as usize);
    }

    #[test]
    fn rejects_null_device_and_invalid_spirv_before_driver_call() {
        assert_eq!(
            unsafe { create_vulkan_shader_module(ptr::null_mut(), fake_create, &valid_fixture()) },
            Err(VulkanShaderModuleError::NullDevice)
        );
        let invalid = SpirvShaderModule {
            words: vec![0; 5],
            batch_lane_count: None,
        };
        assert!(matches!(
            unsafe { create_vulkan_shader_module(1usize as VkDevice, fake_create, &invalid) },
            Err(VulkanShaderModuleError::InvalidSpirv(_))
        ));
    }

    #[test]
    fn propagates_driver_error_and_rejects_success_with_null_handle() {
        let device = 1usize as VkDevice;
        assert_eq!(
            unsafe { create_vulkan_shader_module(device, fake_create_failure, &valid_fixture()) },
            Err(VulkanShaderModuleError::DriverError(-3))
        );
        assert_eq!(
            unsafe { create_vulkan_shader_module(device, fake_create_null_handle, &valid_fixture()) },
            Err(VulkanShaderModuleError::NullShaderModule)
        );
    }

    #[test]
    fn owned_shader_module_destroys_exactly_once_on_drop() {
        let device = 1usize as VkDevice;
        OWNED_DESTROYED.store(0, Ordering::Relaxed);
        OWNED_DESTROY_COUNT.store(0, Ordering::Relaxed);
        let shader = unsafe {
            OwnedVulkanShaderModule::create(
                device,
                fake_create,
                fake_destroy_owned,
                &valid_fixture(),
            )
            .unwrap()
        };
        assert_eq!(shader.raw_handle() as usize, 0x1234_5678);
        assert_eq!(OWNED_DESTROY_COUNT.load(Ordering::Relaxed), 0);
        drop(shader);
        assert_eq!(OWNED_DESTROYED.load(Ordering::Relaxed), 0x1234_5678);
        assert_eq!(OWNED_DESTROY_COUNT.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn abi_contract_is_stable() {
        assert!(abi_self_check());
    }
}
