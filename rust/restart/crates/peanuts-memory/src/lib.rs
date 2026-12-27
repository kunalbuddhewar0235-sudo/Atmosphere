//! Bounded, sparse guest address space used by the clean Rust rewrite.

use std::collections::{BTreeMap, HashMap};

/// Guest page size used by the address-space manager.
pub const PAGE_SIZE: usize = 4096;

/// Guest memory access permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Permissions(u8);

impl Permissions {
    /// Read access.
    pub const READ: Self = Self(1);
    /// Write access.
    pub const WRITE: Self = Self(2);
    /// Instruction-fetch access.
    pub const EXECUTE: Self = Self(4);
    /// Read/write access.
    pub const READ_WRITE: Self = Self(3);
    /// Read/execute access.
    pub const READ_EXECUTE: Self = Self(5);
    /// Read/write/execute access for controlled loader setup and tests.
    pub const ALL: Self = Self(7);

    /// Returns true when all requested permission bits are present.
    pub const fn contains(self, requested: Self) -> bool {
        self.0 & requested.0 == requested.0
    }

    const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Address-space operation failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryError {
    /// The mapping or access range has zero length.
    EmptyRange,
    /// Address or length is not page aligned where required.
    Misaligned,
    /// Address arithmetic overflowed.
    AddressOverflow,
    /// The requested mapping exceeds the guest address limit.
    OutsideAddressLimit,
    /// The mapping overlaps an existing mapping.
    Overlap,
    /// The guest-memory budget would be exceeded.
    BudgetExceeded,
    /// No mapping contains the entire requested access.
    Unmapped,
    /// The mapping does not grant the requested permission.
    PermissionDenied,
    /// No memory was available for sparse backing pages.
    AllocationFailed,
    /// A mapped page could not be resolved after validation.
    InternalPageMissing,
}

/// A logical guest mapping. Backing pages are allocated only when written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// First guest virtual address.
    pub base: u64,
    /// Exclusive end address.
    pub end: u64,
    /// Access permissions.
    pub permissions: Permissions,
}

impl Region {
    /// Returns the mapped byte length.
    pub const fn len(self) -> u64 {
        self.end - self.base
    }

    /// Returns whether the mapping has zero length.
    pub const fn is_empty(self) -> bool {
        self.base == self.end
    }
}

/// Guest address space with lazy 4 KiB backing pages.
#[derive(Debug)]
pub struct GuestMemory {
    address_limit: u64,
    budget_bytes: u64,
    mapped_bytes: u64,
    regions: BTreeMap<u64, Region>,
    pages: HashMap<u64, Vec<u8>>,
}

impl GuestMemory {
    /// Creates an empty address space. No guest backing memory is allocated.
    pub fn new(address_limit: u64, budget_bytes: u64) -> Self {
        Self {
            address_limit,
            budget_bytes,
            mapped_bytes: 0,
            regions: BTreeMap::new(),
            pages: HashMap::new(),
        }
    }

    /// Returns the logical mapped byte count.
    pub const fn mapped_bytes(&self) -> u64 {
        self.mapped_bytes
    }

    /// Returns the configured logical memory budget.
    pub const fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    /// Returns the number of host pages currently allocated.
    pub fn resident_page_count(&self) -> usize {
        self.pages.len()
    }

    /// Maps a page-aligned guest range without allocating backing pages.
    pub fn map(
        &mut self,
        base: u64,
        byte_len: u64,
        permissions: Permissions,
    ) -> Result<Region, MemoryError> {
        if byte_len == 0 {
            return Err(MemoryError::EmptyRange);
        }
        if !base.is_multiple_of(PAGE_SIZE as u64)
            || !byte_len.is_multiple_of(PAGE_SIZE as u64)
        {
            return Err(MemoryError::Misaligned);
        }
        if permissions.is_empty() {
            return Err(MemoryError::PermissionDenied);
        }
        let end = base.checked_add(byte_len).ok_or(MemoryError::AddressOverflow)?;
        if end > self.address_limit {
            return Err(MemoryError::OutsideAddressLimit);
        }
        if let Some((_, previous)) = self.regions.range(..=base).next_back()
            && previous.end > base
        {
            return Err(MemoryError::Overlap);
        }
        if let Some((next_base, _)) = self.regions.range(base..).next()
            && *next_base < end
        {
            return Err(MemoryError::Overlap);
        }
        let new_total = self.mapped_bytes
            .checked_add(byte_len)
            .ok_or(MemoryError::AddressOverflow)?;
        if new_total > self.budget_bytes {
            return Err(MemoryError::BudgetExceeded);
        }

        let region = Region { base, end, permissions };
        self.regions.insert(base, region);
        self.mapped_bytes = new_total;
        Ok(region)
    }

    /// Unmaps an entire region by its exact base address.
    pub fn unmap(&mut self, base: u64) -> Result<Region, MemoryError> {
        let region = self.regions.remove(&base).ok_or(MemoryError::Unmapped)?;
        self.mapped_bytes = self.mapped_bytes.saturating_sub(region.len());
        let first_page = region.base / PAGE_SIZE as u64;
        let end_page = region.end / PAGE_SIZE as u64;
        self.pages.retain(|page, _| *page < first_page || *page >= end_page);
        Ok(region)
    }

    /// Checks a non-empty guest range against mapping and permissions.
    pub fn validate(
        &self,
        address: u64,
        byte_len: u64,
        required: Permissions,
    ) -> Result<(), MemoryError> {
        self.find_region(address, byte_len, required).map(|_| ())
    }

    /// Reads bytes into an existing buffer. Unwritten mapped pages read as zero.
    pub fn read_into(
        &self,
        address: u64,
        output: &mut [u8],
        required: Permissions,
    ) -> Result<(), MemoryError> {
        let byte_len = u64::try_from(output.len()).map_err(|_| MemoryError::AddressOverflow)?;
        self.find_region(address, byte_len, required)?;
        let mut guest_address = address;
        let mut output_offset = 0usize;
        while output_offset < output.len() {
            let page_number = guest_address / PAGE_SIZE as u64;
            let page_offset = (guest_address % PAGE_SIZE as u64) as usize;
            let count = (PAGE_SIZE - page_offset).min(output.len() - output_offset);
            if let Some(page) = self.pages.get(&page_number) {
                output[output_offset..output_offset + count]
                    .copy_from_slice(&page[page_offset..page_offset + count]);
            } else {
                output[output_offset..output_offset + count].fill(0);
            }
            guest_address = guest_address
                .checked_add(count as u64)
                .ok_or(MemoryError::AddressOverflow)?;
            output_offset += count;
        }
        Ok(())
    }

    /// Allocates required pages before mutation, then writes the complete range.
    pub fn write(&mut self, address: u64, input: &[u8]) -> Result<(), MemoryError> {
        let byte_len = u64::try_from(input.len()).map_err(|_| MemoryError::AddressOverflow)?;
        self.find_region(address, byte_len, Permissions::WRITE)?;
        let end = address.checked_add(byte_len).ok_or(MemoryError::AddressOverflow)?;
        let first_page = address / PAGE_SIZE as u64;
        let last_page = (end - 1) / PAGE_SIZE as u64;
        let page_count = usize::try_from(last_page - first_page + 1)
            .map_err(|_| MemoryError::AddressOverflow)?;

        let mut staged_pages = Vec::new();
        staged_pages.try_reserve_exact(page_count)
            .map_err(|_| MemoryError::AllocationFailed)?;
        for page_number in first_page..=last_page {
            if self.pages.contains_key(&page_number) {
                continue;
            }
            let mut page = Vec::new();
            page.try_reserve_exact(PAGE_SIZE)
                .map_err(|_| MemoryError::AllocationFailed)?;
            page.resize(PAGE_SIZE, 0);
            staged_pages.push((page_number, page));
        }
        self.pages.try_reserve(staged_pages.len())
            .map_err(|_| MemoryError::AllocationFailed)?;
        for (page_number, page) in staged_pages {
            self.pages.insert(page_number, page);
        }

        let mut guest_address = address;
        let mut input_offset = 0usize;
        while input_offset < input.len() {
            let page_number = guest_address / PAGE_SIZE as u64;
            let page_offset = (guest_address % PAGE_SIZE as u64) as usize;
            let count = (PAGE_SIZE - page_offset).min(input.len() - input_offset);
            let page = self.pages.get_mut(&page_number)
                .ok_or(MemoryError::InternalPageMissing)?;
            page[page_offset..page_offset + count]
                .copy_from_slice(&input[input_offset..input_offset + count]);
            guest_address = guest_address
                .checked_add(count as u64)
                .ok_or(MemoryError::AddressOverflow)?;
            input_offset += count;
        }
        Ok(())
    }

    fn find_region(
        &self,
        address: u64,
        byte_len: u64,
        required: Permissions,
    ) -> Result<Region, MemoryError> {
        if byte_len == 0 {
            return Err(MemoryError::EmptyRange);
        }
        let end = address.checked_add(byte_len).ok_or(MemoryError::AddressOverflow)?;
        let (_, region) = self.regions.range(..=address).next_back()
            .ok_or(MemoryError::Unmapped)?;
        if address < region.base || end > region.end {
            return Err(MemoryError::Unmapped);
        }
        if !region.permissions.contains(required) {
            return Err(MemoryError::PermissionDenied);
        }
        Ok(*region)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapped_memory() -> GuestMemory {
        let mut memory = GuestMemory::new(0x20_000, 0x10_000);
        assert!(memory.map(0x1000, PAGE_SIZE as u64 * 2, Permissions::READ_WRITE).is_ok());
        memory
    }

    #[test]
    fn maps_without_eager_backing_allocation() {
        let memory = mapped_memory();
        assert_eq!(memory.mapped_bytes(), PAGE_SIZE as u64 * 2);
        assert_eq!(memory.resident_page_count(), 0);
    }

    #[test]
    fn unwritten_pages_are_zero() {
        let memory = mapped_memory();
        let mut bytes = [0xff; 8];
        assert!(memory.read_into(0x1000, &mut bytes, Permissions::READ).is_ok());
        assert_eq!(bytes, [0; 8]);
    }

    #[test]
    fn writes_and_reads_across_page_boundary() {
        let mut memory = mapped_memory();
        let input = [0x5a; 24];
        assert!(memory.write(0x1ff4, &input).is_ok());
        let mut output = [0; 24];
        assert!(memory.read_into(0x1ff4, &mut output, Permissions::READ).is_ok());
        assert_eq!(output, input);
        assert_eq!(memory.resident_page_count(), 2);
    }

    #[test]
    fn rejects_write_to_read_only_mapping() {
        let mut memory = GuestMemory::new(0x8000, 0x1000);
        assert!(memory.map(0x1000, 0x1000, Permissions::READ).is_ok());
        assert_eq!(memory.write(0x1000, &[1]), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn rejects_partial_overlap_without_mutating_map() {
        let mut memory = mapped_memory();
        assert_eq!(memory.map(0x2000, 0x1000, Permissions::READ), Err(MemoryError::Overlap));
        assert_eq!(memory.mapped_bytes(), PAGE_SIZE as u64 * 2);
    }

    #[test]
    fn rejects_budget_overrun() {
        let mut memory = GuestMemory::new(0x10_000, 0x1000);
        assert!(memory.map(0x1000, 0x1000, Permissions::READ).is_ok());
        assert_eq!(memory.map(0x3000, 0x1000, Permissions::READ), Err(MemoryError::BudgetExceeded));
    }

    #[test]
    fn unmap_releases_sparse_pages_and_budget() {
        let mut memory = mapped_memory();
        assert!(memory.write(0x1000, &[7, 8, 9]).is_ok());
        assert_eq!(memory.resident_page_count(), 1);
        assert!(memory.unmap(0x1000).is_ok());
        assert_eq!(memory.mapped_bytes(), 0);
        assert_eq!(memory.resident_page_count(), 0);
    }

    #[test]
    fn rejects_address_overflow() {
        let mut memory = GuestMemory::new(u64::MAX, u64::MAX);
        assert_eq!(
            memory.map(u64::MAX - 4095, PAGE_SIZE as u64, Permissions::READ),
            Err(MemoryError::AddressOverflow)
        );
    }
}
