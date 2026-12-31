//! Generic Rust-owned Horizon shared-memory kernel objects.
//!
//! Shared memory keeps the source page slots alive independently of the
//! originating process mapping. Guest aliases are permission-bounded and
//! tracked by mapping generation so a stale unmap cannot remove a replacement
//! mapping that happens to reuse the same virtual address.

use crate::guest_memory::{
    GuestMemory, GuestMemoryRegionIdentity, GuestMemorySharedRegion, MemoryError,
    Permissions, PAGE_SIZE,
};

const MAX_SHARED_MEMORY_MAPPINGS: usize = 16;

/// Errors returned by the generic KSharedMemory model.
fn is_valid_shared_memory_permission(permission: u32) -> bool {
    permission & !0x3 == 0 && permission != 0x2
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelSharedMemoryError {
    InvalidArgument,
    InvalidPermission,
    InvalidMapping,
    MappingLimit,
    Memory(MemoryError),
}

impl From<MemoryError> for KernelSharedMemoryError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SharedMemoryMapping {
    address: u64,
    identity: GuestMemoryRegionIdentity,
}

/// Immutable transfer metadata plus shared page-slot ownership. Cloning this
/// value retains the same physical backing; it never copies guest bytes.
#[derive(Clone, Debug)]
pub(crate) struct KernelSharedMemoryTransfer {
    object_id: u64,
    owner_process_id: u64,
    owner_process_generation: u64,
    owner_permission: u32,
    guest_permission: u32,
    backing: GuestMemorySharedRegion,
}

impl KernelSharedMemoryTransfer {
    pub(crate) fn object_id(&self) -> u64 {
        self.object_id
    }

    pub(crate) fn size(&self) -> usize {
        self.backing.size()
    }

    pub(crate) fn guest_permission(&self) -> u32 {
        self.guest_permission
    }

    pub(crate) fn same_backing(&self, other: &Self) -> bool {
        self.object_id == other.object_id
            && self.backing.same_backing(&other.backing)
    }
}

/// A typed, reference-counted shared-memory object with a fixed access policy.
/// The backing is kernel-owned and can outlive both source and receiver handles
/// while one of its guest mappings remains active.
pub struct KernelSharedMemory {
    object_id: u64,
    owner_process_id: u64,
    owner_process_generation: u64,
    owner_permission: u32,
    guest_permission: u32,
    backing: GuestMemorySharedRegion,
    mappings: [Option<SharedMemoryMapping>; MAX_SHARED_MEMORY_MAPPINGS],
}

impl KernelSharedMemory {
    pub(crate) fn new(
        object_id: u64,
        owner_process_id: u64,
        owner_process_generation: u64,
        owner_permission: u32,
        guest_permission: u32,
        backing: GuestMemorySharedRegion,
    ) -> Result<Self, KernelSharedMemoryError> {
        if object_id == 0
            || owner_process_id == 0
            || owner_process_generation == 0
            || backing.size() == 0
            || backing.size() % PAGE_SIZE != 0
        {
            return Err(KernelSharedMemoryError::InvalidArgument);
        }
        if !is_valid_shared_memory_permission(owner_permission)
            || !is_valid_shared_memory_permission(guest_permission)
        {
            return Err(KernelSharedMemoryError::InvalidPermission);
        }
        Ok(Self {
            object_id,
            owner_process_id,
            owner_process_generation,
            owner_permission,
            guest_permission,
            backing,
            mappings: [None; MAX_SHARED_MEMORY_MAPPINGS],
        })
    }

    pub(crate) fn from_transfer(
        transfer: &KernelSharedMemoryTransfer,
    ) -> Result<Self, KernelSharedMemoryError> {
        Self::new(
            transfer.object_id,
            transfer.owner_process_id,
            transfer.owner_process_generation,
            transfer.owner_permission,
            transfer.guest_permission,
            transfer.backing.clone(),
        )
    }

    pub(crate) fn export_transfer(
        &self,
    ) -> KernelSharedMemoryTransfer {
        KernelSharedMemoryTransfer {
            object_id: self.object_id,
            owner_process_id: self.owner_process_id,
            owner_process_generation: self.owner_process_generation,
            owner_permission: self.owner_permission,
            guest_permission: self.guest_permission,
            backing: self.backing.clone(),
        }
    }

    pub(crate) fn matches_transfer(
        &self,
        transfer: &KernelSharedMemoryTransfer,
    ) -> bool {
        self.object_id == transfer.object_id
            && self.owner_process_id == transfer.owner_process_id
            && self.owner_process_generation == transfer.owner_process_generation
            && self.owner_permission == transfer.owner_permission
            && self.guest_permission == transfer.guest_permission
            && self.backing.same_backing(&transfer.backing)
    }

    pub fn object_id(&self) -> u64 {
        self.object_id
    }

    pub fn size(&self) -> usize {
        self.backing.size()
    }

    pub fn owner_permission(&self) -> u32 {
        self.owner_permission
    }

    pub fn guest_permission(&self) -> u32 {
        self.guest_permission
    }

    /// Select permissions using the original owner process incarnation. A
    /// recycled PID must not inherit the creator's stronger memory rights.
    pub(crate) fn permission_for_process(
        &self,
        process_id: u64,
        process_generation: u64,
    ) -> Result<u32, KernelSharedMemoryError> {
        if process_id == 0 || process_generation == 0 {
            return Err(KernelSharedMemoryError::InvalidPermission);
        }
        if process_id == self.owner_process_id
            && process_generation == self.owner_process_generation
        {
            Ok(self.owner_permission)
        } else {
            Ok(self.guest_permission)
        }
    }

    pub(crate) fn has_mappings(&self) -> bool {
        self.mappings.iter().any(Option::is_some)
    }

    /// Install a guest mapping that aliases the exact kernel-owned page slots.
    /// Execute permission is never granted by this object.
    pub fn map_into(
        &mut self,
        memory: &mut GuestMemory,
        address: u64,
        size: usize,
        permission: u32,
    ) -> Result<(), KernelSharedMemoryError> {
        self.map_into_with_permission(memory, address, size, permission, self.guest_permission)
    }

    pub(crate) fn map_into_for_process(
        &mut self,
        process_id: u64,
        process_generation: u64,
        memory: &mut GuestMemory,
        address: u64,
        size: usize,
        permission: u32,
    ) -> Result<(), KernelSharedMemoryError> {
        let allowed = self.permission_for_process(process_id, process_generation)?;
        self.map_into_with_permission(memory, address, size, permission, allowed)
    }

    fn map_into_with_permission(
        &mut self,
        memory: &mut GuestMemory,
        address: u64,
        size: usize,
        permission: u32,
        allowed_permission: u32,
    ) -> Result<(), KernelSharedMemoryError> {
        if address == 0 || address % PAGE_SIZE as u64 != 0
            || size == 0 || size != self.backing.size() || size % PAGE_SIZE != 0
        {
            return Err(KernelSharedMemoryError::InvalidArgument);
        }
        if !is_valid_shared_memory_permission(permission)
            || permission & !allowed_permission != 0
        {
            return Err(KernelSharedMemoryError::InvalidPermission);
        }
        if self.mappings.iter().flatten().any(|mapping| mapping.address == address) {
            return Err(KernelSharedMemoryError::InvalidMapping);
        }
        let Some(slot) = self.mappings.iter().position(Option::is_none) else {
            return Err(KernelSharedMemoryError::MappingLimit);
        };
        let permissions = Permissions {
            read: permission & 1 != 0,
            write: permission & 2 != 0,
            execute: false,
        };
        let identity = memory.map_shared_region_alias(address, &self.backing, permissions)?;
        self.mappings[slot] = Some(SharedMemoryMapping { address, identity });
        Ok(())
    }

    /// Remove only the exact alias installed by this object. If the guest
    /// address was unmapped and reused, retire our stale bookkeeping without
    /// touching the replacement mapping.
    pub fn unmap_from(
        &mut self,
        memory: &mut GuestMemory,
        address: u64,
        size: usize,
    ) -> Result<(), KernelSharedMemoryError> {
        if address == 0 || address % PAGE_SIZE as u64 != 0
            || size == 0 || size != self.backing.size() || size % PAGE_SIZE != 0
        {
            return Err(KernelSharedMemoryError::InvalidArgument);
        }
        let Some(index) = self.mappings.iter().position(|entry| {
            entry.is_some_and(|mapping| mapping.address == address)
        }) else {
            return Err(KernelSharedMemoryError::InvalidMapping);
        };
        let mapping = self.mappings[index].ok_or(KernelSharedMemoryError::InvalidMapping)?;
        match memory.mapped_region_identity(address, size) {
            Ok(identity) if identity == mapping.identity => {
                memory.unmap(mapping.identity.base)?;
                self.mappings[index] = None;
                Ok(())
            }
            _ => {
                self.mappings[index] = None;
                Err(KernelSharedMemoryError::InvalidMapping)
            }
        }
    }

    /// Retire all mappings owned by this object. Stale records are discarded,
    /// but a later mapping at the same guest VA is never unmapped by teardown.
    pub(crate) fn unmap_all_from(
        &mut self,
        memory: &mut GuestMemory,
    ) -> Result<(), KernelSharedMemoryError> {
        let mut first_error = None;
        for index in (0..self.mappings.len()).rev() {
            let Some(mapping) = self.mappings[index] else { continue; };
            match memory.mapped_region_identity(mapping.address, self.backing.size()) {
                Ok(identity) if identity == mapping.identity => {
                    if let Err(error) = memory.unmap(mapping.identity.base) {
                        if first_error.is_none() {
                            first_error = Some(KernelSharedMemoryError::Memory(error));
                        }
                    }
                }
                _ => {}
            }
            self.mappings[index] = None;
        }
        first_error.map_or(Ok(()), Err)
    }

    pub fn abi_self_check() -> bool {
        MAX_SHARED_MEMORY_MAPPINGS == 16
            && core::mem::size_of::<GuestMemoryRegionIdentity>() == 16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_backing() -> (GuestMemory, GuestMemorySharedRegion) {
        let mut source = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        source.map(0x10_000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        source.write(0x10_000, &[0x31, 0x32, 0x33, 0x34]).unwrap();
        let identity = source.mapped_region_identity(0x10_000, PAGE_SIZE * 2).unwrap();
        let backing = source.export_shared_region(0x10_000, PAGE_SIZE * 2, identity).unwrap();
        (source, backing)
    }

    #[test]
    fn shared_mapping_aliases_the_same_pages_and_enforces_guest_permissions() {
        let (mut source, backing) = source_backing();
        let mut target = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        let mut shared = KernelSharedMemory::new(7, 1, 1, 3, 1, backing).unwrap();

        shared.map_into(&mut target, 0x20_000, PAGE_SIZE * 2, 1).unwrap();
        let mut bytes = [0u8; 4];
        target.read(0x20_000, &mut bytes).unwrap();
        assert_eq!(bytes, [0x31, 0x32, 0x33, 0x34]);
        assert_eq!(
            target.write(0x20_000, &[0xAA]),
            Err(MemoryError::PermissionDenied),
        );

        assert!(matches!(
            shared.map_into(&mut target, 0x30_000, PAGE_SIZE * 2, 3),
            Err(KernelSharedMemoryError::InvalidPermission),
        ));
        shared.unmap_from(&mut target, 0x20_000, PAGE_SIZE * 2).unwrap();

        source.write(0x10_000, &[0x44, 0x45, 0x46, 0x47]).unwrap();
        assert_eq!(shared.has_mappings(), false);
    }

    #[test]
    fn writable_guest_alias_updates_source_pages_without_copying() {
        let (mut source, backing) = source_backing();
        let mut target = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        let mut shared = KernelSharedMemory::new(8, 1, 1, 3, 3, backing).unwrap();
        shared.map_into(&mut target, 0x30_000, PAGE_SIZE * 2, 3).unwrap();

        target.write(0x30_000, &[9, 8, 7, 6]).unwrap();
        let mut observed = [0u8; 4];
        source.read(0x10_000, &mut observed).unwrap();
        assert_eq!(observed, [9, 8, 7, 6]);
    }

    #[test]
    fn stale_unmap_does_not_remove_a_replacement_mapping() {
        let (_source, backing) = source_backing();
        let mut target = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        let mut shared = KernelSharedMemory::new(9, 1, 1, 3, 3, backing).unwrap();
        shared.map_into(&mut target, 0x40_000, PAGE_SIZE * 2, 3).unwrap();

        target.unmap(0x40_000).unwrap();
        target.map(0x40_000, PAGE_SIZE * 2, Permissions::READ_WRITE, None).unwrap();
        target.write(0x40_000, &[0xEE, 0xEF]).unwrap();

        assert_eq!(
            shared.unmap_from(&mut target, 0x40_000, PAGE_SIZE * 2),
            Err(KernelSharedMemoryError::InvalidMapping),
        );
        let mut replacement = [0u8; 2];
        target.read(0x40_000, &mut replacement).unwrap();
        assert_eq!(replacement, [0xEE, 0xEF]);
        assert!(!shared.has_mappings());
    }

    #[test]
    fn creator_and_other_process_receive_distinct_shared_memory_permissions() {
        let backing = GuestMemorySharedRegion::try_zeroed(PAGE_SIZE * 2).unwrap();
        let mut shared = KernelSharedMemory::new(11, 0xA1, 7, 3, 1, backing).unwrap();
        assert_eq!(shared.permission_for_process(0xA1, 7), Ok(3));
        assert_eq!(shared.permission_for_process(0xA1, 8), Ok(1));
        assert_eq!(shared.permission_for_process(0xA2, 7), Ok(1));

        let mut owner = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        shared.map_into_for_process(0xA1, 7, &mut owner, 0x50_000, PAGE_SIZE * 2, 3)
            .unwrap();
        owner.write(0x50_000, &[0x51]).unwrap();
        let mut observer = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        assert_eq!(
            shared.map_into_for_process(0xA1, 8, &mut observer, 0x60_000, PAGE_SIZE * 2, 3),
            Err(KernelSharedMemoryError::InvalidPermission),
        );
        shared.map_into_for_process(0xA1, 8, &mut observer, 0x60_000, PAGE_SIZE * 2, 1)
            .unwrap();
        let mut byte = [0u8; 1];
        observer.read(0x60_000, &mut byte).unwrap();
        assert_eq!(byte, [0x51]);
    }

    #[test]
    fn sparse_zero_backing_reads_zero_and_alias_writes_share_pages() {
        let backing = GuestMemorySharedRegion::try_zeroed(PAGE_SIZE * 2).unwrap();
        let mut first = KernelSharedMemory::new(12, 1, 1, 3, 3, backing.clone()).unwrap();
        let mut second = KernelSharedMemory::new(12, 1, 1, 3, 3, backing).unwrap();
        let mut a = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        let mut b = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        first.map_into(&mut a, 0x70_000, PAGE_SIZE * 2, 3).unwrap();
        second.map_into(&mut b, 0x80_000, PAGE_SIZE * 2, 3).unwrap();
        let mut zero = [0xFF; 4];
        b.read(0x80_000, &mut zero).unwrap();
        assert_eq!(zero, [0; 4]);
        a.write(0x70_000, &[4, 3, 2, 1]).unwrap();
        let mut observed = [0u8; 4];
        b.read(0x80_000, &mut observed).unwrap();
        assert_eq!(observed, [4, 3, 2, 1]);
    }

    #[test]
    fn shared_memory_rejects_write_only_and_invalid_owner_identity() {
        let backing = GuestMemorySharedRegion::try_zeroed(PAGE_SIZE).unwrap();
        assert!(matches!(
            KernelSharedMemory::new(13, 1, 1, 2, 1, backing.clone()),
            Err(KernelSharedMemoryError::InvalidPermission),
        ));
        assert!(matches!(
            KernelSharedMemory::new(13, 0, 1, 3, 1, backing),
            Err(KernelSharedMemoryError::InvalidArgument),
        ));
    }

    #[test]
    fn transfer_keeps_the_same_object_identity_and_backing_permissions() {
        let (_source, backing) = source_backing();
        let shared = KernelSharedMemory::new(10, 1, 1, 3, 1, backing).unwrap();
        let transfer = shared.export_transfer();
        let imported = KernelSharedMemory::from_transfer(&transfer).unwrap();
        assert!(imported.matches_transfer(&transfer));
        assert_eq!(transfer.object_id(), 10);
        assert_eq!(transfer.size(), PAGE_SIZE * 2);
        assert_eq!(transfer.guest_permission(), 1);
    }
}
