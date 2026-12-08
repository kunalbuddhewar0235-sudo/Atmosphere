#include "guest_gpu_allocation_owner.h"

#include <new>
#include <utility>

namespace peanuts::gpu {

GuestGpuAllocationOwner::GuestGpuAllocationOwner(
    TegraGpuAddressSpace& addressSpace, GuestGpuMemory& memory)
    : addressSpace_(addressSpace), memory_(memory) {}

GuestGpuAllocationOwner::~GuestGpuAllocationOwner() {
    try {
        std::string ignored;
        (void)clear(ignored);
    } catch (...) {
        // Destruction must not throw. Correct callers explicitly retire or
        // clear allocations before destroying their referenced stores.
    }
}

bool GuestGpuAllocationOwner::createAllocation(
    uint32_t handle, const uint8_t* initialBytes, size_t size,
    uint64_t& generation, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    generation = 0;
    if (handle == 0 || initialBytes == nullptr || size == 0) {
        error = "invalidOwnedGpuAllocation";
        return false;
    }
    if (allocations_.find(handle) != allocations_.end()) {
        error = "ownedGpuAllocationAlreadyExists";
        return false;
    }

    bool backingCreated = false;
    bool metadataRegistered = false;
    uint64_t backingGeneration = 0;
    try {
        const MemoryReport mapped = memory_.mapAllocation(handle, initialBytes, size);
        if (!mapped.ok) {
            error = "ownedGpuAllocationBacking:" + mapped.error;
            return false;
        }
        backingCreated = true;
        backingGeneration = mapped.generation;
        if (mapped.generation == 0) {
            error = "ownedGpuAllocationMissingGeneration";
            (void)memory_.unmapAllocation(handle, mapped.generation);
            return false;
        }
        if (!addressSpace_.registerMemory(handle, size, mapped.generation)) {
            error = "ownedGpuAllocationRegistration:" + addressSpace_.error();
            (void)memory_.unmapAllocation(handle, mapped.generation);
            return false;
        }
        metadataRegistered = true;
        const auto inserted = allocations_.emplace(
            handle, OwnedAllocation{static_cast<uint64_t>(size), mapped.generation, {}});
        if (!inserted.second) {
            error = "ownedGpuAllocationAlreadyExists";
            (void)addressSpace_.unregisterMemory(handle);
            (void)memory_.unmapAllocation(handle, mapped.generation);
            return false;
        }
        generation = mapped.generation;
        return true;
    } catch (const std::bad_alloc&) {
        if (metadataRegistered) (void)addressSpace_.unregisterMemory(handle);
        if (backingCreated) (void)memory_.unmapAllocation(handle, backingGeneration);
        error = "ownedGpuAllocationBookkeepingAllocationFailed";
        return false;
    }
}

bool GuestGpuAllocationOwner::mapBufferAt(
    uint32_t handle, uint64_t bufferOffset, uint64_t mappingSize,
    uint64_t gpuVa, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    const auto it = allocations_.find(handle);
    if (it == allocations_.end()) {
        error = "ownedGpuAllocationNotFound";
        return false;
    }
    try {
        if (!addressSpace_.mapBufferAt(handle, bufferOffset, mappingSize, gpuVa)) {
            error = "ownedGpuAllocationMap:" + addressSpace_.error();
            return false;
        }
        try {
            it->second.mappedGpuVas.push_back(gpuVa);
        } catch (const std::bad_alloc&) {
            // Do not publish a mapping that the owner cannot later retire.
            (void)addressSpace_.unmapBuffer(gpuVa);
            error = "ownedGpuMappingBookkeepingAllocationFailed";
            return false;
        }
    } catch (const std::bad_alloc&) {
        error = "ownedGpuAddressSpaceMappingAllocationFailed";
        return false;
    }
    return true;
}

bool GuestGpuAllocationOwner::writeAllocation(
    uint32_t handle, uint64_t offset, const uint8_t* bytes, size_t size,
    std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    const auto it = allocations_.find(handle);
    if (it == allocations_.end()) {
        error = "ownedGpuAllocationNotFound";
        return false;
    }
    const MemoryReport report = memory_.writeAllocation(handle, offset, bytes, size, it->second.generation);
    if (!report.ok) {
        error = "ownedGpuAllocationWrite:" + report.error;
        return false;
    }
    if (report.generation != it->second.generation || report.contentRevision == 0) {
        error = "ownedGpuAllocationWriteIdentityMismatch";
        return false;
    }
    return true;
}

bool GuestGpuAllocationOwner::snapshotMappedBuffer(
    uint64_t guestGpuVa, size_t size, GuestGpuBufferSnapshot& output,
    std::string& error) const {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (size == 0) {
        error = "emptyOwnedGpuSnapshot";
        return false;
    }

    TegraGpuAddressSpace::ResolvedMapping mapping{};
    if (!addressSpace_.resolve(guestGpuVa, static_cast<uint64_t>(size), mapping)) {
        error = "ownedGpuSnapshotUnmappedOrCrossMapping";
        return false;
    }
    if (mapping.allocationGeneration == 0) {
        error = "ownedGpuSnapshotMetadataOnlyMapping";
        return false;
    }

    const auto owned = allocations_.find(mapping.memoryHandle);
    if (owned == allocations_.end() ||
        owned->second.generation != mapping.allocationGeneration) {
        error = "ownedGpuSnapshotAllocationIdentityMismatch";
        return false;
    }

    GuestGpuMemory::AllocationReadLease lease;
    if (!memory_.acquireAllocationReadLease(mapping.memoryHandle,
                                            mapping.allocationGeneration,
                                            lease, error)) {
        error = "ownedGpuSnapshotBackingLease:" + error;
        return false;
    }

    GuestGpuBufferSnapshot candidate{};
    try {
        candidate.bytes.resize(size);
    } catch (const std::bad_alloc&) {
        error = "ownedGpuSnapshotHostAllocationFailed";
        return false;
    }

    const MemoryReport read = lease.read(mapping.bufferOffset,
                                         candidate.bytes.data(), size);
    if (!read.ok) {
        error = "ownedGpuSnapshotBackingRead:" + read.error;
        return false;
    }
    if (read.generation != mapping.allocationGeneration ||
        read.contentRevision == 0) {
        error = "ownedGpuSnapshotBackingIdentityMismatch";
        return false;
    }

    candidate.memoryHandle = mapping.memoryHandle;
    candidate.allocationGeneration = read.generation;
    candidate.contentRevision = read.contentRevision;
    candidate.allocationOffset = mapping.bufferOffset;
    candidate.guestGpuVa = guestGpuVa;
    candidate.identity.memoryHandle = mapping.memoryHandle;
    candidate.identity.allocationGeneration = read.generation;
    candidate.identity.allocationOffset = mapping.bufferOffset;
    candidate.identity.size = static_cast<uint64_t>(size);
    if (!candidate.identity.valid()) {
        error = "ownedGpuSnapshotInvalidAllocationIdentity";
        return false;
    }

    output = std::move(candidate);
    return true;
}

bool GuestGpuAllocationOwner::retireAllocationLocked(
    uint32_t handle, std::string& error) {
    const auto it = allocations_.find(handle);
    if (it == allocations_.end()) {
        error = "ownedGpuAllocationNotFound";
        return false;
    }

    while (!it->second.mappedGpuVas.empty()) {
        const uint64_t gpuVa = it->second.mappedGpuVas.back();
        if (!addressSpace_.unmapBuffer(gpuVa)) {
            error = "ownedGpuAllocationUnmap:" + addressSpace_.error();
            return false;
        }
        it->second.mappedGpuVas.pop_back();
    }

    if (!addressSpace_.unregisterMemory(handle)) {
        error = "ownedGpuAllocationUnregister:" + addressSpace_.error();
        return false;
    }

    const MemoryReport unmapped = memory_.unmapAllocation(handle, it->second.generation);
    if (!unmapped.ok) {
        // Re-publish the metadata only if an out-of-band caller left the exact
        // same backing generation alive. Never restore metadata for a missing
        // allocation, which would create a resolvable but unusable GPU mapping.
        GuestGpuMemory::AllocationReadLease verificationLease;
        std::string verificationError;
        const bool backingStillMatches = memory_.acquireAllocationReadLease(
            handle, it->second.generation, verificationLease, verificationError);
        if (!backingStillMatches) {
            allocations_.erase(it);
            error = "ownedGpuAllocationBackingMissingAfterMetadataRetire:" +
                    unmapped.error + ":" + verificationError;
            return false;
        }
        const bool restored = addressSpace_.registerMemory(
            handle, it->second.size, it->second.generation);
        error = restored
            ? "ownedGpuAllocationBackingRetire:" + unmapped.error
            : "ownedGpuAllocationBackingRetireAndMetadataRestoreFailed:" +
                  unmapped.error + ":" + addressSpace_.error();
        return false;
    }

    allocations_.erase(it);
    return true;
}

bool GuestGpuAllocationOwner::retireAllocation(uint32_t handle, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    return retireAllocationLocked(handle, error);
}

bool GuestGpuAllocationOwner::clear(std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    while (!allocations_.empty()) {
        const uint32_t handle = allocations_.begin()->first;
        if (!retireAllocationLocked(handle, error)) return false;
    }
    return true;
}

size_t GuestGpuAllocationOwner::allocationCount() const {
    std::lock_guard<std::mutex> lock(mutex_);
    return allocations_.size();
}

uint64_t GuestGpuAllocationOwner::allocationGeneration(uint32_t handle) const {
    std::lock_guard<std::mutex> lock(mutex_);
    const auto it = allocations_.find(handle);
    return it == allocations_.end() ? 0 : it->second.generation;
}

void GuestGpuAllocationOwner::forgetAfterBackingStoresCleared() {
    std::lock_guard<std::mutex> lock(mutex_);
    allocations_.clear();
}

} // namespace peanuts::gpu
