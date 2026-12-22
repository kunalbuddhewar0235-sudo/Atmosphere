#include "guest_draw_runtime.h"
#include "peanuts_rust_core_ffi.h"
#include <limits>
#include <utility>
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

bool GuestDrawRuntime::initializeForAuthenticatedTitleSession(
    uint64_t sessionHandle, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (initialized_ || sessionHandle == 0) {
        error = "invalidAuthenticatedTitleDrawRuntimeInitialization";
        return false;
    }

    PeanutsTitleSessionStepReport report{};
    const int32_t status = peanuts_title_session_query(sessionHandle, &report);
    if (status != 0 || report.abi_version == 0 ||
        (report.process_state != 3u && report.process_state != 4u)) {
        error = "authenticatedTitleSessionNotReady:" + std::to_string(status) +
            ":state=" + std::to_string(report.process_state);
        return false;
    }

    titleSessionHandle_ = sessionHandle;
    validation_.setExternalSource(
        this,
        &GuestDrawRuntime::resolveTitleGpuMapping,
        &GuestDrawRuntime::readTitleGpuMapping);
    initialized_ = true;
    return true;
}

bool GuestDrawRuntime::resolveTitleGpuMapping(
    void* context, uint64_t gpuVa, uint64_t byteSize,
    gpu::TegraGpuAddressSpace::ResolvedMapping& mapping,
    std::string& error) {
    mapping = {};
    error.clear();
    auto* runtime = static_cast<GuestDrawRuntime*>(context);
    if (runtime == nullptr || runtime->titleSessionHandle_ == 0 ||
        gpuVa == 0 || byteSize == 0 ||
        byteSize > std::numeric_limits<size_t>::max()) {
        error = "invalidAuthenticatedTitleGpuResolveRequest";
        return false;
    }
    PeanutsTitleGuestGpuBufferIdentity identity{};
    const int32_t status = peanuts_title_session_guest_gpu_buffer_identity(
        runtime->titleSessionHandle_, gpuVa, static_cast<size_t>(byteSize), &identity);
    if (status != 0 || identity.memory_handle == 0 ||
        identity.allocation_generation == 0 ||
        identity.content_revision == 0) {
        error = "authenticatedTitleGpuResolveFailed:" + std::to_string(status);
        return false;
    }
    mapping.memoryHandle = identity.memory_handle;
    mapping.allocationGeneration = identity.allocation_generation;
    mapping.bufferOffset = identity.allocation_offset;
    mapping.contiguousBytes = byteSize;
    mapping.sourceGpuVa = gpuVa;
    return true;
}

bool GuestDrawRuntime::readTitleGpuMapping(
    void* context, const gpu::TegraGpuAddressSpace::ResolvedMapping& mapping,
    uint8_t* destination, size_t size, uint64_t* contentRevision,
    std::string& error) {
    error.clear();
    if (contentRevision != nullptr) *contentRevision = 0;
    auto* runtime = static_cast<GuestDrawRuntime*>(context);
    if (runtime == nullptr || runtime->titleSessionHandle_ == 0 ||
        mapping.sourceGpuVa == 0 || mapping.memoryHandle == 0 ||
        mapping.allocationGeneration == 0 ||
        destination == nullptr || size == 0 ||
        static_cast<uint64_t>(size) > mapping.contiguousBytes) {
        error = "invalidAuthenticatedTitleGpuReadRequest";
        return false;
    }
    uint64_t revision = 0;
    const int32_t status =
        peanuts_title_session_read_guest_gpu_memory_with_identity(
            runtime->titleSessionHandle_,
            mapping.sourceGpuVa,
            mapping.memoryHandle,
            mapping.allocationGeneration,
            mapping.bufferOffset,
            destination,
            size,
            &revision);
    if (status != 0 || revision == 0) {
        error = "authenticatedTitleGpuReadFailed:" + std::to_string(status);
        return false;
    }
    if (contentRevision != nullptr) *contentRevision = revision;
    return true;
}

bool GuestDrawRuntime::writeAllocation(uint32_t memoryHandle, uint64_t offset,
                                       const uint8_t* bytes, size_t size,
                                       std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    error.clear();
    if (!initialized_ || titleSessionHandle_ != 0 || memoryHandle != memoryHandle_) {
        error = "guestDrawRuntimeAllocationUnavailable";
        return false;
    }
    return allocationOwner_.writeAllocation(memoryHandle, offset, bytes, size, error);
}

bool GuestDrawRuntime::processPushbuffer(
    uint64_t guestGpuVa, size_t wordCount,
    maxwell::GuestCommandProcessReport& report) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (!initialized_ || guestGpuVa == 0 ||
        (titleSessionHandle_ == 0 &&
         (guestGpuVa < mappedGpuVa_ ||
          guestGpuVa - mappedGpuVa_ >= mappingSize_))) {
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
    if (!initialized_ || guestGpuVa == 0 || size == 0 ||
        (titleSessionHandle_ == 0 &&
         (guestGpuVa < mappedGpuVa_ ||
          guestGpuVa - mappedGpuVa_ >= mappingSize_ ||
          size > mappingSize_ - (guestGpuVa - mappedGpuVa_)))) {
        error = "guestDrawRuntimeSnapshotOutsideMapping";
        return false;
    }
    if (titleSessionHandle_ == 0)
        return allocationOwner_.snapshotMappedBuffer(guestGpuVa, size, output, error);

    PeanutsTitleGuestGpuBufferIdentity titleIdentity{};
    int32_t status = peanuts_title_session_guest_gpu_buffer_identity(
        titleSessionHandle_, guestGpuVa, size, &titleIdentity);
    if (status != 0 || titleIdentity.memory_handle == 0 ||
        titleIdentity.allocation_generation == 0 ||
        titleIdentity.content_revision == 0) {
        error = "authenticatedTitleSnapshotIdentityFailed:" + std::to_string(status);
        return false;
    }
    gpu::GuestGpuBufferSnapshot candidate{};
    try {
        candidate.bytes.resize(size);
    } catch (const std::bad_alloc&) {
        error = "authenticatedTitleSnapshotAllocationFailed";
        return false;
    }
    uint64_t revision = 0;
    status = peanuts_title_session_read_guest_gpu_memory_with_identity(
        titleSessionHandle_, guestGpuVa, titleIdentity.memory_handle,
        titleIdentity.allocation_generation, titleIdentity.allocation_offset,
        candidate.bytes.data(), candidate.bytes.size(), &revision);
    if (status != 0 || revision == 0) {
        error = "authenticatedTitleSnapshotReadFailed:" + std::to_string(status);
        return false;
    }
    candidate.memoryHandle = titleIdentity.memory_handle;
    candidate.allocationGeneration = titleIdentity.allocation_generation;
    candidate.allocationOffset = titleIdentity.allocation_offset;
    candidate.contentRevision = revision;
    candidate.guestGpuVa = guestGpuVa;
    candidate.identity.memoryHandle = titleIdentity.memory_handle;
    candidate.identity.allocationGeneration = titleIdentity.allocation_generation;
    candidate.identity.allocationOffset = titleIdentity.allocation_offset;
    candidate.identity.size = static_cast<uint64_t>(size);
    candidate.identity.processNamespace = titleSessionHandle_;
    if (!candidate.identity.valid()) {
        error = "authenticatedTitleSnapshotIdentityInvalid";
        return false;
    }
    output = std::move(candidate);
    return true;
}

void GuestDrawRuntime::reset() {
    std::lock_guard<std::mutex> lock(mutex_);
    resetUnlocked();
}

void GuestDrawRuntime::resetUnlocked() {
    processor_.reset();
    validation_.setExternalSource(nullptr, nullptr, nullptr);
    titleSessionHandle_ = 0;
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
