//! Sparse, permission-checked guest virtual memory owned entirely by Rust.
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}
impl Permissions {
    pub const READ: Self = Self { read: true, write: false, execute: false };
    pub const READ_WRITE: Self = Self { read: true, write: true, execute: false };
    pub const READ_EXECUTE: Self = Self { read: true, write: false, execute: true };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryError {
    EmptyMapping,
    AddressOverflow,
    BudgetExceeded,
    OverlappingMapping,
    MissingMapping,
    PermissionDenied,
    InvalidInput,
    AllocationFailure,
    VersionExhausted,
}

#[derive(Clone, Debug)]
struct Region {
    end: u64,
    permissions: Permissions,
    bytes: Vec<u8>,
    write_version: u64,
}

#[derive(Clone, Debug)]
pub struct GuestMemory {
    budget_bytes: u64,
    mapped_bytes: u64,
    regions: BTreeMap<u64, Region>,
}

impl GuestMemory {
    pub fn new(budget_bytes: u64) -> Result<Self, MemoryError> {
        if budget_bytes == 0 {
            return Err(MemoryError::InvalidInput);
        }
        Ok(Self { budget_bytes, mapped_bytes: 0, regions: BTreeMap::new() })
    }

    pub fn budget_bytes(&self) -> u64 { self.budget_bytes }
    pub fn mapped_bytes(&self) -> u64 { self.mapped_bytes }
    pub fn region_count(&self) -> usize { self.regions.len() }

    pub fn map(
        &mut self,
        base: u64,
        size: usize,
        permissions: Permissions,
        initial: Option<&[u8]>,
    ) -> Result<(), MemoryError> {
        if size == 0 { return Err(MemoryError::EmptyMapping); }
        if !permissions.read && !permissions.write && !permissions.execute {
            return Err(MemoryError::InvalidInput);
        }
        if initial.is_some_and(|bytes| bytes.len() > size) {
            return Err(MemoryError::InvalidInput);
        }
        let size64 = u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?;
        let end = base.checked_add(size64).ok_or(MemoryError::AddressOverflow)?;
        let new_total = self.mapped_bytes.checked_add(size64).ok_or(MemoryError::BudgetExceeded)?;
        if new_total > self.budget_bytes { return Err(MemoryError::BudgetExceeded); }

        if let Some((&prior_base, prior)) = self.regions.range(..=base).next_back() {
            if prior.end > base || prior_base == base {
                return Err(MemoryError::OverlappingMapping);
            }
        }
        if let Some((&next_base, _)) = self.regions.range(base..).next() {
            if next_base < end { return Err(MemoryError::OverlappingMapping); }
        }

        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| MemoryError::AllocationFailure)?;
        bytes.resize(size, 0);
        if let Some(source) = initial {
            bytes[..source.len()].copy_from_slice(source);
        }
        self.regions.insert(base, Region { end, permissions, bytes, write_version: 1 });
        self.mapped_bytes = new_total;
        Ok(())
    }

    pub fn unmap(&mut self, base: u64) -> Result<(), MemoryError> {
        let region = self.regions.remove(&base).ok_or(MemoryError::MissingMapping)?;
        self.mapped_bytes = self.mapped_bytes.saturating_sub(region.end - base);
        Ok(())
    }

    fn range_regions(
        &self,
        address: u64,
        size: usize,
        require_read: bool,
        require_write: bool,
        require_execute: bool,
    ) -> Result<Vec<(u64, usize, usize)>, MemoryError> {
        if size == 0 { return Err(MemoryError::InvalidInput); }
        let end = address.checked_add(u64::try_from(size).map_err(|_| MemoryError::AddressOverflow)?)
            .ok_or(MemoryError::AddressOverflow)?;
        let mut cursor = address;
        let mut result = Vec::new();
        while cursor < end {
            let (&base, region) = self.regions.range(..=cursor).next_back()
                .ok_or(MemoryError::MissingMapping)?;
            if cursor < base || cursor >= region.end {
                return Err(MemoryError::MissingMapping);
            }
            if (require_read && !region.permissions.read)
                || (require_write && !region.permissions.write)
                || (require_execute && !region.permissions.execute)
            {
                return Err(MemoryError::PermissionDenied);
            }
            let chunk_end = end.min(region.end);
            let start_offset = usize::try_from(cursor - base).map_err(|_| MemoryError::AddressOverflow)?;
            let chunk_size = usize::try_from(chunk_end - cursor).map_err(|_| MemoryError::AddressOverflow)?;
            result.push((base, start_offset, chunk_size));
            cursor = chunk_end;
        }
        Ok(result)
    }

    pub fn read(&self, address: u64, output: &mut [u8]) -> Result<(), MemoryError> {
        let spans = self.range_regions(address, output.len(), true, false, false)?;
        let mut offset = 0;
        for (base, start, len) in spans {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            output[offset..offset + len].copy_from_slice(&region.bytes[start..start + len]);
            offset += len;
        }
        Ok(())
    }

    pub fn write(&mut self, address: u64, input: &[u8]) -> Result<(), MemoryError> {
        let spans = self.range_regions(address, input.len(), false, true, false)?;
        // Preflight every touched version before exposing any written bytes.
        for (base, _, _) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            if region.write_version == u64::MAX { return Err(MemoryError::VersionExhausted); }
        }
        let mut offset = 0;
        for (base, start, len) in spans {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            region.bytes[start..start + len].copy_from_slice(&input[offset..offset + len]);
            region.write_version += 1;
            offset += len;
        }
        Ok(())
    }

    pub fn fetch_u32(&self, address: u64) -> Result<u32, MemoryError> {
        if address & 3 != 0 { return Err(MemoryError::InvalidInput); }
        let spans = self.range_regions(address, 4, false, false, true)?;
        if spans.len() != 1 { return Err(MemoryError::MissingMapping); }
        let (base, start, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        Ok(u32::from_le_bytes(region.bytes[start..start + 4].try_into().map_err(|_| MemoryError::InvalidInput)?))
    }

    pub fn read_u64(&self, address: u64) -> Result<u64, MemoryError> {
        let mut bytes = [0u8; 8];
        self.read(address, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }
    pub fn write_u64(&mut self, address: u64, value: u64) -> Result<(), MemoryError> {
        self.write(address, &value.to_le_bytes())
    }

    /// Read an aligned 64-bit exclusive value and its region write generation.
    pub fn load_exclusive_u64(&self, address: u64) -> Result<(u64, u64), MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        let spans = self.range_regions(address, 8, true, false, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        let (base, start, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        let value = u64::from_le_bytes(region.bytes[start..start + 8].try_into().map_err(|_| MemoryError::InvalidInput)?);
        Ok((value, region.write_version))
    }

    /// Store exclusive only if no write to the containing region intervened.
    pub fn store_exclusive_u64(
        &mut self,
        address: u64,
        expected_version: u64,
        value: u64,
    ) -> Result<bool, MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        let spans = self.range_regions(address, 8, false, true, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        let (base, start, _) = spans[0];
        let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
        if region.write_version != expected_version { return Ok(false); }
        if region.write_version == u64::MAX { return Err(MemoryError::VersionExhausted); }
        region.bytes[start..start + 8].copy_from_slice(&value.to_le_bytes());
        region.write_version += 1;
        Ok(true)
    }

    pub fn is_empty(&self) -> bool { self.regions.is_empty() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_reads_writes_and_enforces_permissions() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        memory.write_u64(0x1000, 0x1122334455667788).unwrap();
        assert_eq!(memory.read_u64(0x1000).unwrap(), 0x1122334455667788);
        assert_eq!(
            memory.fetch_u32(0x1000),
            Err(MemoryError::PermissionDenied)
        );
    }

    #[test]
    fn rejects_overlap_overflow_and_budget_exhaustion() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 2048, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.map(0x1800, 2048, Permissions::READ_WRITE, None), Err(MemoryError::OverlappingMapping));
        assert_eq!(memory.map(u64::MAX - 2, 8, Permissions::READ_WRITE, None), Err(MemoryError::AddressOverflow));
        assert_eq!(memory.map(0x3000, 2049, Permissions::READ_WRITE, None), Err(MemoryError::BudgetExceeded));
    }

    #[test]
    fn cross_region_transfer_requires_contiguous_permissions() {
        let mut memory = GuestMemory::new(64).unwrap();
        memory.map(0x1000, 4, Permissions::READ_WRITE, Some(&[1,2,3,4])).unwrap();
        memory.map(0x1004, 4, Permissions::READ, Some(&[5,6,7,8])).unwrap();
        let mut bytes = [0u8; 8];
        memory.read(0x1000, &mut bytes).unwrap();
        assert_eq!(bytes, [1,2,3,4,5,6,7,8]);
        assert_eq!(memory.write(0x1000, &bytes), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn exclusive_store_observes_intervening_writes() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        let (_, version) = memory.load_exclusive_u64(0x1000).unwrap();
        memory.write_u64(0x1000, 9).unwrap();
        assert_eq!(memory.store_exclusive_u64(0x1000, version, 11).unwrap(), false);
        let (_, version) = memory.load_exclusive_u64(0x1000).unwrap();
        assert_eq!(memory.store_exclusive_u64(0x1000, version, 11).unwrap(), true);
        assert_eq!(memory.read_u64(0x1000).unwrap(), 11);
    }
}
