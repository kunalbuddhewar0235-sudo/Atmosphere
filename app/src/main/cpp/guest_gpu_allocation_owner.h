#pragma once

#include "guest_gpu_memory.h"
#include "tegra_gpu_address_space.h"
#include "guest_gpu_buffer_snapshot.h"

#include <cstddef>
#include <cstdint>
#include <map>
#include <mutex>
#include <string>
#include <vector>

namespace peanuts::gpu {

// Coordinates the lifetime of one backing allocation and every GPU VA mapping
// created for it. Callers must use this owner for lifecycle mutations rather
// than changing the same handle directly through GuestGpuMemory or
// TegraGpuAddressSpace.
class GuestGpuAllocationOwner {
public:
    GuestGpuAllocationOwner(TegraGpuAddressSpace& addressSpace, GuestGpuMemory& memory);
    ~GuestGpuAllocationOwner();
    GuestGpuAllocationOwner(const GuestGpuAllocationOwner&) = delete;
    GuestGpuAllocationOwner& operator=(const GuestGpuAllocationOwner&) = delete;

    // Creates backing bytes and registers their exact non-zero generation in
    // the address-space metadata. Failure rolls back any completed sub-step.
    bool createAllocation(uint32_t handle, const uint8_t* initialBytes, size_t size,
                          uint64_t& generation, std::string& error);

    // Maps a range from an allocation created by this owner and records the VA
    // so retirement can remove every owned mapping before backing storage.
    bool mapBufferAt(uint32_t handle, uint64_t bufferOffset, uint64_t mappingSize,
                     uint64_t gpuVa, std::string& error);

    // Serializes guest writes with snapshots and allocation retirement under
    // the owner transaction lock. Runtime callers should use these APIs rather
    // than mutating the backing store directly.
    bool writeAllocation(uint32_t handle, uint64_t offset,
                         const uint8_t* bytes, size_t size, std::string& error);
    bool snapshotMappedBuffer(uint64_t guestGpuVa, size_t size,
                              GuestGpuBufferSnapshot& output, std::string& error) const;

    // Retirement order is: unmap owned VAs, unregister metadata, then unmap
    // backing bytes. A held allocation read lease naturally delays the final
    // backing-store removal until the reader releases it.
    bool retireAllocation(uint32_t handle, std::string& error);
    bool clear(std::string& error);

    size_t allocationCount() const;
    uint64_t allocationGeneration(uint32_t handle) const;

    // Call only after the referenced address space and memory store have both
    // been externally cleared. This drops bookkeeping, not GPU/backing state.
    void forgetAfterBackingStoresCleared();

private:
    struct OwnedAllocation {
        uint64_t size = 0;
        uint64_t generation = 0;
        std::vector<uint64_t> mappedGpuVas;
    };

    bool retireAllocationLocked(uint32_t handle, std::string& error);

    TegraGpuAddressSpace& addressSpace_;
    GuestGpuMemory& memory_;
    mutable std::mutex mutex_;
    std::map<uint32_t, OwnedAllocation> allocations_;
};

} // namespace peanuts::gpu
