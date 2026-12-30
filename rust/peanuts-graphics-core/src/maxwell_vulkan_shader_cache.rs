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
use core::marker::PhantomData;

const CACHE_KEY_SCHEMA: u32 = 1;
pub const MAX_CACHED_SHADER_MODULES: usize = 256;
pub const MAX_CACHED_SPIRV_WORDS: usize = 4 * 1024 * 1024;
pub const MAX_SINGLE_SPIRV_WORDS: usize = MAX_CACHED_SPIRV_WORDS;

fn check_cache_capacity(
    entry_count: usize,
    cached_words: usize,
    incoming_words: usize,
) -> Result<usize, VulkanShaderModuleError> {
    if incoming_words == 0 || incoming_words > MAX_SINGLE_SPIRV_WORDS {
        return Err(VulkanShaderModuleError::ShaderTooLarge);
    }
    if entry_count >= MAX_CACHED_SHADER_MODULES {
        return Err(VulkanShaderModuleError::CacheFull);
    }
    let total = cached_words.checked_add(incoming_words)
        .ok_or(VulkanShaderModuleError::CacheFull)?;
    if total > MAX_CACHED_SPIRV_WORDS {
        return Err(VulkanShaderModuleError::CacheFull);
    }
    Ok(total)
}

struct Entry {
    digest: [u8; 32],
    words: Vec<u32>,
    module: OwnedVulkanShaderModule,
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
    cached_word_count: usize,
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
            cached_word_count: 0,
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
        let next_word_count = check_cache_capacity(
            self.entries.len(),
            self.cached_word_count,
            words.len(),
        )?;

        // Reserve both host-side containers and copy the SPIR-V before
        // creating a Vulkan handle. Allocation failure therefore cannot leak
        // a driver object or publish a partially cached entry.
        self.entries.try_reserve(1)
            .map_err(|_| VulkanShaderModuleError::AllocationFailure)?;
        let mut word_copy = Vec::new();
        word_copy.try_reserve_exact(words.len())
            .map_err(|_| VulkanShaderModuleError::AllocationFailure)?;
        word_copy.extend_from_slice(words);
        let module = unsafe {
            OwnedVulkanShaderModule::create(self.device, self.create, self.destroy, spirv)?
        };
        let handle = module.raw_handle();
        self.entries.push(Entry { digest, words: word_copy, module });
        self.cached_word_count = next_word_count;
        Ok(handle)
    }

    /// Destroys all cached modules. The originating device must still be live.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cached_word_count = 0;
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
    fn cache_capacity_is_bounded_by_entries_and_total_words() {
        assert_eq!(check_cache_capacity(0, 0, 1), Ok(1));
        assert_eq!(
            check_cache_capacity(MAX_CACHED_SHADER_MODULES, 0, 1),
            Err(VulkanShaderModuleError::CacheFull),
        );
        assert_eq!(
            check_cache_capacity(0, MAX_CACHED_SPIRV_WORDS, 1),
            Err(VulkanShaderModuleError::CacheFull),
        );
        assert_eq!(
            check_cache_capacity(0, 0, MAX_SINGLE_SPIRV_WORDS + 1),
            Err(VulkanShaderModuleError::ShaderTooLarge),
        );
        assert_eq!(
            check_cache_capacity(0, 0, MAX_CACHED_SPIRV_WORDS),
            Ok(MAX_CACHED_SPIRV_WORDS),
        );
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
