#include "guest_draw_runtime.h"
#include <limits>
#include <vector>
#include <new>

namespace peanuts::runtime {

GuestDrawRuntime::GuestDrawRuntime()
    : allocationOwner_(addressSpace_, memory_),
      validation_(addressSpace_, &memory_), processor_(validation_) {}

bool GuestDrawRuntime::initialize(uint64_t vaBase, uint32_t pageSize,
                                  uint64_t pageCount, uint32_t memoryHandle,
                                  size_t allocationSize, uint64_t mappingSize,
                                  std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (initialized_ || pageSize == 0 || pageCount == 0 ||
        memoryHandle == 0 || allocationSize == 0 || mappingSize == 0 ||
        mappingSize > allocationSize ||
        pageCount > std::numeric_limits<uint64_t>::max() / pageSize) {
        error = "invalidGuestDrawRuntimeInitialization";
        return false;
    }
    try {
        std::vector<uint8_t> zeroes(allocationSize, 0);
        uint64_t allocationGeneration = 0;
        if (!allocationOwner_.createAllocation(memoryHandle, zeroes.data(), zeroes.size(),
                                               allocationGeneration, error)) {
            error = "guestDrawRuntimeAllocationOwner:" + error;
            resetUnlocked();
            return false;
        }
        if (allocationGeneration == 0) {
            error = "guestDrawRuntimeMissingAllocationGeneration";
            resetUnlocked();
            return false;
        }
        memoryHandle_ = memoryHandle;
        if (!addressSpace_.addVaRegion(vaBase, pageSize, pageCount)) {
            error = "guestDrawRuntimeAddressSpace:" + addressSpace_.error();
            resetUnlocked();
            return false;
        }
        uint64_t gpuVa = 0;
        if (!addressSpace_.allocateSpace(pageCount, pageSize, pageSize, gpuVa) ||
            !allocationOwner_.mapBufferAt(memoryHandle, 0, mappingSize, gpuVa, error)) {
            if (error.empty()) error = "guestDrawRuntimeMappingFailed:" + addressSpace_.error();
            else error = "guestDrawRuntimeMappingFailed:" + error;
            resetUnlocked();
            return false;
        }
        mappedGpuVa_ = gpuVa;
    } catch (const std::bad_alloc&) {
        error = "guestDrawRuntimeInitializationAllocationFailed";
        resetUnlocked();
        return false;
    }
    mappingSize_ = mappingSize;
    memoryHandle_ = memoryHandle;
    pageSize_ = pageSize;
    pageCount_ = pageCount;
    initialized_ = true;
    return true;
}

bool GuestDrawRuntime::writeAllocation(uint32_t memoryHandle, uint64_t offset,
                                       const uint8_t* bytes, size_t size,
                                       std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_ || memoryHandle != memoryHandle_) {
        error = "guestDrawRuntimeAllocationUnavailable";
        return false;
    }
    const gpu::MemoryReport report = memory_.writeAllocation(
        memoryHandle, offset, bytes, size);
    if (!report.ok) { error = report.error; return false; }
    return true;
}

bool GuestDrawRuntime::processPushbuffer(
    uint64_t guestGpuVa, size_t wordCount,
    maxwell::GuestCommandProcessReport& report) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (!initialized_ || guestGpuVa < mappedGpuVa_ ||
        guestGpuVa - mappedGpuVa_ >= mappingSize_) {
        report = {};
        report.error = "guestDrawRuntimeCommandOutsideMapping";
        return false;
    }
    report = processor_.process(guestGpuVa, wordCount);
    return report.ok;
}

bool GuestDrawRuntime::snapshot(uint64_t guestGpuVa, size_t size,
                                gpu::GuestGpuBufferSnapshot& output,
                                std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_ || guestGpuVa < mappedGpuVa_ ||
        guestGpuVa - mappedGpuVa_ >= mappingSize_ ||
        size > mappingSize_ - (guestGpuVa - mappedGpuVa_)) {
        error = "guestDrawRuntimeSnapshotOutsideMapping";
        return false;
    }
    return gpu::snapshotMappedGuestBuffer(addressSpace_, validation_,
                                          guestGpuVa, size, output, error);
}

void GuestDrawRuntime::reset() {
    std::lock_guard<std::mutex> lock(mutex_);
    resetUnlocked();
}

void GuestDrawRuntime::resetUnlocked() {
    processor_.reset();
    std::string ownerError;
    if (!allocationOwner_.clear(ownerError)) {
        // Emergency teardown is only a recovery path after the owner reports
        // out-of-band low-level mutation. Clear both stores, then discard its
        // bookkeeping so a later runtime session can be created cleanly.
        addressSpace_.clear();
        memory_.clear();
        allocationOwner_.forgetAfterBackingStoresCleared();
    } else {
        addressSpace_.clear();
        memory_.clear();
    }
    mappedGpuVa_ = 0;
    mappingSize_ = 0;
    memoryHandle_ = 0;
    pageSize_ = 0;
    pageCount_ = 0;
    initialized_ = false;
}

} // namespace peanuts::runtime
