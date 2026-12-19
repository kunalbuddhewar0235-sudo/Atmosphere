//! Sparse, permission-checked guest virtual memory owned entirely by Rust.
//! Logical mappings reserve guest address space; 4 KiB host backing pages are
//! committed lazily on writes, keeping large guest heaps sparse.
use std::collections::BTreeMap;

pub const PAGE_SIZE: usize = 4096;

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
    BackingBudgetExceeded,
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
    size: usize,
    permissions: Permissions,
    pages: BTreeMap<usize, Vec<u8>>,
    write_version: u64,
}

#[derive(Clone, Debug)]
pub struct GuestMemory {
    budget_bytes: u64,
    backing_budget_bytes: u64,
    mapped_bytes: u64,
    committed_bytes: u64,
    regions: BTreeMap<u64, Region>,
}

impl GuestMemory {
    pub fn new(budget_bytes: u64) -> Result<Self, MemoryError> {
        if budget_bytes == 0 { return Err(MemoryError::InvalidInput); }
        // Small unit-test regions still need one host page for their first write.
        Ok(Self {
            budget_bytes,
            backing_budget_bytes: budget_bytes.max(PAGE_SIZE as u64),
            mapped_bytes: 0,
            committed_bytes: 0,
            regions: BTreeMap::new(),
        })
    }

    pub fn budget_bytes(&self) -> u64 { self.budget_bytes }
    pub fn backing_budget_bytes(&self) -> u64 { self.backing_budget_bytes }
    pub fn mapped_bytes(&self) -> u64 { self.mapped_bytes }
    pub fn committed_bytes(&self) -> u64 { self.committed_bytes }
    pub fn region_count(&self) -> usize { self.regions.len() }
    pub fn is_empty(&self) -> bool { self.regions.is_empty() }

    fn zero_page() -> Result<Vec<u8>, MemoryError> {
        let mut page = Vec::new();
        page.try_reserve_exact(PAGE_SIZE).map_err(|_| MemoryError::AllocationFailure)?;
        page.resize(PAGE_SIZE, 0);
        Ok(page)
    }

    fn page_count(size: usize) -> usize {
        size / PAGE_SIZE + if size % PAGE_SIZE != 0 { 1 } else { 0 }
    }

    pub fn map(
        &mut self,
        base: u64,
        size: usize,
        permissions: Permissions,
        initial: Option<&[u8]>,
    ) -> Result<(), MemoryError> {
        self.map_with_data(base, size, permissions, 0, initial)
    }

    /// Map a region and initialize a bounded byte range at an offset within it.
    /// Uninitialized pages stay uncommitted and read as zeros.
    pub fn map_with_data(
        &mut self,
        base: u64,
        size: usize,
        permissions: Permissions,
        initial_offset: usize,
        initial: Option<&[u8]>,
    ) -> Result<(), MemoryError> {
        if size == 0 { return Err(MemoryError::EmptyMapping); }
        if !permissions.read && !permissions.write && !permissions.execute {
            return Err(MemoryError::InvalidInput);
        }
        let initial_bytes = initial.unwrap_or(&[]);
        let initial_end = initial_offset.checked_add(initial_bytes.len())
            .ok_or(MemoryError::InvalidInput)?;
        if initial_end > size { return Err(MemoryError::InvalidInput); }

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

        let first_page = if initial_bytes.is_empty() { 0 } else { initial_offset / PAGE_SIZE };
        let last_page = if initial_bytes.is_empty() { 0 } else { (initial_end - 1) / PAGE_SIZE };
        let initial_page_count = if initial_bytes.is_empty() { 0 } else { last_page - first_page + 1 };
        let additional_backing = (initial_page_count as u64)
            .checked_mul(PAGE_SIZE as u64)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let new_committed = self.committed_bytes
            .checked_add(additional_backing)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        if new_committed > self.backing_budget_bytes {
            return Err(MemoryError::BackingBudgetExceeded);
        }

        let mut pages = BTreeMap::new();
        if !initial_bytes.is_empty() {
            for page_index in first_page..=last_page {
                let page_start = page_index * PAGE_SIZE;
                let page_end = page_start + PAGE_SIZE;
                let copy_start = initial_offset.max(page_start);
                let copy_end = initial_end.min(page_end);
                let source_start = copy_start - initial_offset;
                let source_end = copy_end - initial_offset;
                let mut page = Self::zero_page()?;
                page[copy_start - page_start..copy_end - page_start]
                    .copy_from_slice(&initial_bytes[source_start..source_end]);
                pages.insert(page_index, page);
            }
        }

        self.regions.insert(base, Region {
            end, size, permissions, pages, write_version: 1,
        });
        self.mapped_bytes = new_total;
        self.committed_bytes = new_committed;
        Ok(())
    }

    pub fn unmap(&mut self, base: u64) -> Result<(), MemoryError> {
        let region = self.regions.remove(&base).ok_or(MemoryError::MissingMapping)?;
        self.mapped_bytes = self.mapped_bytes.saturating_sub(region.end - base);
        self.committed_bytes = self.committed_bytes.saturating_sub(
            (region.pages.len() as u64) * PAGE_SIZE as u64,
        );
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

    fn copy_from_spans(
        &self,
        spans: &[(u64, usize, usize)],
        output: &mut [u8],
    ) -> Result<(), MemoryError> {
        let mut output_offset = 0usize;
        for (base, region_offset, mut remaining) in spans.iter().copied() {
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            let mut cursor = region_offset;
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let destination = &mut output[output_offset..output_offset + chunk];
                if let Some(page) = region.pages.get(&page_index) {
                    destination.copy_from_slice(&page[page_offset..page_offset + chunk]);
                } else {
                    destination.fill(0);
                }
                cursor += chunk;
                output_offset += chunk;
                remaining -= chunk;
            }
        }
        Ok(())
    }

    pub fn read(&self, address: u64, output: &mut [u8]) -> Result<(), MemoryError> {
        let spans = self.range_regions(address, output.len(), true, false, false)?;
        self.copy_from_spans(&spans, output)
    }

    /// Validate a loader target against the actual guest mapping permissions.
    /// This does not modify memory or commit pages.
    pub(crate) fn validate_writable_range(
        &self,
        address: u64,
        size: usize,
    ) -> Result<(), MemoryError> {
        self.range_regions(address, size, false, true, false).map(|_| ())
    }


    pub fn write(&mut self, address: u64, input: &[u8]) -> Result<(), MemoryError> {
        let spans = self.range_regions(address, input.len(), false, true, false)?;
        self.write_spans(spans, input)
    }

    /// Initializes mapped bytes from trusted loader code without granting guest
    /// write permission. This is crate-private so guest execution cannot use it
    /// to bypass W^X or other region permissions.
    pub(crate) fn initialize(
        &mut self,
        address: u64,
        input: &[u8],
    ) -> Result<(), MemoryError> {
        let spans = self.range_regions(address, input.len(), false, false, false)?;
        self.write_spans(spans, input)
    }

    /// Initializes several fixed-width loader patches as one transaction.
    ///
    /// All ranges and page-budget requirements are validated and all missing
    /// pages are allocated before any guest-visible bytes are changed. This is
    /// reserved for trusted loader operations such as a batch of ELF relocations;
    /// guest stores must continue to use permission-checked `write`.
    pub(crate) fn initialize_many_u64(
        &mut self,
        writes: &[(u64, [u8; 8])],
    ) -> Result<(), MemoryError> {
        if writes.is_empty() {
            return Ok(());
        }

        let mut operations: Vec<(Vec<(u64, usize, usize)>, [u8; 8])> = Vec::new();
        operations.try_reserve_exact(writes.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut region_bases = Vec::new();
        region_bases.try_reserve_exact(writes.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        let mut missing_pages = Vec::<(u64, usize)>::new();
        missing_pages.try_reserve_exact(writes.len())
            .map_err(|_| MemoryError::AllocationFailure)?;

        for (address, value) in writes {
            if address & 7 != 0 {
                return Err(MemoryError::InvalidInput);
            }
            let spans = self.range_regions(*address, value.len(), false, false, false)?;
            if spans.len() != 1 || spans[0].2 != value.len() {
                return Err(MemoryError::InvalidInput);
            }
            let (base, region_offset, _) = spans[0];
            let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
            if region.write_version == u64::MAX {
                return Err(MemoryError::VersionExhausted);
            }
            region_bases.push(base);

            // An aligned 8-byte slot cannot cross a 4 KiB page boundary.
            let page_index = region_offset / PAGE_SIZE;
            if !region.pages.contains_key(&page_index) {
                missing_pages.push((base, page_index));
            }
            operations.push((spans, *value));
        }

        region_bases.sort_unstable();
        region_bases.dedup();
        missing_pages.sort_unstable();
        missing_pages.dedup();

        // Each touched region's version is incremented exactly once.
        for base in &region_bases {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            if region.write_version == u64::MAX {
                return Err(MemoryError::VersionExhausted);
            }
        }

        let additional_backing = u64::try_from(missing_pages.len())
            .map_err(|_| MemoryError::BackingBudgetExceeded)?
            .checked_mul(PAGE_SIZE as u64)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let new_committed = self.committed_bytes
            .checked_add(additional_backing)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        if new_committed > self.backing_budget_bytes {
            return Err(MemoryError::BackingBudgetExceeded);
        }

        let mut staged_pages = Vec::<(u64, usize, Vec<u8>)>::new();
        staged_pages.try_reserve_exact(missing_pages.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for (base, page_index) in missing_pages {
            staged_pages.push((base, page_index, Self::zero_page()?));
        }

        // No validation or fallible allocation remains after this point.
        for (base, page_index, page) in staged_pages {
            self.regions.get_mut(&base)
                .ok_or(MemoryError::MissingMapping)?
                .pages.insert(page_index, page);
        }

        for (spans, value) in operations {
            let (base, region_offset, length) = spans[0];
            debug_assert_eq!(length, 8);
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            let page_index = region_offset / PAGE_SIZE;
            let page_offset = region_offset % PAGE_SIZE;
            let page = region.pages.get_mut(&page_index).ok_or(MemoryError::MissingMapping)?;
            page[page_offset..page_offset + 8].copy_from_slice(&value);
        }

        for base in region_bases {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            region.write_version += 1;
        }
        self.committed_bytes = new_committed;
        Ok(())
    }


    fn write_spans(
        &mut self,
        spans: Vec<(u64, usize, usize)>,
        input: &[u8],
    ) -> Result<(), MemoryError> {
        // Validate every region generation before allocating or copying.
        for (base, _, _) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            if region.write_version == u64::MAX {
                return Err(MemoryError::VersionExhausted);
            }
        }

        // Stage every missing page before changing guest-visible bytes.
        let mut missing = Vec::<(u64, usize)>::new();
        for (base, region_offset, len) in &spans {
            let region = self.regions.get(base).ok_or(MemoryError::MissingMapping)?;
            let first = *region_offset / PAGE_SIZE;
            let last = (*region_offset + *len - 1) / PAGE_SIZE;
            for page_index in first..=last {
                if !region.pages.contains_key(&page_index) {
                    missing.push((*base, page_index));
                }
            }
        }
        missing.sort_unstable();
        missing.dedup();
        let additional_backing = (missing.len() as u64)
            .checked_mul(PAGE_SIZE as u64)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        let new_committed = self.committed_bytes
            .checked_add(additional_backing)
            .ok_or(MemoryError::BackingBudgetExceeded)?;
        if new_committed > self.backing_budget_bytes {
            return Err(MemoryError::BackingBudgetExceeded);
        }

        let mut staged = Vec::<(u64, usize, Vec<u8>)>::new();
        staged.try_reserve_exact(missing.len())
            .map_err(|_| MemoryError::AllocationFailure)?;
        for (base, page_index) in missing {
            staged.push((base, page_index, Self::zero_page()?));
        }
        for (base, page_index, page) in staged {
            self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?
                .pages.insert(page_index, page);
        }

        let mut input_offset = 0usize;
        for (base, region_offset, mut remaining) in spans {
            let region = self.regions.get_mut(&base).ok_or(MemoryError::MissingMapping)?;
            let mut cursor = region_offset;
            while remaining != 0 {
                let page_index = cursor / PAGE_SIZE;
                let page_offset = cursor % PAGE_SIZE;
                let chunk = remaining.min(PAGE_SIZE - page_offset);
                let page = region.pages.get_mut(&page_index).ok_or(MemoryError::MissingMapping)?;
                page[page_offset..page_offset + chunk]
                    .copy_from_slice(&input[input_offset..input_offset + chunk]);
                cursor += chunk;
                input_offset += chunk;
                remaining -= chunk;
            }
            region.write_version += 1;
        }
        self.committed_bytes = new_committed;
        Ok(())
    }

    pub fn fetch_u32(&self, address: u64) -> Result<u32, MemoryError> {
        if address & 3 != 0 { return Err(MemoryError::InvalidInput); }
        let spans = self.range_regions(address, 4, false, false, true)?;
        if spans.len() != 1 { return Err(MemoryError::MissingMapping); }
        let mut bytes = [0u8; 4];
        self.copy_from_spans(&spans, &mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    pub fn read_u64(&self, address: u64) -> Result<u64, MemoryError> {
        let mut bytes = [0u8; 8];
        self.read(address, &mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }
    pub fn write_u64(&mut self, address: u64, value: u64) -> Result<(), MemoryError> {
        self.write(address, &value.to_le_bytes())
    }

    pub fn load_exclusive_u64(&self, address: u64) -> Result<(u64, u64), MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        let spans = self.range_regions(address, 8, true, false, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        let mut bytes = [0u8; 8];
        self.copy_from_spans(&spans, &mut bytes)?;
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        Ok((u64::from_le_bytes(bytes), region.write_version))
    }

    pub fn store_exclusive_u64(
        &mut self,
        address: u64,
        expected_version: u64,
        value: u64,
    ) -> Result<bool, MemoryError> {
        if address & 7 != 0 { return Err(MemoryError::InvalidInput); }
        let spans = self.range_regions(address, 8, false, true, false)?;
        if spans.len() != 1 { return Err(MemoryError::InvalidInput); }
        let (base, _, _) = spans[0];
        let region = self.regions.get(&base).ok_or(MemoryError::MissingMapping)?;
        if region.write_version != expected_version { return Ok(false); }
        self.write(address, &value.to_le_bytes())?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loader_initialization_populates_executable_mapping_without_guest_write_access() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory
            .map(0x4000, 4096, Permissions::READ_EXECUTE, None)
            .unwrap();
        memory.initialize(0x4000, b"CODE").unwrap();

        let mut code = [0u8; 4];
        memory.read(0x4000, &mut code).unwrap();
        assert_eq!(&code, b"CODE");
        assert_eq!(memory.fetch_u32(0x4000).unwrap(), u32::from_le_bytes(*b"CODE"));
        assert_eq!(
            memory.write(0x4000, b"FAIL"),
            Err(MemoryError::PermissionDenied)
        );
    }

    #[test]
    fn loader_can_atomically_initialize_multiple_read_only_relocation_slots() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_EXECUTE, None).unwrap();
        memory.initialize_many_u64(&[
            (0x1008, 0x1122_3344_5566_7788u64.to_le_bytes()),
            (0x1020, 0x8877_6655_4433_2211u64.to_le_bytes()),
        ]).unwrap();

        assert_eq!(memory.read_u64(0x1008).unwrap(), 0x1122_3344_5566_7788);
        assert_eq!(memory.read_u64(0x1020).unwrap(), 0x8877_6655_4433_2211);
        assert_eq!(memory.write_u64(0x1008, 1), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn multi_initialize_backing_budget_failure_changes_no_bytes() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 8, Permissions::READ_EXECUTE, Some(&[0x11; 8])).unwrap();
        memory.map(0x2000, 8, Permissions::READ, None).unwrap();

        assert_eq!(
            memory.initialize_many_u64(&[
                (0x1000, [0x22; 8]),
                (0x2000, [0x33; 8]),
            ]),
            Err(MemoryError::BackingBudgetExceeded)
        );
        let mut first = [0u8; 8];
        memory.read(0x1000, &mut first).unwrap();
        assert_eq!(first, [0x11; 8]);
        let mut second = [0u8; 8];
        memory.read(0x2000, &mut second).unwrap();
        assert_eq!(second, [0; 8]);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
    }

    #[test]
    fn maps_reads_writes_and_enforces_permissions() {
        let mut memory = GuestMemory::new(8192).unwrap();
        memory.map(0x1000, 4096, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.committed_bytes(), 0);
        memory.write_u64(0x1000, 0x1122334455667788).unwrap();
        assert_eq!(memory.read_u64(0x1000).unwrap(), 0x1122334455667788);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.fetch_u32(0x1000), Err(MemoryError::PermissionDenied));
    }

    #[test]
    fn large_guest_regions_remain_uncommitted_until_written() {
        let mut memory = GuestMemory::new(4 * 1024 * 1024 * 1024).unwrap();
        memory.map(0x1000, 2 * 1024 * 1024 * 1024usize, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.mapped_bytes(), 2 * 1024 * 1024 * 1024);
        assert_eq!(memory.committed_bytes(), 0);
        let address = 0x1000 + 1024 * 1024 * 1024;
        memory.write_u64(address, 7).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(memory.read_u64(address).unwrap(), 7);
    }

    #[test]
    fn partial_initialization_keeps_bss_pages_sparse() {
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        memory.map_with_data(
            0x1000,
            64 * 1024,
            Permissions::READ_WRITE,
            0,
            Some(&[0xAA, 0xBB, 0xCC, 0xDD]),
        ).unwrap();
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        let mut code = [0u8; 4];
        memory.read(0x1000, &mut code).unwrap();
        assert_eq!(code, [0xAA, 0xBB, 0xCC, 0xDD]);
        let mut bss = [0xFFu8; 16];
        memory.read(0x5000, &mut bss).unwrap();
        assert_eq!(bss, [0; 16]);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
    }

    #[test]
    fn backing_budget_failure_does_not_partially_write() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 4, Permissions::READ_WRITE, Some(&[1, 2, 3, 4])).unwrap();
        memory.map(0x1004, 4, Permissions::READ_WRITE, None).unwrap();
        let input = [9, 9, 9, 9, 8, 8, 8, 8];
        assert_eq!(
            memory.write(0x1000, &input),
            Err(MemoryError::BackingBudgetExceeded)
        );
        let mut observed = [0u8; 8];
        memory.read(0x1000, &mut observed).unwrap();
        assert_eq!(observed, [1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
    }

    #[test]
    fn rejects_overlap_overflow_and_budget_exhaustion() {
        let mut memory = GuestMemory::new(4096).unwrap();
        memory.map(0x1000, 2048, Permissions::READ_WRITE, None).unwrap();
        assert_eq!(memory.map(0x17FF, 2048, Permissions::READ_WRITE, None), Err(MemoryError::OverlappingMapping));
        assert_eq!(memory.map(u64::MAX - 2, 8, Permissions::READ_WRITE, None), Err(MemoryError::AddressOverflow));
        assert_eq!(memory.map(0x3000, 2049, Permissions::READ_WRITE, None), Err(MemoryError::BudgetExceeded));
    }

    #[test]
    fn cross_region_transfer_requires_contiguous_permissions() {
        let mut memory = GuestMemory::new(8192).unwrap();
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
        assert!(!memory.store_exclusive_u64(0x1000, version, 11).unwrap());
        let (_, version) = memory.load_exclusive_u64(0x1000).unwrap();
        assert!(memory.store_exclusive_u64(0x1000, version, 11).unwrap());
        assert_eq!(memory.read_u64(0x1000).unwrap(), 11);
    }
}
