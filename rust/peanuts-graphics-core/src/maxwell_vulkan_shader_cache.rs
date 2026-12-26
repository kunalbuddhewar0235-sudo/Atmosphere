//! Device-scoped, in-memory cache for validated SPIR-V shader modules.
//!
//! Keys use a versioned SHA-256 digest. Cache hits also compare the complete
//! word stream, so a digest collision cannot return a different module.
//! Driver handles are never persisted or shared across devices.

use crate::maxwell_shader_spirv::{SpirvShaderModule, SpirvEmitError};
use crate::maxwell_vulkan_shader::{
    OwnedVulkanShaderModule, PfnVkCreateShaderModule, PfnVkDestroyShaderModule,
    VkDevice, VkShaderModule, VulkanShaderModuleError,
};
use crate::sha256::Sha256;
use crate::memory_pools::{reserve_active_memory_pool, MemoryPoolKind, MemoryPoolLease};
use core::marker::PhantomData;

const CACHE_KEY_SCHEMA: u32 = 1;

struct Entry {
    digest: [u8; 32],
    words: Vec<u32>,
    module: OwnedVulkanShaderModule,
    _pool_lease: Option<MemoryPoolLease>,
}

/// Owns shader modules created for exactly one Vulkan device.
///
/// # Safety
/// The device and dispatch pointers must remain valid until this cache is
/// dropped. Clear or drop the cache before destroying the device.
pub struct DeviceShaderModuleCache {
    device: VkDevice,
    create: PfnVkCreateShaderModule,
    destroy: PfnVkDestroyShaderModule,
    entries: Vec<Entry>,
    _not_send_or_sync: PhantomData<*mut ()>,
}

impl DeviceShaderModuleCache {
    /// # Safety
    /// The device and both function pointers must belong to the same live
    /// device dispatch table and outlive this cache.
    pub unsafe fn new(
        device: VkDevice,
        create: PfnVkCreateShaderModule,
        destroy: PfnVkDestroyShaderModule,
    ) -> Result<Self, VulkanShaderModuleError> {
        if device.is_null() {
            return Err(VulkanShaderModuleError::NullDevice);
        }
        Ok(Self {
            device,
            create,
            destroy,
            entries: Vec::new(),
            _not_send_or_sync: PhantomData,
        })
    }

    /// Returns a cache-owned handle. It becomes invalid when clear or Drop
    /// destroys the cached module. The caller must not destroy this handle.
    pub fn get_or_create(
        &mut self,
        spirv: &SpirvShaderModule,
    ) -> Result<VkShaderModule, VulkanShaderModuleError> {
        spirv.validate().map_err(VulkanShaderModuleError::InvalidSpirv)?;
        let words = spirv.words();
        if words.is_empty() {
            return Err(VulkanShaderModuleError::InvalidSpirv(SpirvEmitError::InvalidHeader));
        }
        let digest = Self::digest_words(words);
        if let Some(entry) = self.entries.iter().find(|entry| {
            entry.digest == digest && entry.words.as_slice() == words
        }) {
            return Ok(entry.module.raw_handle());
        }

        let cache_bytes = words.len().checked_mul(core::mem::size_of::<u32>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(VulkanShaderModuleError::CacheAllocationFailure)?;
        let pool_lease = reserve_active_memory_pool(
            MemoryPoolKind::System,
            cache_bytes,
        ).map_err(VulkanShaderModuleError::MemoryPool)?;
        let mut stored_words = Vec::new();
        stored_words.try_reserve_exact(words.len())
            .map_err(|_| VulkanShaderModuleError::CacheAllocationFailure)?;
        stored_words.extend_from_slice(words);
        self.entries.try_reserve(1)
            .map_err(|_| VulkanShaderModuleError::CacheAllocationFailure)?;

        let module = unsafe {
            OwnedVulkanShaderModule::create(self.device, self.create, self.destroy, spirv)?
        };
        let handle = module.raw_handle();
        self.entries.push(Entry {
            digest,
            words: stored_words,
            module,
            _pool_lease: pool_lease,
        });
        Ok(handle)
    }

    /// Destroys all cached modules. The originating device must still be live.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize { self.entries.len() }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    fn digest_words(words: &[u32]) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(&CACHE_KEY_SCHEMA.to_le_bytes());
        hash.update(&(words.len() as u64).to_le_bytes());
        for word in words { hash.update(&word.to_le_bytes()); }
        hash.finalize()
    }
}

pub fn abi_self_check() -> bool {
    CACHE_KEY_SCHEMA == 1
        && core::mem::size_of::<[u8; 32]>() == 32
        && core::mem::size_of::<usize>() == core::mem::size_of::<*mut ()>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maxwell_shader_spirv::emit_sm53_fadd_spirv;
    use crate::maxwell_sm53_fadd::{lower_sm53_fadd_compute_program, MaxwellSm53FAddOptions};
    use crate::maxwell_vulkan_shader::{VkResult, VkShaderModuleCreateInfo, VK_SUCCESS};
    use core::ffi::c_void;
    use core::sync::atomic::{AtomicUsize, Ordering};

    static CREATE_COUNT: AtomicUsize = AtomicUsize::new(0);
    static DESTROY_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn fake_create(
        device: VkDevice, info: *const VkShaderModuleCreateInfo,
        allocator: *const c_void, output: *mut VkShaderModule,
    ) -> VkResult {
        assert!(!device.is_null());
        assert!(allocator.is_null());
        assert!(!unsafe { &*info }.p_code.is_null());
        CREATE_COUNT.fetch_add(1, Ordering::SeqCst);
        unsafe { *output = 0x2345usize as VkShaderModule; }
        VK_SUCCESS
    }

    unsafe extern "system" fn fake_destroy(
        device: VkDevice, module: VkShaderModule, allocator: *const c_void,
    ) {
        assert!(!device.is_null());
        assert_eq!(module as usize, 0x2345);
        assert!(allocator.is_null());
        DESTROY_COUNT.fetch_add(1, Ordering::SeqCst);
    }

    fn fixture() -> SpirvShaderModule {
        let bytes = [
            0xaaaa_0000_0000_0000u64, 0x5c58_0000_0020_0003u64,
        ].iter().flat_map(|word| word.to_le_bytes()).collect::<Vec<_>>();
        let lowered = lower_sm53_fadd_compute_program(
            &bytes, MaxwellSm53FAddOptions::default(),
        ).unwrap();
        emit_sm53_fadd_spirv(&lowered).unwrap()
    }

    #[test]
    fn identical_spirv_reuses_one_module_until_clear() {
        CREATE_COUNT.store(0, Ordering::SeqCst);
        DESTROY_COUNT.store(0, Ordering::SeqCst);
        let mut cache = unsafe {
            DeviceShaderModuleCache::new(1usize as VkDevice, fake_create, fake_destroy).unwrap()
        };
        let shader = fixture();
        let first = cache.get_or_create(&shader).unwrap();
        let second = cache.get_or_create(&shader).unwrap();
        assert_eq!(first, second);
        assert_eq!(cache.len(), 1);
        assert_eq!(CREATE_COUNT.load(Ordering::SeqCst), 1);
        assert_eq!(DESTROY_COUNT.load(Ordering::SeqCst), 0);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(DESTROY_COUNT.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn rejects_null_device() {
        assert!(matches!(
            unsafe { DeviceShaderModuleCache::new(core::ptr::null_mut(), fake_create, fake_destroy) },
            Err(VulkanShaderModuleError::NullDevice)
        ));
    }

    #[test]
    fn digest_is_content_sensitive_and_order_sensitive() {
        assert_ne!(DeviceShaderModuleCache::digest_words(&[1, 2]), DeviceShaderModuleCache::digest_words(&[1, 3]));
        assert_ne!(DeviceShaderModuleCache::digest_words(&[1, 2]), DeviceShaderModuleCache::digest_words(&[2, 1]));
    }
}
