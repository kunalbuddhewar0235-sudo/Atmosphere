#pragma once
#include "guest_gpu_buffer_snapshot.h"
#include "maxwell_guest_command_processor.h"
#include "guest_gpu_memory.h"
#include "guest_gpu_allocation_owner.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"
#include <cstddef>
#include <cstdint>
#include <string>
#include <mutex>

namespace peanuts::runtime {

// Runtime-owned lifetime boundary for guest GPU allocations and mapped command
// ingestion. Guest CPU/Horizon code supplies bytes and GPU VAs. This does not
// emulate Tegra PTEs, schedule nvhost work, or translate shaders.
class GuestDrawRuntime {
public:
    GuestDrawRuntime();
    GuestDrawRuntime(const GuestDrawRuntime&) = delete;
    GuestDrawRuntime& operator=(const GuestDrawRuntime&) = delete;

    bool initialize(uint64_t vaBase, uint32_t pageSize, uint64_t pageCount,
                    uint32_t memoryHandle, size_t allocationSize,
                    uint64_t mappingSize, std::string& error);
    // Uses the authenticated title session as the sole guest-memory/GPU-VA
    // source. The local C++ allocation store remains unused in this mode.
    bool initializeForAuthenticatedTitleSession(uint64_t sessionHandle,
                                                std::string& error);
    bool writeAllocation(uint32_t memoryHandle, uint64_t offset,
                         const uint8_t* bytes, size_t size, std::string& error);
    bool processPushbuffer(uint64_t guestGpuVa, size_t wordCount,
                           maxwell::GuestCommandProcessReport& report);
    bool snapshot(uint64_t guestGpuVa, size_t size,
                  gpu::GuestGpuBufferSnapshot& output, std::string& error);
    void reset();

    uint64_t mappedGpuVa() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return mappedGpuVa_;
    }
    uint32_t memoryHandle() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return memoryHandle_;
    }
    bool initialized() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return initialized_;
    }
    uint64_t authenticatedTitleSessionHandle() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return titleSessionHandle_;
    }

private:
    static bool resolveTitleGpuMapping(
        void* context, uint64_t gpuVa, uint64_t byteSize,
        gpu::TegraGpuAddressSpace::ResolvedMapping& mapping,
        std::string& error);
    static bool readTitleGpuMapping(
        void* context, const gpu::TegraGpuAddressSpace::ResolvedMapping& mapping,
        uint8_t* destination, size_t size, uint64_t* contentRevision,
        std::string& error);
    void resetUnlocked();
    mutable std::mutex mutex_;
    gpu::TegraGpuAddressSpace addressSpace_;
    gpu::GuestGpuMemory memory_;
    gpu::GuestGpuAllocationOwner allocationOwner_;
    gpu::TegraGpuBufferValidation validation_;
    maxwell::MaxwellGuestCommandProcessor processor_;
    uint64_t mappedGpuVa_ = 0;
    uint64_t mappingSize_ = 0;
    uint32_t memoryHandle_ = 0;
    uint32_t pageSize_ = 0;
    uint64_t pageCount_ = 0;
    uint64_t titleSessionHandle_ = 0;
    bool initialized_ = false;
};

} // namespace peanuts::runtime
