#include "guest_draw_runtime.h"
#include <limits>
#include <vector>
#include <new>

namespace peanuts::runtime {

GuestDrawRuntime::GuestDrawRuntime()
    : validation_(addressSpace_, &memory_), processor_(validation_) {}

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
    if (!addressSpace_.addVaRegion(vaBase, pageSize, pageCount) ||
        !addressSpace_.registerMemory(memoryHandle, allocationSize)) {
        error = "guestDrawRuntimeAddressSpace:" + addressSpace_.error();
        resetUnlocked();
        return false;
    }
    uint64_t gpuVa = 0;
    if (!addressSpace_.allocateSpace(pageCount, pageSize, pageSize, gpuVa) ||
        !addressSpace_.mapBufferAt(memoryHandle, 0, mappingSize, gpuVa)) {
        error = "guestDrawRuntimeMappingFailed:" + addressSpace_.error();
        resetUnlocked();
        return false;
    }
    std::vector<uint8_t> zeroes;
    try {
        zeroes.assign(allocationSize, 0);
    } catch (const std::bad_alloc&) {
        error = "guestDrawRuntimeBackingHostAllocationFailed";
        resetUnlocked();
        return false;
    }
    gpu::MemoryReport mapped{};
    try {
        mapped = memory_.mapAllocation(memoryHandle, zeroes.data(), zeroes.size());
    } catch (const std::bad_alloc&) {
        error = "guestDrawRuntimeBackingAllocationFailed";
        resetUnlocked();
        return false;
    }
    if (!mapped.ok) {
        error = "guestDrawRuntimeBacking:" + mapped.error;
        resetUnlocked();
        return false;
    }
    mappedGpuVa_ = gpuVa;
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
    addressSpace_.clear();
    memory_.clear();
    mappedGpuVa_ = 0;
    mappingSize_ = 0;
    memoryHandle_ = 0;
    pageSize_ = 0;
    pageCount_ = 0;
    initialized_ = false;
}

} // namespace peanuts::runtime
