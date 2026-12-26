//! Bounded two-tier compression for cold, reconstructable runtime blobs.
//!
//! Tier 1 uses fast LZ4 blocks. Long-idle LZ4 entries may be recompressed with
//! Zstandard when the result is materially smaller. Entries are never evicted
//! silently: this store is backing storage, not a disposable cache. Callers
//! must keep CPU/GPU ownership and pin state authoritative before compressing.

use crate::memory_pools::{
    MemoryPoolError, MemoryPoolKind, MemoryPoolManager,
};
use std::collections::HashMap;

pub const MEMORY_COMPRESSION_ABI_VERSION: u32 = 1;
pub const MINIMUM_COMPRESSION_SAVINGS_BYTES: usize = 64;
pub const DEFAULT_ZSTD_LEVEL: i32 = 3;
pub const MINIMUM_COMPRESSION_SCRATCH_BYTES: u64 = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompressionTier {
    Lz4,
    Zstd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryCompressionError {
    CodecUnavailable,
    InvalidInput,
    CodecFailure,
    DecompressedSizeMismatch,
    CapacityExceeded,
    EntryAlreadyExists,
    EntryNotFound,
    EntryPinned,
    PinCountOverflow,
    CounterOverflow,
    PageBusy,
    Pool(MemoryPoolError),
}

pub trait MemoryCompressionCodec {
    fn compress_lz4(&self, input: &[u8]) -> Result<Vec<u8>, MemoryCompressionError>;
    fn decompress_lz4(
        &self,
        input: &[u8],
        expected_size: usize,
    ) -> Result<Vec<u8>, MemoryCompressionError>;
    fn compress_zstd(&self, input: &[u8], level: i32)
        -> Result<Vec<u8>, MemoryCompressionError>;
    fn decompress_zstd(
        &self,
        input: &[u8],
        expected_size: usize,
    ) -> Result<Vec<u8>, MemoryCompressionError>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PlatformMemoryCompressionCodec;

#[cfg(target_os = "android")]
unsafe extern "C" {
    fn peanuts_lz4_compress_bound(source_size: usize) -> usize;
    fn peanuts_lz4_compress(
        source: *const u8,
        source_size: usize,
        destination: *mut u8,
        destination_capacity: usize,
    ) -> i32;
    fn peanuts_lz4_decompress(
        source: *const u8,
        source_size: usize,
        destination: *mut u8,
        destination_capacity: usize,
    ) -> i32;
    fn peanuts_zstd_compress_bound(source_size: usize) -> usize;
    fn peanuts_zstd_compress(
        source: *const u8,
        source_size: usize,
        destination: *mut u8,
        destination_capacity: usize,
        compression_level: i32,
    ) -> usize;
    fn peanuts_zstd_decompress(
        source: *const u8,
        source_size: usize,
        destination: *mut u8,
        destination_capacity: usize,
    ) -> usize;
    fn peanuts_memory_compression_abi_version() -> u32;
}

impl MemoryCompressionCodec for PlatformMemoryCompressionCodec {
    fn compress_lz4(&self, input: &[u8]) -> Result<Vec<u8>, MemoryCompressionError> {
        if input.is_empty() {
            return Err(MemoryCompressionError::InvalidInput);
        }
        #[cfg(target_os = "android")]
        {
            let bound = unsafe { peanuts_lz4_compress_bound(input.len()) };
            if bound == 0 {
                return Err(MemoryCompressionError::CodecFailure);
            }
            let mut output = Vec::new();
            output.try_reserve_exact(bound)
                .map_err(|_| MemoryCompressionError::CapacityExceeded)?;
            output.resize(bound, 0);
            let written = unsafe {
                peanuts_lz4_compress(
                    input.as_ptr(),
                    input.len(),
                    output.as_mut_ptr(),
                    output.len(),
                )
            };
            if written <= 0 {
                return Err(MemoryCompressionError::CodecFailure);
            }
            output.truncate(written as usize);
            Ok(output)
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = input;
            Err(MemoryCompressionError::CodecUnavailable)
        }
    }

    fn decompress_lz4(
        &self,
        input: &[u8],
        expected_size: usize,
    ) -> Result<Vec<u8>, MemoryCompressionError> {
        if input.is_empty() || expected_size == 0 {
            return Err(MemoryCompressionError::InvalidInput);
        }
        #[cfg(target_os = "android")]
        {
            let mut output = Vec::new();
            output.try_reserve_exact(expected_size)
                .map_err(|_| MemoryCompressionError::CapacityExceeded)?;
            output.resize(expected_size, 0);
            let written = unsafe {
                peanuts_lz4_decompress(
                    input.as_ptr(),
                    input.len(),
                    output.as_mut_ptr(),
                    output.len(),
                )
            };
            if written < 0 {
                return Err(MemoryCompressionError::CodecFailure);
            }
            if written as usize != expected_size {
                return Err(MemoryCompressionError::DecompressedSizeMismatch);
            }
            Ok(output)
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (input, expected_size);
            Err(MemoryCompressionError::CodecUnavailable)
        }
    }

    fn compress_zstd(
        &self,
        input: &[u8],
        level: i32,
    ) -> Result<Vec<u8>, MemoryCompressionError> {
        if input.is_empty() {
            return Err(MemoryCompressionError::InvalidInput);
        }
        #[cfg(target_os = "android")]
        {
            let bound = unsafe { peanuts_zstd_compress_bound(input.len()) };
            if bound == 0 {
                return Err(MemoryCompressionError::CodecFailure);
            }
            let mut output = Vec::new();
            output.try_reserve_exact(bound)
                .map_err(|_| MemoryCompressionError::CapacityExceeded)?;
            output.resize(bound, 0);
            let written = unsafe {
                peanuts_zstd_compress(
                    input.as_ptr(),
                    input.len(),
                    output.as_mut_ptr(),
                    output.len(),
                    level,
                )
            };
            if written == 0 {
                return Err(MemoryCompressionError::CodecFailure);
            }
            output.truncate(written);
            Ok(output)
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (input, level);
            Err(MemoryCompressionError::CodecUnavailable)
        }
    }

    fn decompress_zstd(
        &self,
        input: &[u8],
        expected_size: usize,
    ) -> Result<Vec<u8>, MemoryCompressionError> {
        if input.is_empty() || expected_size == 0 {
            return Err(MemoryCompressionError::InvalidInput);
        }
        #[cfg(target_os = "android")]
        {
            let mut output = Vec::new();
            output.try_reserve_exact(expected_size)
                .map_err(|_| MemoryCompressionError::CapacityExceeded)?;
            output.resize(expected_size, 0);
            let written = unsafe {
                peanuts_zstd_decompress(
                    input.as_ptr(),
                    input.len(),
                    output.as_mut_ptr(),
                    output.len(),
                )
            };
            if written == 0 {
                return Err(MemoryCompressionError::CodecFailure);
            }
            if written != expected_size {
                return Err(MemoryCompressionError::DecompressedSizeMismatch);
            }
            Ok(output)
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (input, expected_size);
            Err(MemoryCompressionError::CodecUnavailable)
        }
    }
}

#[derive(Clone, Debug)]
struct CompressedBlob {
    tier: CompressionTier,
    original_size: usize,
    bytes: Vec<u8>,
    last_access_tick: u64,
    pin_count: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColdBlobStoreStats {
    pub entry_count: usize,
    pub compressed_bytes: u64,
    pub capacity_bytes: u64,
    pub lz4_entries: usize,
    pub zstd_entries: usize,
    pub pinned_entries: usize,
}

#[derive(Debug)]
pub struct ColdBlobStore {
    entries: HashMap<u64, CompressedBlob>,
    compressed_bytes: u64,
    capacity_bytes: u64,
}

impl ColdBlobStore {
    pub fn new(capacity_bytes: u64) -> Result<Self, MemoryCompressionError> {
        if capacity_bytes == 0 {
            return Err(MemoryCompressionError::InvalidInput);
        }
        Ok(Self {
            entries: HashMap::new(),
            compressed_bytes: 0,
            capacity_bytes,
        })
    }

    pub fn stats(&self) -> ColdBlobStoreStats {
        let mut stats = ColdBlobStoreStats {
            entry_count: self.entries.len(),
            compressed_bytes: self.compressed_bytes,
            capacity_bytes: self.capacity_bytes,
            ..ColdBlobStoreStats::default()
        };
        for entry in self.entries.values() {
            match entry.tier {
                CompressionTier::Lz4 => stats.lz4_entries += 1,
                CompressionTier::Zstd => stats.zstd_entries += 1,
            }
            if entry.pin_count != 0 {
                stats.pinned_entries += 1;
            }
        }
        stats
    }

    pub fn contains(&self, key: u64) -> bool {
        self.entries.contains_key(&key)
    }

    pub fn compress_lz4<C: MemoryCompressionCodec>(
        &mut self,
        key: u64,
        input: &[u8],
        now_tick: u64,
        codec: &C,
    ) -> Result<bool, MemoryCompressionError> {
        if input.is_empty() {
            return Err(MemoryCompressionError::InvalidInput);
        }
        if self.entries.contains_key(&key) {
            return Err(MemoryCompressionError::EntryAlreadyExists);
        }
        let compressed = codec.compress_lz4(input)?;
        if compressed.len().saturating_add(MINIMUM_COMPRESSION_SAVINGS_BYTES)
            >= input.len()
        {
            return Ok(false);
        }
        let new_total = self.compressed_bytes
            .checked_add(compressed.len() as u64)
            .ok_or(MemoryCompressionError::CounterOverflow)?;
        if new_total > self.capacity_bytes {
            return Err(MemoryCompressionError::CapacityExceeded);
        }
        self.entries.insert(key, CompressedBlob {
            tier: CompressionTier::Lz4,
            original_size: input.len(),
            bytes: compressed,
            last_access_tick: now_tick,
            pin_count: 0,
        });
        self.compressed_bytes = new_total;
        Ok(true)
    }

    /// Recompress long-idle, unpinned LZ4 entries. The original LZ4 entry is
    /// retained unless Zstd saves at least the requested additional bytes.
    pub fn recompress_idle_zstd<C: MemoryCompressionCodec>(
        &mut self,
        now_tick: u64,
        minimum_idle_ticks: u64,
        maximum_entries: usize,
        minimum_additional_savings: usize,
        codec: &C,
    ) -> Result<usize, MemoryCompressionError> {
        if maximum_entries == 0 {
            return Ok(0);
        }
        let keys = self.entries.iter()
            .filter(|(_, entry)| {
                entry.tier == CompressionTier::Lz4
                    && entry.pin_count == 0
                    && now_tick.saturating_sub(entry.last_access_tick) >= minimum_idle_ticks
            })
            .map(|(key, _)| *key)
            .take(maximum_entries)
            .collect::<Vec<_>>();
        let mut recompressed = 0usize;

        for key in keys {
            let entry = self.entries.get(&key)
                .ok_or(MemoryCompressionError::EntryNotFound)?;
            let raw = codec.decompress_lz4(&entry.bytes, entry.original_size)?;
            let compressed = codec.compress_zstd(&raw, DEFAULT_ZSTD_LEVEL)?;
            if compressed.len().saturating_add(minimum_additional_savings) >= entry.bytes.len() {
                continue;
            }
            let old_size = entry.bytes.len() as u64;
            let new_size = compressed.len() as u64;
            let new_total = self.compressed_bytes
                .saturating_sub(old_size)
                .checked_add(new_size)
                .ok_or(MemoryCompressionError::CounterOverflow)?;
            if new_total > self.capacity_bytes {
                continue;
            }
            let entry = self.entries.get_mut(&key)
                .ok_or(MemoryCompressionError::EntryNotFound)?;
            entry.tier = CompressionTier::Zstd;
            entry.bytes = compressed;
            self.compressed_bytes = new_total;
            recompressed += 1;
        }
        Ok(recompressed)
    }

    pub fn touch(&mut self, key: u64, now_tick: u64) -> Result<(), MemoryCompressionError> {
        let entry = self.entries.get_mut(&key)
            .ok_or(MemoryCompressionError::EntryNotFound)?;
        entry.last_access_tick = now_tick;
        Ok(())
    }

    pub fn pin(&mut self, key: u64) -> Result<(), MemoryCompressionError> {
        let entry = self.entries.get_mut(&key)
            .ok_or(MemoryCompressionError::EntryNotFound)?;
        entry.pin_count = entry.pin_count.checked_add(1)
            .ok_or(MemoryCompressionError::PinCountOverflow)?;
        Ok(())
    }

    pub fn unpin(&mut self, key: u64) -> Result<(), MemoryCompressionError> {
        let entry = self.entries.get_mut(&key)
            .ok_or(MemoryCompressionError::EntryNotFound)?;
        if entry.pin_count == 0 {
            return Err(MemoryCompressionError::InvalidInput);
        }
        entry.pin_count -= 1;
        Ok(())
    }

    pub fn restore<C: MemoryCompressionCodec>(
        &mut self,
        key: u64,
        codec: &C,
    ) -> Result<Vec<u8>, MemoryCompressionError> {
        let entry = self.entries.get(&key)
            .ok_or(MemoryCompressionError::EntryNotFound)?;
        if entry.pin_count != 0 {
            return Err(MemoryCompressionError::EntryPinned);
        }
        let restored = match entry.tier {
            CompressionTier::Lz4 => codec.decompress_lz4(&entry.bytes, entry.original_size)?,
            CompressionTier::Zstd => codec.decompress_zstd(&entry.bytes, entry.original_size)?,
        };
        if restored.len() != entry.original_size {
            return Err(MemoryCompressionError::DecompressedSizeMismatch);
        }
        let removed = self.entries.remove(&key)
            .ok_or(MemoryCompressionError::EntryNotFound)?;
        self.compressed_bytes = self.compressed_bytes
            .saturating_sub(removed.bytes.len() as u64);
        Ok(restored)
    }

    pub fn remove(&mut self, key: u64) -> Result<(), MemoryCompressionError> {
        let entry = self.entries.get(&key)
            .ok_or(MemoryCompressionError::EntryNotFound)?;
        if entry.pin_count != 0 {
            return Err(MemoryCompressionError::EntryPinned);
        }
        let removed = self.entries.remove(&key)
            .ok_or(MemoryCompressionError::EntryNotFound)?;
        self.compressed_bytes = self.compressed_bytes
            .saturating_sub(removed.bytes.len() as u64);
        Ok(())
    }
}

/// Performs compression only while holding a bounded temporary System-pool
/// loan. Drop returns the borrowed allowance on every path.
pub struct MemoryCompressionWorker<C: MemoryCompressionCodec> {
    codec: C,
    pools: MemoryPoolManager,
}

impl<C: MemoryCompressionCodec> MemoryCompressionWorker<C> {
    pub fn new(codec: C, pools: MemoryPoolManager) -> Self {
        Self { codec, pools }
    }

    pub fn compress_lz4(
        &self,
        store: &mut ColdBlobStore,
        key: u64,
        input: &[u8],
        now_tick: u64,
        cpu_quiescent: bool,
        gpu_pin_count: u32,
    ) -> Result<bool, MemoryCompressionError> {
        if !cpu_quiescent || gpu_pin_count != 0 {
            return Err(MemoryCompressionError::PageBusy);
        }
        let scratch = (input.len() as u64)
            .saturating_mul(2)
            .max(MINIMUM_COMPRESSION_SCRATCH_BYTES);
        let _borrow = self.pools.borrow_temporary(
            MemoryPoolKind::System,
            MemoryPoolKind::Application,
            scratch,
        ).map_err(MemoryCompressionError::Pool)?;
        store.compress_lz4(key, input, now_tick, &self.codec)
    }

    pub fn recompress_idle_zstd(
        &self,
        store: &mut ColdBlobStore,
        now_tick: u64,
        minimum_idle_ticks: u64,
        maximum_entries: usize,
    ) -> Result<usize, MemoryCompressionError> {
        let scratch = store.capacity_bytes
            .min(10 * 1024 * 1024)
            .max(MINIMUM_COMPRESSION_SCRATCH_BYTES);
        let _borrow = self.pools.borrow_temporary(
            MemoryPoolKind::System,
            MemoryPoolKind::Application,
            scratch,
        ).map_err(MemoryCompressionError::Pool)?;
        store.recompress_idle_zstd(
            now_tick,
            minimum_idle_ticks,
            maximum_entries,
            MINIMUM_COMPRESSION_SAVINGS_BYTES,
            &self.codec,
        )
    }
}

/// Validate the actual platform codec bridge at runtime on Android.
/// Host tests use deterministic mock codecs and intentionally skip native FFI.
pub fn platform_codec_self_check() -> bool {
    #[cfg(target_os = "android")]
    {
        if !platform_codec_abi_self_check() {
            return false;
        }
        let codec = PlatformMemoryCompressionCodec;
        let source = vec![0xA5; 4096];
        let Ok(lz4) = codec.compress_lz4(&source) else { return false; };
        let Ok(lz4_round_trip) = codec.decompress_lz4(&lz4, source.len()) else { return false; };
        let Ok(zstd) = codec.compress_zstd(&source, DEFAULT_ZSTD_LEVEL) else { return false; };
        let Ok(zstd_round_trip) = codec.decompress_zstd(&zstd, source.len()) else { return false; };
        lz4_round_trip == source && zstd_round_trip == source && lz4.len() < source.len() && zstd.len() < source.len()
    }
    #[cfg(not(target_os = "android"))]
    {
        true
    }
}
pub fn abi_self_check() -> bool {
    MEMORY_COMPRESSION_ABI_VERSION == 1
        && DEFAULT_ZSTD_LEVEL == 3
        && MINIMUM_COMPRESSION_SCRATCH_BYTES <= 10 * 1024 * 1024
        && core::mem::size_of::<usize>() == core::mem::size_of::<*mut ()>()
}

#[cfg(target_os = "android")]
pub fn platform_codec_abi_self_check() -> bool {
    unsafe { peanuts_memory_compression_abi_version() == MEMORY_COMPRESSION_ABI_VERSION }
}

#[cfg(not(target_os = "android"))]
pub fn platform_codec_abi_self_check() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_pools::{
        MemoryPoolPlan, APPLET_POOL_GAMEPLAY_BYTES, SYSTEM_POOL_LIMIT_BYTES,
        SWITCH_GUEST_DRAM_LIMIT_BYTES, TEMPORARY_BORROW_LIMIT_BYTES,
    };

    #[derive(Clone, Copy)]
    struct TestCodec;

    impl MemoryCompressionCodec for TestCodec {
        fn compress_lz4(&self, input: &[u8]) -> Result<Vec<u8>, MemoryCompressionError> {
            if input.iter().all(|byte| *byte == input[0]) {
                Ok(vec![0, input[0]])
            } else {
                let mut output = vec![1];
                output.extend_from_slice(input);
                Ok(output)
            }
        }

        fn decompress_lz4(&self, input: &[u8], expected_size: usize) -> Result<Vec<u8>, MemoryCompressionError> {
            if input.len() == 2 && input[0] == 0 {
                Ok(vec![input[1]; expected_size])
            } else if input.first() == Some(&1) && input.len() - 1 == expected_size {
                Ok(input[1..].to_vec())
            } else {
                Err(MemoryCompressionError::CodecFailure)
            }
        }

        fn compress_zstd(&self, input: &[u8], _level: i32) -> Result<Vec<u8>, MemoryCompressionError> {
            if input.iter().all(|byte| *byte == input[0]) {
                Ok(vec![input[0]])
            } else {
                let mut output = vec![2];
                output.extend_from_slice(input);
                Ok(output)
            }
        }

        fn decompress_zstd(&self, input: &[u8], expected_size: usize) -> Result<Vec<u8>, MemoryCompressionError> {
            if input.len() == 1 {
                Ok(vec![input[0]; expected_size])
            } else if input.first() == Some(&2) && input.len() - 1 == expected_size {
                Ok(input[1..].to_vec())
            } else {
                Err(MemoryCompressionError::CodecFailure)
            }
        }
    }

    fn pool_manager() -> MemoryPoolManager {
        MemoryPoolManager::new(MemoryPoolPlan {
            status: 0,
            application_pool_limit_bytes: SWITCH_GUEST_DRAM_LIMIT_BYTES,
            applet_pool_limit_bytes: APPLET_POOL_GAMEPLAY_BYTES,
            system_pool_limit_bytes: SYSTEM_POOL_LIMIT_BYTES,
            temporary_borrow_limit_bytes: TEMPORARY_BORROW_LIMIT_BYTES,
            guest_dram_limit_bytes: SWITCH_GUEST_DRAM_LIMIT_BYTES,
            ..MemoryPoolPlan::default()
        }).unwrap()
    }

    #[test]
    fn lz4_tier_compresses_and_restores_a_cold_blob() {
        let codec = TestCodec;
        let mut store = ColdBlobStore::new(1024).unwrap();
        let raw = vec![0x5a; 4096];
        assert!(store.compress_lz4(7, &raw, 10, &codec).unwrap());
        assert_eq!(store.stats().lz4_entries, 1);
        assert_eq!(store.stats().compressed_bytes, 2);
        assert_eq!(store.restore(7, &codec).unwrap(), raw);
        assert_eq!(store.stats().entry_count, 0);
    }

    #[test]
    fn long_idle_lz4_entries_recompress_to_zstd_only_when_smaller() {
        let codec = TestCodec;
        let mut store = ColdBlobStore::new(1024).unwrap();
        let raw = vec![0x22; 4096];
        store.compress_lz4(9, &raw, 1, &codec).unwrap();
        assert_eq!(store.recompress_idle_zstd(10, 5, 4, 0, &codec).unwrap(), 1);
        assert_eq!(store.stats().zstd_entries, 1);
        assert_eq!(store.restore(9, &codec).unwrap(), raw);
    }

    #[test]
    fn pinned_entries_are_not_recompressed_or_restored() {
        let codec = TestCodec;
        let mut store = ColdBlobStore::new(1024).unwrap();
        store.compress_lz4(11, &vec![0x33; 4096], 0, &codec).unwrap();
        store.pin(11).unwrap();
        assert_eq!(store.recompress_idle_zstd(100, 1, 4, 1, &codec).unwrap(), 0);
        assert_eq!(store.restore(11, &codec).err(), Some(MemoryCompressionError::EntryPinned));
        store.unpin(11).unwrap();
        assert!(store.restore(11, &codec).is_ok());
    }

    #[test]
    fn compression_worker_returns_system_borrow_after_each_job() {
        let pools = pool_manager();
        let worker = MemoryCompressionWorker::new(TestCodec, pools.clone());
        let mut store = ColdBlobStore::new(1024).unwrap();
        assert!(worker.compress_lz4(
            &mut store, 12, &vec![0x44; 4096], 10, true, 0,
        ).unwrap());
        assert_eq!(pools.snapshot().total_temporary_borrowed_bytes, 0);
        assert_eq!(pools.snapshot().system.used_bytes, 0);
    }

    #[test]
    fn active_or_gpu_pinned_data_is_never_compressed() {
        let pools = pool_manager();
        let worker = MemoryCompressionWorker::new(TestCodec, pools);
        let mut store = ColdBlobStore::new(1024).unwrap();
        assert_eq!(
            worker.compress_lz4(&mut store, 13, &vec![0x55; 4096], 10, false, 0).err(),
            Some(MemoryCompressionError::PageBusy),
        );
        assert_eq!(
            worker.compress_lz4(&mut store, 13, &vec![0x55; 4096], 10, true, 1).err(),
            Some(MemoryCompressionError::PageBusy),
        );
        assert_eq!(store.stats().entry_count, 0);
    }

    #[test]
    fn capacity_limit_prevents_unbounded_compressed_storage() {
        let codec = TestCodec;
        let mut store = ColdBlobStore::new(1).unwrap();
        assert_eq!(
            store.compress_lz4(14, &vec![0x66; 4096], 0, &codec).err(),
            Some(MemoryCompressionError::CapacityExceeded),
        );
    }

    #[test]
    fn uncompressible_data_is_not_stored() {
        let codec = TestCodec;
        let mut store = ColdBlobStore::new(8192).unwrap();
        let raw = (0..4096).map(|value| (value % 251) as u8).collect::<Vec<_>>();
        assert!(!store.compress_lz4(15, &raw, 0, &codec).unwrap());
        assert_eq!(store.stats().entry_count, 0);
    }

    #[test]
    fn abi_constants_are_stable() {
        assert!(abi_self_check());
        assert!(platform_codec_abi_self_check());
    }
}
