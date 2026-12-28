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
            | GuestGpuMemoryMapError::GuestMemory(_) => NvDrvError::AddressSpace,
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
        let process = self.process;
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
        self.gpu_memory_map.map_buffer_at(identity, buffer_offset, mapping_size, gpu_va)
            .map_err(Self::map_error)
    }

    fn unmap_gpu_buffer(&mut self, gpu_va: u64) -> Result<(), NvDrvError> {
        self.gpu_memory_map.unmap_buffer(gpu_va).map_err(Self::map_error)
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
        let process = &mut *self.process;
        let gpu_memory_map = &*self.gpu_memory_map;
        let maxwell = &mut *self.maxwell;
        let mut write_error = None;
        let batch = maxwell.process_pushbuffer_segments_with_constbuf_writer(segments, |writes| {
            let mut guest_writes = Vec::new();
            if guest_writes.try_reserve_exact(writes.len()).is_err() {
                write_error = Some(NvDrvError::AllocationFailure);
                return false;
            }
            guest_writes.extend(writes.iter().map(|write| (write.gpu_address, write.value)));
            let Some(memory) = process.address_space_mut() else {
                write_error = Some(NvDrvError::AddressSpace);
                return false;
            };
            match gpu_memory_map.write_u32_batch(memory, &guest_writes) {
                Ok(()) => true,
                Err(error) => {
                    write_error = Some(Self::map_error(error));
                    false
                }
            }
        }).map_err(|error| match error {
            MaxwellCommandProcessorError::AllocationFailure => NvDrvError::AllocationFailure,
            MaxwellCommandProcessorError::PushbufferDecode(_) => NvDrvError::InvalidArgument,
            MaxwellCommandProcessorError::ConstantBufferUploadFailed =>
                write_error.unwrap_or(NvDrvError::AddressSpace),
            _ => NvDrvError::InvalidState,
        })?;
        let report = batch.report();
        drop(batch);
        Ok(report)
    }
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<GuestGpuMemoryObjectIdentity>() == 16
        && core::mem::size_of::<MaxwellCommandProcessorReport>() == 56
}
