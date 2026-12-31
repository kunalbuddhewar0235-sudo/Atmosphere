//! Process-scoped bridge between the guest NvDrv manager and its owned
//! CPU address space, GPU-VA metadata and Maxwell command-state decoder.
//!
//! The adapter borrows the process-owned components only for one bounded
//! ioctl/teardown call. It never owns or caches guest memory independently.

use crate::guest_gpu_memory_map::{
    GuestGpuMemoryMap, GuestGpuMemoryMapError, GuestGpuMemoryObjectIdentity,
};
use crate::guest_memory::GuestMemory;
use crate::guest_process::GuestProcessSession;
use crate::maxwell_command_processor::{
    MaxwellCommandProcessorError, MaxwellCommandProcessorReport,
    MaxwellCommandProcessorState,
};
use crate::nvdrv::{NvDrvError, NvDrvMemoryApi};
use crate::parallel_runtime_contracts::ResourceAccess;

pub struct ProcessNvDrvMemoryApi<'a> {
    process: &'a mut GuestProcessSession,
    gpu_memory_map: &'a mut GuestGpuMemoryMap,
    maxwell: &'a mut MaxwellCommandProcessorState,
}

impl<'a> ProcessNvDrvMemoryApi<'a> {
    pub fn new(
        process: &'a mut GuestProcessSession,
        gpu_memory_map: &'a mut GuestGpuMemoryMap,
        maxwell: &'a mut MaxwellCommandProcessorState,
    ) -> Self {
        Self { process, gpu_memory_map, maxwell }
    }

    fn memory(&self) -> Result<&GuestMemory, NvDrvError> {
        self.process.address_space().ok_or(NvDrvError::AddressSpace)
    }

    fn map_error(error: GuestGpuMemoryMapError) -> NvDrvError {
        match error {
            GuestGpuMemoryMapError::InvalidArgument => NvDrvError::InvalidArgument,
            GuestGpuMemoryMapError::AccessDenied => NvDrvError::UncachedRequired,
            GuestGpuMemoryMapError::GenerationExhausted => NvDrvError::CounterExhausted,
            GuestGpuMemoryMapError::TooManyMemoryObjects => NvDrvError::AllocationFailure,
            GuestGpuMemoryMapError::MetadataAllocationFailure => NvDrvError::AllocationFailure,
            GuestGpuMemoryMapError::DuplicateMemoryHandle => NvDrvError::AlreadyAllocated,
            GuestGpuMemoryMapError::MemoryObjectNotFound => NvDrvError::InvalidHandle,
            GuestGpuMemoryMapError::StaleMemoryObject
            | GuestGpuMemoryMapError::StaleMappingIdentity => NvDrvError::IdentityMismatch,
            GuestGpuMemoryMapError::AddressSpace(_)
            | GuestGpuMemoryMapError::GuestMemory(_)
            | GuestGpuMemoryMapError::DeviceMappingBusy
            | GuestGpuMemoryMapError::GpuSubmissionBusy => NvDrvError::AddressSpace,
        }
    }
}

impl NvDrvMemoryApi for ProcessNvDrvMemoryApi<'_> {
    fn is_uncached_guest_range(
        &self,
        address: u64,
        length: usize,
    ) -> Result<bool, NvDrvError> {
        self.memory()?.is_uncached_gpu_range(address, length)
            .map_err(|_| NvDrvError::AddressSpace)
    }

    fn register_gpu_memory(
        &mut self,
        memory_handle: u32,
        address: u64,
        length: u64,
        access: ResourceAccess,
    ) -> Result<GuestGpuMemoryObjectIdentity, NvDrvError> {
        let process: &GuestProcessSession = &*self.process;
        let gpu_memory_map = &mut *self.gpu_memory_map;
        let memory = process.address_space().ok_or(NvDrvError::AddressSpace)?;
        gpu_memory_map.register_guest_memory(
            memory_handle, address, length, access, memory,
        ).map_err(Self::map_error)
    }

    fn unregister_gpu_memory(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<(), NvDrvError> {
        self.gpu_memory_map.unregister_guest_memory(identity)
            .map_err(Self::map_error)
    }

    fn add_gpu_va_regions(
        &mut self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), NvDrvError> {
        self.gpu_memory_map.add_va_regions(regions).map_err(Self::map_error)
    }

    fn reserve_gpu_va(
        &self,
        pages: u64,
        page_size: u32,
        alignment: u64,
    ) -> Result<u64, NvDrvError> {
        self.gpu_memory_map.reserve_gpu_va(pages, page_size, alignment)
            .map_err(Self::map_error)
    }

    fn reserve_gpu_va_at(
        &self,
        address: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<u64, NvDrvError> {
        self.gpu_memory_map.reserve_gpu_va_at(address, pages, page_size)
            .map_err(Self::map_error)
    }

    fn gpu_va_reservation_contains(
        &self,
        address: u64,
        byte_len: u64,
        page_size: u32,
    ) -> Result<bool, NvDrvError> {
        Ok(self.gpu_memory_map.contains_gpu_va_reservation(address, byte_len, page_size))
    }

    fn free_gpu_va(
        &self,
        address: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<(), NvDrvError> {
        self.gpu_memory_map.free_gpu_va(address, pages, page_size)
            .map_err(Self::map_error)
    }

    fn free_gpu_va_batch(
        &mut self,
        spaces: &[(u64, u64, u32)],
    ) -> Result<(), NvDrvError> {
        self.gpu_memory_map.free_gpu_va_batch(spaces).map_err(Self::map_error)
    }

    fn remove_gpu_va_regions(
        &mut self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), NvDrvError> {
        self.gpu_memory_map.remove_va_regions(regions).map_err(Self::map_error)
    }

    fn map_gpu_buffer(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), NvDrvError> {
        let process = &mut *self.process;
        let gpu_memory_map = &mut *self.gpu_memory_map;
        let memory = process.address_space_mut().ok_or(NvDrvError::AddressSpace)?;
        gpu_memory_map.map_buffer_at_with_memory(
            memory, identity, buffer_offset, mapping_size, gpu_va,
        ).map_err(Self::map_error)
    }

    fn unmap_gpu_buffer(&mut self, gpu_va: u64) -> Result<(), NvDrvError> {
        let process = &mut *self.process;
        let gpu_memory_map = &mut *self.gpu_memory_map;
        let memory = process.address_space_mut().ok_or(NvDrvError::AddressSpace)?;
        gpu_memory_map.unmap_buffer_with_memory(memory, gpu_va).map_err(Self::map_error)
    }

    fn read_guest_gpu_memory(
        &self,
        gpu_va: u64,
        output: &mut [u8],
    ) -> Result<(), NvDrvError> {
        if output.is_empty() {
            return Err(NvDrvError::InvalidSize);
        }
        self.gpu_memory_map.read_with_revision(self.memory()?, gpu_va, output)
            .map(|_| ())
            .map_err(Self::map_error)
    }

    fn process_maxwell_pushbuffer_segments(
        &mut self,
        segments: &[&[u32]],
    ) -> Result<MaxwellCommandProcessorReport, NvDrvError> {
        let batch = self.maxwell.process_pushbuffer_segments(segments)
            .map_err(|error| match error {
                MaxwellCommandProcessorError::AllocationFailure => NvDrvError::AllocationFailure,
                MaxwellCommandProcessorError::PushbufferDecode(_) => NvDrvError::InvalidArgument,
                _ => NvDrvError::InvalidState,
            })?;
        let report = batch.report();
        drop(batch);
        Ok(report)
    }

    fn retain_gpu_submission(&mut self, submission_id: u64) -> Result<(), NvDrvError> {
        let process = &mut *self.process;
        let memory = process.address_space_mut().ok_or(NvDrvError::AddressSpace)?;
        self.gpu_memory_map.retain_gpu_submission(submission_id, memory)
            .map_err(Self::map_error)
    }

    fn release_gpu_submission(&mut self, submission_id: u64) -> Result<(), NvDrvError> {
        let process = &mut *self.process;
        let memory = process.address_space_mut().ok_or(NvDrvError::AddressSpace)?;
        self.gpu_memory_map.retire_gpu_submission(submission_id, memory);
        Ok(())
    }
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<GuestGpuMemoryObjectIdentity>() == 16
        && core::mem::size_of::<MaxwellCommandProcessorReport>() == 56
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{MemoryError, Permissions, PAGE_SIZE};
    use crate::guest_memory_pools::{
        GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
    };
    use crate::horizon_physical_memory::{
        HorizonMemoryPool, HorizonPhysicalMemory, HorizonPoolRegion, PhysicalPageRange,
    };

    fn process_with_horizon_pages() -> (
        GuestProcessSession,
        crate::horizon_physical_memory::SharedHorizonPhysicalMemory,
    ) {
        let plan = GuestMemoryPoolPlan::calculate(
            1024 * 1024 * 1024,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).expect("test host-constrained pool plan");
        let physical = HorizonPhysicalMemory::new(64, &[
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Application,
                range: PhysicalPageRange { start_page: 0, page_count: 32 },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::Applet,
                range: PhysicalPageRange { start_page: 32, page_count: 16 },
            },
            HorizonPoolRegion {
                pool: HorizonMemoryPool::System,
                range: PhysicalPageRange { start_page: 48, page_count: 16 },
            },
        ]).expect("test Horizon regions")
            .into_shared().expect("test shared physical memory");
        let mut memory = GuestMemory::new_with_pools_and_horizon_memory(
            plan.application_gameplay_bytes,
            GuestMemoryPools::new(plan),
            physical.clone(),
            77,
        ).expect("test Horizon guest memory");
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .expect("map guest memory");
        memory.write(0x1000, &[0x5a]).expect("commit backing page");
        let mut process = GuestProcessSession::new();
        process.create(memory).expect("create process address space");
        (process, physical)
    }

    #[test]
    fn process_nvdrv_map_ioctl_pins_horizon_pages_until_unmap_ioctl() {
        let (mut process, physical) = process_with_horizon_pages();
        let mut gpu_memory_map = GuestGpuMemoryMap::new();
        gpu_memory_map.add_va_region(0x4000_0000, PAGE_SIZE as u32, 16)
            .expect("add Tegra GPU VA region");
        let mut maxwell = MaxwellCommandProcessorState::new();

        let identity;
        {
            let mut api = ProcessNvDrvMemoryApi::new(
                &mut process,
                &mut gpu_memory_map,
                &mut maxwell,
            );
            identity = api.register_gpu_memory(
                17,
                0x1000,
                PAGE_SIZE as u64,
                ResourceAccess::ReadWrite,
            ).expect("NvMap registration");
            api.reserve_gpu_va_at(0x4000_0000, 1, PAGE_SIZE as u32)
                .expect("reserve NVGPU VA");
            api.map_gpu_buffer(
                identity,
                0x80,
                0x80,
                0x4000_0080,
            ).expect("unaligned NvGPU sub-page map ioctl");
        }

        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            1,
        );
        assert_eq!(
            process.address_space_mut().expect("process memory").unmap(0x1000),
            Err(MemoryError::DeviceMappingBusy),
        );

        {
            let mut api = ProcessNvDrvMemoryApi::new(
                &mut process,
                &mut gpu_memory_map,
                &mut maxwell,
            );
            api.retain_gpu_submission(41).expect("retain PFN for GPFIFO submission");
            api.unmap_gpu_buffer(0x4000_0080).expect("NVGPU unmap ioctl");
            api.unregister_gpu_memory(identity).expect("NvMap unregister");
        }

        let memory = process.address_space_mut().expect("process memory");
        assert_eq!(
            memory.write(0x1000, &[0x77]),
            Err(MemoryError::GpuWriteBusy),
            "CPU writes remain blocked while the submitted GPU may write the PFN",
        );
        memory.unmap(0x1000).expect("guest unmap after NVGPU retirement");
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            1,
            "GPU submission reference outlives the NvGPU mapping and CPU owner",
        );
        assert_eq!(gpu_memory_map.pending_gpu_submission_count(), 1);

        gpu_memory_map.retire_gpu_submission(41, memory);
        memory.trim_cached_backing_pages();
        assert_eq!(
            physical.lock().unwrap_or_else(|error| error.into_inner())
                .pool_stats(HorizonMemoryPool::Application).allocated_pages,
            0,
            "the PFN is reclaimed only after fence retirement and cache trim",
        );
    }
}

