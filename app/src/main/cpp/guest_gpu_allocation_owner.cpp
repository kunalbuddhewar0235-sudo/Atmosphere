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
    try {
        const MemoryReport mapped = memory_.mapAllocation(handle, initialBytes, size);
        if (!mapped.ok) {
            error = "ownedGpuAllocationBacking:" + mapped.error;
            return false;
        }
        backingCreated = true;
        if (mapped.generation == 0) {
            error = "ownedGpuAllocationMissingGeneration";
            (void)memory_.unmapAllocation(handle);
            return false;
        }
        if (!addressSpace_.registerMemory(handle, size, mapped.generation)) {
            error = "ownedGpuAllocationRegistration:" + addressSpace_.error();
            (void)memory_.unmapAllocation(handle);
            return false;
        }
        metadataRegistered = true;
        const auto inserted = allocations_.emplace(
            handle, OwnedAllocation{static_cast<uint64_t>(size), mapped.generation, {}});
        if (!inserted.second) {
            error = "ownedGpuAllocationAlreadyExists";
            (void)addressSpace_.unregisterMemory(handle);
            (void)memory_.unmapAllocation(handle);
            return false;
        }
        generation = mapped.generation;
        return true;
    } catch (const std::bad_alloc&) {
        if (metadataRegistered) (void)addressSpace_.unregisterMemory(handle);
        if (backingCreated) (void)memory_.unmapAllocation(handle);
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

    const MemoryReport unmapped = memory_.unmapAllocation(handle);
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
