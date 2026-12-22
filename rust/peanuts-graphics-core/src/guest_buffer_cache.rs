//! Rust-owned generation-safe guest-buffer cache identity and lease registry.
//!
//! Vulkan backing storage and queue fences remain in TegraGpuMemoryManager and
//! the renderer respectively. This module owns cache identity, revision lookup,
//! supersession, and opaque lease capabilities; C++ stores only the returned
//! lease token and Vulkan handle needed to record native commands.

use crate::parallel_runtime_contracts::GpuAllocationIdentity;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

pub const MAX_GUEST_BUFFER_CACHE_ENTRIES: usize = 65_536;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct GuestBufferCacheKey {
    pub memory_handle: u32,
    pub legacy: bool,
    pub allocation_generation: u64,
    pub allocation_offset: u64,
    pub byte_len: u64,
    pub legacy_key: u64,
    pub usage: u32,
}

impl GuestBufferCacheKey {
    pub fn validate(self) -> Result<(), GuestBufferCacheError> {
        if self.byte_len == 0 || self.usage == 0 {
            return Err(GuestBufferCacheError::InvalidKey);
        }
        if self.legacy {
            if self.legacy_key == 0 {
                return Err(GuestBufferCacheError::InvalidKey);
            }
        } else if self.memory_handle == 0 || self.allocation_generation == 0 {
            return Err(GuestBufferCacheError::InvalidKey);
        }
        self.allocation_offset
            .checked_add(self.byte_len)
            .ok_or(GuestBufferCacheError::InvalidKey)?;
        Ok(())
    }

    fn same_allocation(self, other: Self) -> bool {
        if self.legacy != other.legacy {
            return false;
        }
        if self.legacy {
            self.legacy_key == other.legacy_key
        } else {
            self.memory_handle == other.memory_handle
                && self.allocation_generation == other.allocation_generation
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GuestBufferCacheRecord {
    pub entry_id: u64,
    pub lease_token: u64,
    pub revision: u64,
    pub key: GuestBufferCacheKey,
    pub allocation: GpuAllocationIdentity,
    pub retired: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestBufferCacheError {
    InvalidKey,
    InvalidRevision,
    InvalidAllocation,
    EntryLimitReached,
    EntryIdExhausted,
    LeaseTokenExhausted,
    StaleEntry,
    StaleLease,
}

#[derive(Default)]
struct RegistryState {
    next_entry_id: u64,
    next_lease_token: u64,
    entries: BTreeMap<u64, GuestBufferCacheRecord>,
    active_keys: BTreeMap<GuestBufferCacheKey, u64>,
    leases: BTreeMap<u64, u64>,
}

/// Owns cache metadata independently of C++ container addresses. IDs are
/// monotonic and never reused, so a stale C++ token cannot name a new revision.
pub struct GuestBufferCacheRegistry {
    state: Mutex<RegistryState>,
}

impl Default for GuestBufferCacheRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestBufferCacheRegistry {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RegistryState {
                next_entry_id: 1,
                next_lease_token: 1,
                ..RegistryState::default()
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, RegistryState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn lookup(
        &self,
        key: GuestBufferCacheKey,
        revision: u64,
    ) -> Result<Option<GuestBufferCacheRecord>, GuestBufferCacheError> {
        key.validate()?;
        if revision == 0 {
            return Err(GuestBufferCacheError::InvalidRevision);
        }
        let state = self.lock();
        let Some(entry_id) = state.active_keys.get(&key).copied() else {
            return Ok(None);
        };
        let record = state.entries.get(&entry_id)
            .ok_or(GuestBufferCacheError::StaleEntry)?;
        if record.retired || record.revision != revision {
            return Ok(None);
        }
        Ok(Some(*record))
    }

    /// Registers one newly allocated backing as the active immutable revision
    /// for this exact identity/usage pair. A previous revision is made stale
    /// for future lookups but its lease remains valid until C++ releases it.
    pub fn register(
        &self,
        key: GuestBufferCacheKey,
        revision: u64,
        allocation: GpuAllocationIdentity,
    ) -> Result<(GuestBufferCacheRecord, Option<u64>), GuestBufferCacheError> {
        key.validate()?;
        if revision == 0 {
            return Err(GuestBufferCacheError::InvalidRevision);
        }
        allocation.validate().map_err(|_| GuestBufferCacheError::InvalidAllocation)?;
        if allocation.byte_len != key.byte_len {
            return Err(GuestBufferCacheError::InvalidAllocation);
        }

        let mut state = self.lock();
        if state.entries.len() >= MAX_GUEST_BUFFER_CACHE_ENTRIES {
            return Err(GuestBufferCacheError::EntryLimitReached);
        }
        if state.next_entry_id == 0 {
            return Err(GuestBufferCacheError::EntryIdExhausted);
        }
        if state.next_lease_token == 0 {
            return Err(GuestBufferCacheError::LeaseTokenExhausted);
        }

        let replaced_entry_id = state.active_keys.remove(&key);
        if let Some(previous_id) = replaced_entry_id {
            if let Some(previous) = state.entries.get_mut(&previous_id) {
                previous.retired = true;
            }
        }

        let entry_id = state.next_entry_id;
        state.next_entry_id = entry_id.checked_add(1).unwrap_or(0);
        let lease_token = state.next_lease_token;
        state.next_lease_token = lease_token.checked_add(1).unwrap_or(0);
        let record = GuestBufferCacheRecord {
            entry_id,
            lease_token,
            revision,
            key,
            allocation,
            retired: false,
        };
        state.entries.insert(entry_id, record);
        state.active_keys.insert(key, entry_id);
        state.leases.insert(lease_token, entry_id);
        Ok((record, replaced_entry_id))
    }

    pub fn resolve_lease(
        &self,
        lease_token: u64,
    ) -> Result<GuestBufferCacheRecord, GuestBufferCacheError> {
        if lease_token == 0 {
            return Err(GuestBufferCacheError::StaleLease);
        }
        let state = self.lock();
        let entry_id = state.leases.get(&lease_token)
            .copied().ok_or(GuestBufferCacheError::StaleLease)?;
        let record = state.entries.get(&entry_id)
            .copied().ok_or(GuestBufferCacheError::StaleEntry)?;
        if record.lease_token != lease_token {
            return Err(GuestBufferCacheError::StaleLease);
        }
        Ok(record)
    }

    /// Remove a released capability after the backing manager has successfully
    /// released the exact allocation. On backend failure the token stays live
    /// and can be retried without losing the allocation identity.
    pub fn release_lease(
        &self,
        lease_token: u64,
        expected_entry_id: u64,
    ) -> Result<GuestBufferCacheRecord, GuestBufferCacheError> {
        if lease_token == 0 || expected_entry_id == 0 {
            return Err(GuestBufferCacheError::StaleLease);
        }
        let mut state = self.lock();
        let entry_id = state.leases.get(&lease_token)
            .copied().ok_or(GuestBufferCacheError::StaleLease)?;
        if entry_id != expected_entry_id {
            return Err(GuestBufferCacheError::StaleLease);
        }
        let record = state.entries.get(&entry_id)
            .copied().ok_or(GuestBufferCacheError::StaleEntry)?;
        if record.lease_token != lease_token {
            return Err(GuestBufferCacheError::StaleLease);
        }
        state.leases.remove(&lease_token);
        state.entries.remove(&entry_id);
        if state.active_keys.get(&record.key) == Some(&entry_id) {
            state.active_keys.remove(&record.key);
        }
        Ok(record)
    }

    pub fn retire_entry(&self, entry_id: u64) -> Result<(), GuestBufferCacheError> {
        if entry_id == 0 {
            return Err(GuestBufferCacheError::StaleEntry);
        }
        let mut state = self.lock();
        let record = state.entries.get_mut(&entry_id)
            .ok_or(GuestBufferCacheError::StaleEntry)?;
        record.retired = true;
        if state.active_keys.get(&record.key) == Some(&entry_id) {
            let key = record.key;
            state.active_keys.remove(&key);
        }
        Ok(())
    }

    /// Retire every revision belonging to the exact allocation generation.
    /// Offsets, lengths and usage differ between cache entries, so invalidation
    /// deliberately matches the allocation identity, not an individual range.
    pub fn retire_allocation(
        &self,
        identity: GuestBufferCacheKey,
    ) -> Result<Vec<u64>, GuestBufferCacheError> {
        identity.validate()?;
        let mut state = self.lock();
        let ids: Vec<u64> = state.entries.iter()
            .filter_map(|(&id, record)| {
                record.key.same_allocation(identity).then_some(id)
            })
            .collect();
        for id in &ids {
            if let Some(record) = state.entries.get_mut(id) {
                record.retired = true;
                if state.active_keys.get(&record.key) == Some(id) {
                    let key = record.key;
                    state.active_keys.remove(&key);
                }
            }
        }
        Ok(ids)
    }

    pub fn is_retired(&self, entry_id: u64) -> Result<bool, GuestBufferCacheError> {
        if entry_id == 0 {
            return Err(GuestBufferCacheError::StaleEntry);
        }
        self.lock().entries.get(&entry_id)
            .map(|record| record.retired)
            .ok_or(GuestBufferCacheError::StaleEntry)
    }

    pub fn active_len(&self) -> usize {
        self.lock().active_keys.len()
    }

    pub fn entry_len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().entries.is_empty()
    }
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<GuestBufferCacheKey>() == 40
        && core::mem::align_of::<GuestBufferCacheKey>() == 8
        && core::mem::size_of::<GuestBufferCacheRecord>() == 104
        && core::mem::align_of::<GuestBufferCacheRecord>() == 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parallel_runtime_contracts::ResourceAccess;

    fn key(revision_usage: u32) -> GuestBufferCacheKey {
        GuestBufferCacheKey {
            memory_handle: 9,
            legacy: false,
            allocation_generation: 2,
            allocation_offset: 0x100,
            byte_len: 0x1000,
            legacy_key: 0,
            usage: revision_usage,
        }
    }

    fn allocation(id: u64, generation: u32) -> GpuAllocationIdentity {
        GpuAllocationIdentity {
            resource_id: id,
            gpu_virtual_address: 0x4000_0000 + id * 0x1000,
            byte_len: 0x1000,
            generation,
            access: ResourceAccess::ReadOnly,
        }
    }

    #[test]
    fn cache_lookup_uses_full_identity_revision_and_usage() {
        let cache = GuestBufferCacheRegistry::new();
        let (first, _) = cache.register(key(1), 4, allocation(7, 1)).unwrap();
        assert_eq!(cache.lookup(key(1), 4), Ok(Some(first)));
        assert_eq!(cache.lookup(key(1), 5), Ok(None));
        assert_eq!(cache.lookup(key(2), 4), Ok(None));
        let mut other_generation = key(1);
        other_generation.allocation_generation += 1;
        assert_eq!(cache.lookup(other_generation, 4), Ok(None));
        let mut other_offset = key(1);
        other_offset.allocation_offset += 16;
        assert_eq!(cache.lookup(other_offset, 4), Ok(None));
    }

    #[test]
    fn replacing_revision_retires_old_entry_without_invalidating_lease() {
        let cache = GuestBufferCacheRegistry::new();
        let (old, _) = cache.register(key(1), 1, allocation(1, 1)).unwrap();
        let (new, replaced) = cache.register(key(1), 2, allocation(2, 1)).unwrap();
        assert_eq!(replaced, Some(old.entry_id));
        assert!(cache.is_retired(old.entry_id).unwrap());
        assert_eq!(cache.lookup(key(1), 1), Ok(None));
        assert_eq!(cache.lookup(key(1), 2), Ok(Some(new)));
        assert_eq!(cache.resolve_lease(old.lease_token), Ok(old));
    }

    #[test]
    fn allocation_invalidation_retires_all_ranges_of_one_generation() {
        let cache = GuestBufferCacheRegistry::new();
        let (a, _) = cache.register(key(1), 1, allocation(1, 1)).unwrap();
        let mut second_range = key(1);
        second_range.allocation_offset += 0x1000;
        let (b, _) = cache.register(second_range, 1, allocation(2, 1)).unwrap();
        let mut other = key(1);
        other.allocation_generation += 1;
        let (c, _) = cache.register(other, 1, allocation(3, 1)).unwrap();

        let retired = cache.retire_allocation(key(1)).unwrap();
        assert_eq!(retired.len(), 2);
        assert!(cache.is_retired(a.entry_id).unwrap());
        assert!(cache.is_retired(b.entry_id).unwrap());
        assert!(!cache.is_retired(c.entry_id).unwrap());
    }

    #[test]
    fn release_requires_exact_opaque_lease_and_entry_pair() {
        let cache = GuestBufferCacheRegistry::new();
        let (record, _) = cache.register(key(1), 1, allocation(1, 1)).unwrap();
        assert_eq!(
            cache.release_lease(record.lease_token + 1, record.entry_id),
            Err(GuestBufferCacheError::StaleLease)
        );
        assert_eq!(
            cache.release_lease(record.lease_token, record.entry_id + 1),
            Err(GuestBufferCacheError::StaleLease)
        );
        assert_eq!(
            cache.release_lease(record.lease_token, record.entry_id),
            Ok(record)
        );
        assert_eq!(
            cache.resolve_lease(record.lease_token),
            Err(GuestBufferCacheError::StaleLease)
        );
        assert!(cache.is_empty());
    }

    #[test]
    fn cache_registry_abi_layout_is_stable() {
        assert!(abi_self_check());
    }
}
