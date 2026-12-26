#include "vulkan_guest_buffer_cache.h"
#include <algorithm>
#include <utility>
#include <new>
#include <limits>
#include <cstring>

namespace peanuts::vulkan {
GuestBufferCache::GuestBufferCache(
    VkPhysicalDevice physicalDevice, VkDevice device, uint64_t maxBytes,
    SharedVramMemoryManager memoryManager)
    : GuestBufferCache(VK_NULL_HANDLE, physicalDevice, device, maxBytes,
                       std::move(memoryManager)) {}

GuestBufferCache::GuestBufferCache(
    VkInstance instance, VkPhysicalDevice physicalDevice, VkDevice device,
    uint64_t maxBytes, SharedVramMemoryManager memoryManager)
    : instance_(instance),
      physicalDevice_(physicalDevice),
      device_(device),
      deviceLifetime_(std::make_shared<DeviceLifetime>(device)),
      memoryManager_(memoryManager ? std::move(memoryManager)
                                   : std::make_shared<VramMemoryManager>(maxBytes)),
      completedSerialState_(std::make_shared<std::atomic<uint64_t>>(0)),
      maxBytes_(maxBytes) {
    if (instance_ == VK_NULL_HANDLE || physicalDevice_ == VK_NULL_HANDLE ||
        device_ == VK_NULL_HANDLE || maxBytes_ == 0 ||
        maxBytes_ > kSwitchGuestDramLimitBytes) {
        deviceLifetime_->rustMemoryStatus = -1;
        return;
    }
    constexpr uint64_t kGpuPageSize = 4096;
    const uint64_t budget = maxBytes_;
    const uint64_t pageCount = budget / kGpuPageSize +
        (budget % kGpuPageSize == 0 ? 0 : 1);
    void* context = nullptr;
    const int32_t status = peanuts_rust_gpu_memory_context_create(
        reinterpret_cast<void*>(instance_),
        reinterpret_cast<void*>(physicalDevice_),
        reinterpret_cast<void*>(device_),
        0x1'0000'0000ULL,
        static_cast<uint32_t>(kGpuPageSize),
        pageCount,
        budget,
        &context);
    std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
    deviceLifetime_->rustMemoryStatus = status;
    deviceLifetime_->rustMemoryContext = status == 0 ? context : nullptr;
    deviceLifetime_->rustMemoryPoolReserveBytes =
        status == 0 && context != nullptr
            ? peanuts_rust_gpu_memory_pool_reserve_for_budget(budget) : 0;
    if (status == 0 && context == nullptr) {
        deviceLifetime_->rustMemoryStatus = -2;
        deviceLifetime_->rustMemoryPoolReserveBytes = 0;
    }
}

GuestBufferCache::~GuestBufferCache() {
    // reset() waits for device idle before asking Rust to release its managed
    // allocations. A caller-held lease can prevent reset; in that case abandon
    // Rust wrappers before VkDevice destruction so a late deleter never calls
    // into a stale Vulkan dispatch table.
    if (!reset()) {
        const VkResult idle = device_ != VK_NULL_HANDLE
            ? vkDeviceWaitIdle(device_) : VK_ERROR_DEVICE_LOST;
        std::vector<DeviceLifetime::OrphanedRustAllocation> orphaned;
        uint64_t reserveSessionHandle = 0;
        uint64_t reserveLeaseHandle = 0;
        {
            std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
            if (deviceLifetime_->rustMemoryContext != nullptr) {
                if (idle == VK_SUCCESS) {
                    (void)peanuts_rust_gpu_memory_context_abandon_after_device_idle(
                        deviceLifetime_->rustMemoryContext);
                } else {
                    (void)peanuts_rust_gpu_memory_context_abandon_after_device_loss(
                        deviceLifetime_->rustMemoryContext);
                }
                deviceLifetime_->rustMemoryContext = nullptr;
                deviceLifetime_->rustMemoryPoolReserveBytes = 0;
            }
            reserveSessionHandle = deviceLifetime_->titleSessionHandle;
            reserveLeaseHandle = deviceLifetime_->applicationPoolReserveLeaseHandle;
            deviceLifetime_->titleSessionHandle = 0;
            deviceLifetime_->applicationPoolReserveLeaseHandle = 0;
            orphaned.swap(deviceLifetime_->orphanedRustAllocations);
        }
        if (reserveSessionHandle != 0 && reserveLeaseHandle != 0) {
            (void)peanuts_title_session_release_memory_pool_lease(
                reserveSessionHandle, reserveLeaseHandle);
        }
        for (const auto& allocation : orphaned) {
            if (memoryManager_ && allocation.accountingId != 0)
                (void)memoryManager_->forget(allocation.accountingId);
            if (allocation.titleSessionHandle != 0 &&
                allocation.applicationPoolLeaseHandle != 0) {
                (void)peanuts_title_session_release_memory_pool_lease(
                    allocation.titleSessionHandle,
                    allocation.applicationPoolLeaseHandle);
            }
        }
    }
    std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
    deviceLifetime_->alive = false;
    deviceLifetime_->device = VK_NULL_HANDLE;
}

void GuestBufferCache::syncMemoryPinsLocked() {
    if (!memoryManager_ || !memoryManager_->valid()) return;
    const auto sync = [&](const Entry& entry) {
        const bool pinned = entry.rawPointerExposed ||
                            entry.lastUseSerial > completedSubmissionSerial_ ||
                            (entry.resource && entry.resource.use_count() > 1);
        (void)memoryManager_->setPinned(entry.memoryAllocationId, pinned);
    };
    for (const auto& entry : live_) sync(entry);
    for (const auto& entry : retired_) sync(entry);
}

bool GuestBufferCache::evictPlannedEntriesLocked(
    const std::vector<uint64_t>& allocationIds,
    size_t& evictedEntries, uint64_t& freedBytes, std::string& error) {
    evictedEntries = 0;
    freedBytes = 0;
    error.clear();
    for (const uint64_t id : allocationIds) {
        auto live = std::find_if(live_.begin(), live_.end(),
            [id](const Entry& entry) { return entry.memoryAllocationId == id; });
        auto retired = retired_.end();
        if (live == live_.end()) {
            retired = std::find_if(retired_.begin(), retired_.end(),
                [id](const Entry& entry) { return entry.memoryAllocationId == id; });
        }
        if (live == live_.end() && retired == retired_.end()) {
            error = "guestBufferCacheEvictionPlanEntryMissing";
            return false;
        }
        Entry& entry = live != live_.end() ? *live : *retired;
        if (entry.rawPointerExposed ||
            entry.lastUseSerial > completedSubmissionSerial_ ||
            !entry.resource || entry.resource.use_count() != 1) {
            (void)memoryManager_->setPinned(id, true);
            continue;
        }

        const uint64_t bytes = entry.resource->allocationSize;
        std::shared_ptr<GuestBuffer> resource = std::move(entry.resource);
        if (live != live_.end()) live_.erase(live);
        else retired_.erase(retired);
        allocatedBytes_ -= std::min(allocatedBytes_, bytes);

        // The resource deleter destroys VkBuffer/VkDeviceMemory first, then
        // commits the Rust eviction against the completed-submission watermark.
        resource.reset();
        ++evictedEntries;
        freedBytes += bytes;
    }
    return true;
}

bool GuestBufferCache::makeRoomLocked(uint64_t additionalBytes, std::string& error) {
    error.clear();
    if (!memoryManager_ || !memoryManager_->valid()) {
        error = "guestBufferCacheMemoryManagerUnavailable";
        return false;
    }
    uint64_t poolReserveBytes = 0;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (deviceLifetime_->alive && deviceLifetime_->rustMemoryContext != nullptr)
            poolReserveBytes = deviceLifetime_->rustMemoryPoolReserveBytes;
    }
    uint64_t accountedAdditionalBytes = 0;
    if (additionalBytes > std::numeric_limits<uint64_t>::max() - poolReserveBytes) {
        error = "guestBufferCacheBudgetOverflow";
        return false;
    }
    accountedAdditionalBytes = additionalBytes + poolReserveBytes;
    if (accountedAdditionalBytes > maxBytes_) {
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }

    syncMemoryPinsLocked();
    std::vector<uint64_t> plan;
    uint64_t projected = 0;
    uint32_t flags = 0;
    const int32_t status = memoryManager_->planEviction(
        accountedAdditionalBytes, completedSubmissionSerial_, plan, projected, flags);
    if (status != PEANUTS_VRAM_STATUS_OK &&
        status != PEANUTS_VRAM_STATUS_EVICTION_REQUIRED &&
        status != PEANUTS_VRAM_STATUS_HARD_LIMIT_BLOCKED) {
        error = "guestBufferCacheEvictionPlanFailed:" + std::to_string(status);
        return false;
    }
    size_t evicted = 0;
    uint64_t freed = 0;
    if (!evictPlannedEntriesLocked(plan, evicted, freed, error)) return false;

    VramManagerStatsFfi stats{};
    if (!memoryManager_->stats(stats) ||
        accountedAdditionalBytes > stats.budget_bytes ||
        stats.used_bytes > stats.budget_bytes - accountedAdditionalBytes) {
        error = "guestBufferCacheHardVramBudgetExceeded";
        return false;
    }
    return true;
}

bool GuestBufferCache::ensureCapacityForExternalAllocation(
    uint64_t allocationBytes, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    return makeRoomLocked(allocationBytes, error);
}

bool GuestBufferCache::reserveExternalAllocation(
    uint64_t allocationBytes, uint64_t& allocationId, std::string& error) {
    allocationId = 0;
    error.clear();
    if (allocationBytes == 0) {
        error = "guestBufferCacheExternalAllocationSizeInvalid";
        return false;
    }

    // Keep the capacity check and Rust ledger insertion in one critical
    // section. Otherwise concurrent cache uploads and external Vulkan
    // allocations can both pass preflight against the same free budget.
    std::lock_guard<std::mutex> lock(mutex_);
    if (!makeRoomLocked(allocationBytes, error)) return false;

    if (!memoryManager_ || !memoryManager_->valid()) {
        error = "guestBufferCacheMemoryManagerUnavailable";
        return false;
    }
    const uint64_t id = memoryManager_->allocateId();
    if (id == 0 ||
        memoryManager_->track(id, allocationBytes, 0, true) !=
            PEANUTS_VRAM_STATUS_OK) {
        error = "guestBufferCacheExternalAllocationTrackingFailed";
        return false;
    }

    allocationId = id;
    return true;
}

bool GuestBufferCache::preflightUploadAllocation(
    void* context, uint64_t allocationBytes, std::string& error) {
    auto* cache = static_cast<GuestBufferCache*>(context);
    if (cache == nullptr) {
        error = "guestBufferCachePreflightContextInvalid";
        return false;
    }
    if (!cache->makeRoomLocked(allocationBytes, error)) {
        if (error.empty() || error == "guestBufferCacheHardVramBudgetExceeded")
            error = "guestBufferCacheCapacityExceeded";
        return false;
    }
    return true;
}

bool GuestBufferCache::ensureRustMemoryContextLocked() {
    if (instance_ == VK_NULL_HANDLE || physicalDevice_ == VK_NULL_HANDLE ||
        device_ == VK_NULL_HANDLE || maxBytes_ == 0 ||
        maxBytes_ > kSwitchGuestDramLimitBytes) return false;
    std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
    if (!deviceLifetime_->alive) return false;
    if (deviceLifetime_->rustMemoryContext != nullptr) return true;
    // A nonzero status from initial setup means this renderer/device did not
    // support the Rust bridge. Status zero with a null context means reset()
    // completed a clean epoch and the next allocation must create a new one.
    if (deviceLifetime_->rustMemoryStatus != 0) return false;

    constexpr uint64_t kGpuPageSize = 4096;
    const uint64_t budget = maxBytes_;
    if (budget == 0) {
        deviceLifetime_->rustMemoryStatus = -1;
        return false;
    }
    const uint64_t pageCount = budget / kGpuPageSize +
        (budget % kGpuPageSize == 0 ? 0 : 1);
    void* context = nullptr;
    const int32_t status = peanuts_rust_gpu_memory_context_create(
        reinterpret_cast<void*>(instance_),
        reinterpret_cast<void*>(physicalDevice_),
        reinterpret_cast<void*>(device_),
        0x1'0000'0000ULL,
        static_cast<uint32_t>(kGpuPageSize),
        pageCount,
        budget,
        &context);
    deviceLifetime_->rustMemoryStatus = status;
    deviceLifetime_->rustMemoryContext = status == 0 ? context : nullptr;
    deviceLifetime_->rustMemoryPoolReserveBytes =
        status == 0 && context != nullptr
            ? peanuts_rust_gpu_memory_pool_reserve_for_budget(budget) : 0;
    if (status == 0 && context == nullptr) {
        deviceLifetime_->rustMemoryStatus = -2;
        deviceLifetime_->rustMemoryPoolReserveBytes = 0;
        return false;
    }
    return status == 0;
}

bool GuestBufferCache::ensureApplicationPoolReservationLocked(
    uint64_t titleSessionHandle, std::string& error) {
    error.clear();
    if (titleSessionHandle == 0) return true;

    uint64_t reserveBytes = 0;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (!deviceLifetime_->alive ||
            deviceLifetime_->rustMemoryContext == nullptr) {
            error = "guestBufferCacheRustMemoryContextExpired";
            return false;
        }
        if (deviceLifetime_->titleSessionHandle != 0) {
            if (deviceLifetime_->titleSessionHandle == titleSessionHandle)
                return true;
            error = "guestBufferCacheAlreadyBoundToAnotherTitleSession";
            return false;
        }
        reserveBytes = deviceLifetime_->rustMemoryPoolReserveBytes;
    }

    uint64_t reserveLeaseHandle = 0;
    if (reserveBytes != 0) {
        PeanutsTitleSessionMemoryPoolLeaseReport lease{};
        const int32_t status = peanuts_title_session_reserve_memory_pool(
            titleSessionHandle, 0, reserveBytes, &lease);
        if (status != 0 || lease.lease_handle == 0) {
            error = "guestBufferCacheApplicationPoolSlackReserveFailed:" +
                    std::to_string(status);
            return false;
        }
        reserveLeaseHandle = lease.lease_handle;
    }

    bool bindingChanged = false;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (!deviceLifetime_->alive ||
            deviceLifetime_->rustMemoryContext == nullptr ||
            deviceLifetime_->titleSessionHandle != 0) {
            bindingChanged = true;
        } else {
            deviceLifetime_->titleSessionHandle = titleSessionHandle;
            deviceLifetime_->applicationPoolReserveLeaseHandle = reserveLeaseHandle;
        }
    }
    if (bindingChanged) {
        if (reserveLeaseHandle != 0) {
            (void)peanuts_title_session_release_memory_pool_lease(
                titleSessionHandle, reserveLeaseHandle);
        }
        error = "guestBufferCacheTitlePoolBindingChanged";
        return false;
    }
    return true;
}

bool GuestBufferCache::allocateCandidateLocked(
    const uint8_t* bytes, VkDeviceSize size, VkBufferUsageFlags usage,
    GuestBuffer& output, std::string& error, uint64_t titleSessionHandle,
    uint64_t titleGuestGpuVa,
    const PeanutsTitleGuestGpuBufferIdentity* titleIdentity,
    uint64_t* outputContentRevision) {
    error.clear();
    if (outputContentRevision != nullptr) *outputContentRevision = 0;
    const bool directTitleSource = titleSessionHandle != 0 &&
        titleGuestGpuVa != 0 && titleIdentity != nullptr &&
        titleIdentity->memory_handle != 0 &&
        titleIdentity->allocation_generation != 0 &&
        titleIdentity->content_revision != 0;
    if (output.buffer != VK_NULL_HANDLE || output.memory != VK_NULL_HANDLE ||
        output.rustOwned || output.size != 0 ||
        output.titleSessionHandle != 0 || output.applicationPoolLeaseHandle != 0 ||
        (bytes == nullptr && !directTitleSource) ||
        (titleSessionHandle != 0 && !directTitleSource) ||
        usage == 0 || size == 0) {
        error = "guestBufferCacheCandidateRequestInvalid";
        return false;
    }

    (void)ensureRustMemoryContextLocked();
    void* context = nullptr;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (deviceLifetime_->alive)
            context = deviceLifetime_->rustMemoryContext;
    }
    if (context == nullptr) {
        if (directTitleSource) {
            error = "guestBufferCacheRustTitleSourceUnavailable";
            return false;
        }
        return uploadGuestBuffer(
            physicalDevice_, device_, bytes, size, usage, output, error,
            &GuestBufferCache::preflightUploadAllocation, this);
    }
    if (directTitleSource &&
        !ensureApplicationPoolReservationLocked(titleSessionHandle, error)) {
        return false;
    }

    // The normal cache ledger includes external images and render targets;
    // preflight it before Rust creates another device allocation.
    if (!makeRoomLocked(static_cast<uint64_t>(size), error)) return false;

    const bool mayWrite =
        (usage & (VK_BUFFER_USAGE_STORAGE_BUFFER_BIT |
                  VK_BUFFER_USAGE_TRANSFER_DST_BIT)) != 0;
    PeanutsRustGpuAllocation allocation{};
    int32_t status = -1;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (!deviceLifetime_->alive ||
            deviceLifetime_->rustMemoryContext == nullptr) {
            error = "guestBufferCacheRustMemoryContextExpired";
            return false;
        }
        if (directTitleSource) {
            status = peanuts_rust_gpu_memory_allocate_from_title_gpu_va(
                deviceLifetime_->rustMemoryContext,
                titleSessionHandle,
                titleGuestGpuVa,
                titleIdentity->memory_handle,
                titleIdentity->allocation_generation,
                titleIdentity->allocation_offset,
                static_cast<uint64_t>(size),
                256,
                mayWrite ? 2u : 0u,
                &allocation,
                outputContentRevision);
        } else {
            status = peanuts_rust_gpu_memory_allocate(
                deviceLifetime_->rustMemoryContext, bytes,
                static_cast<uint64_t>(size), 256,
                mayWrite ? 2u : 0u, &allocation);
        }
    }
    if (status != 0) {
        if (outputContentRevision != nullptr) *outputContentRevision = 0;
        error = "guestBufferCacheRustAllocationFailed:" + std::to_string(status);
        return false;
    }
    if (directTitleSource &&
        (outputContentRevision == nullptr || *outputContentRevision == 0)) {
        error = "guestBufferCacheTitleUploadRevisionMissing";
    }

    const auto releaseCandidate = [&]() {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (deviceLifetime_->alive &&
            deviceLifetime_->rustMemoryContext != nullptr) {
            const int32_t releaseStatus = peanuts_rust_gpu_memory_release(
                deviceLifetime_->rustMemoryContext, &allocation);
            if (releaseStatus != 0) {
                ++deviceLifetime_->rustReleaseFailures;
                try {
                    deviceLifetime_->orphanedRustAllocations.push_back({
                        allocation, 0, titleSessionHandle, 0,
                    });
                } catch (const std::bad_alloc&) {
                    // The manager remains busy until the context is abandoned.
                }
                error = "guestBufferCacheRustAllocationRollbackFailed:" +
                        std::to_string(releaseStatus);
            }
        } else {
            error = "guestBufferCacheRustContextExpiredDuringAllocation";
        }
    };

    if (!error.empty() || allocation.abi_version != 1 || allocation.status != 0 ||
        allocation.resource_id == 0 || allocation.generation == 0 ||
        allocation.byte_len != static_cast<uint64_t>(size) ||
        allocation.buffer_handle == 0 ||
        allocation.allocation_size < allocation.byte_len ||
        allocation.allocation_size > maxBytes_) {
        releaseCandidate();
        if (error.empty()) error = "guestBufferCacheRustAllocationTokenInvalid";
        return false;
    }

    if (allocation.allocation_size > static_cast<uint64_t>(size) &&
        !makeRoomLocked(allocation.allocation_size - static_cast<uint64_t>(size),
                        error)) {
        releaseCandidate();
        return false;
    }

    VkBuffer buffer = VK_NULL_HANDLE;
    static_assert(sizeof(buffer) == sizeof(allocation.buffer_handle),
                  "VkBuffer handle must match the ARM64 Rust allocation ABI");
    std::memcpy(&buffer, &allocation.buffer_handle, sizeof(buffer));
    if (buffer == VK_NULL_HANDLE) {
        releaseCandidate();
        if (error.empty()) error = "guestBufferCacheRustBufferHandleNull";
        return false;
    }

    uint64_t applicationPoolLeaseHandle = 0;
    if (directTitleSource) {
        PeanutsTitleSessionMemoryPoolLeaseReport poolLease{};
        const int32_t poolStatus = peanuts_title_session_reserve_memory_pool(
            titleSessionHandle, 0, allocation.allocation_size, &poolLease);
        if (poolStatus != 0 || poolLease.lease_handle == 0) {
            releaseCandidate();
            error = "guestBufferCacheApplicationPoolReserveFailed:" +
                    std::to_string(poolStatus);
            return false;
        }
        applicationPoolLeaseHandle = poolLease.lease_handle;
    }

    output.buffer = buffer;
    output.memory = VK_NULL_HANDLE;
    output.size = size;
    output.allocationSize = allocation.allocation_size;
    output.rustOwned = true;
    output.rustAllocation = allocation;
    output.titleSessionHandle = directTitleSource ? titleSessionHandle : 0;
    output.applicationPoolLeaseHandle = applicationPoolLeaseHandle;
    return true;
}

void GuestBufferCache::destroyCandidateLocked(
    GuestBuffer& buffer, uint64_t accountingId) noexcept {
    if (buffer.rustOwned) {
        bool released = false;
        bool deviceRetired = false;
        {
            std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
            if (deviceLifetime_->alive &&
                deviceLifetime_->rustMemoryContext != nullptr) {
                const int32_t status = peanuts_rust_gpu_memory_release(
                    deviceLifetime_->rustMemoryContext, &buffer.rustAllocation);
                if (status == 0) {
                    released = true;
                } else {
                    ++deviceLifetime_->rustReleaseFailures;
                    try {
                        deviceLifetime_->orphanedRustAllocations.push_back({
                            buffer.rustAllocation,
                            accountingId,
                            buffer.titleSessionHandle,
                            buffer.applicationPoolLeaseHandle,
                        });
                    } catch (const std::bad_alloc&) {
                        // Keep a tracked accounting pin until the cache context
                        // is abandoned at VkDevice teardown.
                    }
                }
            } else {
                deviceRetired = true;
            }
        }
        if (released && accountingId != 0) {
            (void)memoryManager_->forget(accountingId);
        } else if (deviceRetired && accountingId != 0) {
            (void)memoryManager_->forget(accountingId);
        } else if (accountingId != 0) {
            (void)memoryManager_->setPinned(accountingId, true);
        }
        if ((released || deviceRetired) &&
            buffer.titleSessionHandle != 0 &&
            buffer.applicationPoolLeaseHandle != 0) {
            (void)peanuts_title_session_release_memory_pool_lease(
                buffer.titleSessionHandle, buffer.applicationPoolLeaseHandle);
        }
        buffer = {};
        return;
    }
    destroyGuestBuffer(device_, buffer);
}

void GuestBufferCache::retryOrphanedRustAllocationsLocked() {
    std::vector<DeviceLifetime::OrphanedRustAllocation> released;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (!deviceLifetime_->alive ||
            deviceLifetime_->rustMemoryContext == nullptr ||
            deviceLifetime_->orphanedRustAllocations.empty()) {
            return;
        }
        auto& orphaned = deviceLifetime_->orphanedRustAllocations;
        try {
            released.reserve(orphaned.size());
        } catch (const std::bad_alloc&) {
            return;
        }
        auto it = orphaned.begin();
        while (it != orphaned.end()) {
            const int32_t status = peanuts_rust_gpu_memory_release(
                deviceLifetime_->rustMemoryContext, &it->allocation);
            if (status == 0) {
                released.push_back(*it);
                it = orphaned.erase(it);
            } else {
                ++it;
            }
        }
    }
    for (const auto& allocation : released) {
        if (allocation.accountingId != 0)
            (void)memoryManager_->forget(allocation.accountingId);
        if (allocation.titleSessionHandle != 0 &&
            allocation.applicationPoolLeaseHandle != 0) {
            (void)peanuts_title_session_release_memory_pool_lease(
                allocation.titleSessionHandle,
                allocation.applicationPoolLeaseHandle);
        }
    }
}

bool GuestBufferCache::rustMemoryEnabled() const {
    std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
    return deviceLifetime_->rustMemoryContext != nullptr &&
           deviceLifetime_->alive;
}

int32_t GuestBufferCache::rustMemoryStatus() const {
    std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
    return deviceLifetime_->rustMemoryStatus;
}

uint64_t GuestBufferCache::rustSubmissionFailures() const {
    std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
    return deviceLifetime_->rustSubmissionFailures;
}

bool GuestBufferCache::readCpuSnapshot(
    const GuestBuffer& buffer, uint64_t offset,
    std::vector<uint8_t>& output, std::string& error) const {
    output.clear();
    error.clear();
    if (offset >= buffer.size) {
        error = "guestBufferReadOffsetOutOfRange";
        return false;
    }
    const uint64_t byteCount = static_cast<uint64_t>(buffer.size) - offset;
    if (byteCount > static_cast<uint64_t>(std::numeric_limits<size_t>::max())) {
        error = "guestBufferReadSizeOverflow";
        return false;
    }
    try {
        output.resize(static_cast<size_t>(byteCount));
    } catch (const std::bad_alloc&) {
        error = "guestBufferReadHostAllocationFailed";
        return false;
    }

    if (buffer.rustOwned) {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (!deviceLifetime_->alive ||
            deviceLifetime_->rustMemoryContext == nullptr) {
            output.clear();
            error = "guestBufferCacheRustMemoryContextExpired";
            return false;
        }
        const int32_t status = peanuts_rust_gpu_memory_read(
            deviceLifetime_->rustMemoryContext, &buffer.rustAllocation,
            offset, output.data(), output.size());
        if (status != 0) {
            output.clear();
            error = "guestBufferRustReadFailed:" + std::to_string(status);
            return false;
        }
        return true;
    }

    if (buffer.memory == VK_NULL_HANDLE || device_ == VK_NULL_HANDLE) {
        output.clear();
        error = "guestBufferReadBackingUnavailable";
        return false;
    }
    void* mapped = nullptr;
    const VkResult mapStatus = vkMapMemory(
        device_, buffer.memory, 0, VK_WHOLE_SIZE, 0, &mapped);
    if (mapStatus != VK_SUCCESS || mapped == nullptr) {
        output.clear();
        error = "guestBufferReadMapFailed:" + std::to_string(mapStatus);
        return false;
    }
    VkMappedMemoryRange range{VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE};
    range.memory = buffer.memory;
    range.offset = 0;
    range.size = VK_WHOLE_SIZE;
    const VkResult invalidateStatus = vkInvalidateMappedMemoryRanges(
        device_, 1, &range);
    if (invalidateStatus != VK_SUCCESS) {
        vkUnmapMemory(device_, buffer.memory);
        output.clear();
        error = "guestBufferReadInvalidateFailed:" +
                std::to_string(invalidateStatus);
        return false;
    }
    std::memcpy(output.data(),
                static_cast<const uint8_t*>(mapped) + offset, output.size());
    vkUnmapMemory(device_, buffer.memory);
    return true;
}

bool GuestBufferCache::markSubmissionUsed(
    const std::vector<GuestBufferLease>& leases,
    uint64_t submissionSerial, std::string& error) {
    error.clear();
    if (submissionSerial == 0) {
        error = "guestBufferCacheSubmissionSerialInvalid";
        return false;
    }

    std::lock_guard<std::mutex> lock(mutex_);
    std::vector<uint64_t> resourceIds;
    std::vector<uint64_t> gpuWriteResourceIds;
    try {
        resourceIds.reserve(leases.size());
        gpuWriteResourceIds.reserve(leases.size());
        auto markEntry = [&](Entry& entry) {
            if (!entry.resource) return;
            const bool referenced = std::any_of(
                leases.begin(), leases.end(), [&](const GuestBufferLease& lease) {
                    return lease && lease.get() == entry.resource.get();
                });
            if (!referenced) return;
            entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
            (void)memoryManager_->touch(entry.memoryAllocationId, entry.lastUseSerial);
            (void)memoryManager_->setPinned(entry.memoryAllocationId, true);
            if (!entry.resource->rustOwned) return;
            const uint64_t id = entry.resource->rustAllocation.resource_id;
            if (id == 0 || std::find(resourceIds.begin(), resourceIds.end(), id) !=
                               resourceIds.end()) return;
            resourceIds.push_back(id);
            if (entry.resource->rustAllocation.access != 0)
                gpuWriteResourceIds.push_back(id);
        };
        for (auto& entry : live_) markEntry(entry);
        for (auto& entry : retired_) markEntry(entry);
    } catch (const std::bad_alloc&) {
        error = "guestBufferCacheSubmissionMetadataAllocationFailed";
        return false;
    }

    if (resourceIds.empty()) return true;

    uint64_t rustSerial = 0;
    std::multimap<uint64_t, uint64_t>::iterator reservation;
    try {
        if (nextRustSubmissionSerial_ == 0) {
            error = "guestBufferCacheRustSubmissionSerialExhausted";
            return false;
        }
        rustSerial = nextRustSubmissionSerial_;
        reservation = rustSubmissionSerials_.emplace(submissionSerial, rustSerial);
    } catch (const std::bad_alloc&) {
        error = "guestBufferCacheRustSubmissionTrackingAllocationFailed";
        return false;
    }

    int32_t status = -1;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (deviceLifetime_->alive &&
            deviceLifetime_->rustMemoryContext != nullptr) {
            status = peanuts_rust_gpu_memory_prepare_submission(
                deviceLifetime_->rustMemoryContext, rustSerial,
                resourceIds.data(), resourceIds.size(),
                gpuWriteResourceIds.empty() ? nullptr : gpuWriteResourceIds.data(),
                gpuWriteResourceIds.size());
            if (status == 0) {
                status = peanuts_rust_gpu_memory_commit_submission(
                    deviceLifetime_->rustMemoryContext, rustSerial);
                if (status != 0) {
                    uint64_t ignoredWatermark = 0;
                    (void)peanuts_rust_gpu_memory_cancel_submission(
                        deviceLifetime_->rustMemoryContext, rustSerial,
                        &ignoredWatermark);
                }
            }
            if (status != 0) ++deviceLifetime_->rustSubmissionFailures;
        } else {
            status = -2;
            ++deviceLifetime_->rustSubmissionFailures;
        }
    }

    if (status != 0) {
        rustSubmissionSerials_.erase(reservation);
        error = "guestBufferCacheRustSubmissionFailed:" + std::to_string(status);
        return false;
    }
    nextRustSubmissionSerial_ =
        rustSerial == std::numeric_limits<uint64_t>::max() ? 0 : rustSerial + 1;
    return true;
}

bool GuestBufferCache::acquire(
    const peanuts::gpu::GuestGpuAllocationIdentity& identity,
    uint64_t revision, const uint8_t* bytes, VkDeviceSize size,
    VkBufferUsageFlags usage, GuestBuffer*& output,
    bool& cacheHit, std::string& error) {
    output = nullptr;
    cacheHit = false;
    error.clear();
    if (!identity.valid() || identity.size != static_cast<uint64_t>(size) ||
        revision == 0 || bytes == nullptr || size == 0 || usage == 0) {
        error = "invalidGuestBufferCacheIdentityOrUpload";
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = std::find_if(live_.begin(), live_.end(), [&](const Entry& entry) {
        return entry.identity == identity && entry.usage == usage;
    });
    if (it != live_.end() && it->revision == revision && it->resource->size == size) {
        ++hits_;
        cacheHit = true;
        it->rawPointerExposed = true;
        (void)memoryManager_->touch(it->memoryAllocationId, it->lastUseSerial);
        (void)memoryManager_->setPinned(it->memoryAllocationId, true);
        output = it->resource.get();
        return true;
    }
    if (size > maxBytes_) {
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }

    GuestBuffer candidate{};
    if (!allocateCandidateLocked(bytes, size, usage, candidate, error))
        return false;
    if (candidate.allocationSize == 0 || candidate.allocationSize > maxBytes_) {
        destroyCandidateLocked(candidate);
        error = "guestBufferCacheInvalidAllocationSize";
        return false;
    }

    const uint64_t allocationId = memoryManager_->allocateId();
    if (allocationId == 0 ||
        memoryManager_->track(allocationId, candidate.allocationSize, 0, true) !=
            PEANUTS_VRAM_STATUS_OK) {
        destroyCandidateLocked(candidate);
        error = "guestBufferCacheVramTrackingFailed";
        return false;
    }

    const auto deleter = [lifetime = deviceLifetime_, manager = memoryManager_,
                          completed = completedSerialState_, allocationId](GuestBuffer* resource) {
        if (!resource) return;
        bool safelyReleased = false;
        bool deviceAlreadyRetired = false;
        if (resource->rustOwned) {
            {
                std::lock_guard<std::mutex> lock(lifetime->mutex);
                if (lifetime->alive && lifetime->rustMemoryContext != nullptr) {
                    const int32_t status = peanuts_rust_gpu_memory_release(
                        lifetime->rustMemoryContext, &resource->rustAllocation);
                    if (status == 0) {
                        safelyReleased = true;
                    } else {
                        ++lifetime->rustReleaseFailures;
                        try {
                            lifetime->orphanedRustAllocations.push_back({
                                resource->rustAllocation,
                                allocationId,
                                resource->titleSessionHandle,
                                resource->applicationPoolLeaseHandle,
                            });
                        } catch (const std::bad_alloc&) {
                            // Preserve the accounting pin; the context will be
                            // abandoned at VkDevice teardown if retry metadata
                            // cannot be allocated.
                        }
                    }
                } else {
                    deviceAlreadyRetired = true;
                }
            }
        } else {
            {
                std::lock_guard<std::mutex> lock(lifetime->mutex);
                if (lifetime->alive && lifetime->device != VK_NULL_HANDLE) {
                    destroyGuestBuffer(lifetime->device, *resource);
                    safelyReleased = true;
                } else {
                    deviceAlreadyRetired = true;
                }
            }
        }

        if (safelyReleased) {
            const int32_t committed = manager->commitEviction(
                allocationId, completed->load(std::memory_order_acquire));
            if (committed != PEANUTS_VRAM_STATUS_OK)
                (void)manager->forget(allocationId);
        } else if (deviceAlreadyRetired) {
            // vkDestroyDevice owns final native cleanup after context abandon.
            (void)manager->forget(allocationId);
        } else {
            (void)manager->setPinned(allocationId, true);
        }
        if ((safelyReleased || deviceAlreadyRetired) &&
            resource->titleSessionHandle != 0 &&
            resource->applicationPoolLeaseHandle != 0) {
            (void)peanuts_title_session_release_memory_pool_lease(
                resource->titleSessionHandle,
                resource->applicationPoolLeaseHandle);
        }
        delete resource;
    };

    GuestBuffer* raw = nullptr;
    try {
        raw = new GuestBuffer(candidate);
    } catch (const std::bad_alloc&) {
        if (candidate.rustOwned) {
            destroyCandidateLocked(candidate, allocationId);
        } else {
            destroyCandidateLocked(candidate);
            (void)memoryManager_->forget(allocationId);
        }
        error = "guestBufferCacheHostAllocationFailed";
        return false;
    }
    std::shared_ptr<GuestBuffer> owned;
    try {
        owned = std::shared_ptr<GuestBuffer>(raw, deleter);
    } catch (const std::bad_alloc&) {
        error = "guestBufferCacheLeaseControlAllocationFailed";
        return false;
    }

    Entry replacement{};
    replacement.identity = identity;
    replacement.revision = revision;
    replacement.usage = usage;
    replacement.memoryAllocationId = allocationId;
    replacement.rawPointerExposed = true;
    replacement.resource = std::move(owned);
    try {
        it = std::find_if(live_.begin(), live_.end(), [&](const Entry& entry) {
            return entry.identity == identity && entry.usage == usage;
        });
        if (it != live_.end()) {
            const auto liveIndex = static_cast<size_t>(std::distance(live_.begin(), it));
            retired_.push_back(live_[liveIndex]);
            live_[liveIndex] = std::move(replacement);
            output = live_[liveIndex].resource.get();
        } else {
            live_.push_back(std::move(replacement));
            output = live_.back().resource.get();
        }
    } catch (const std::bad_alloc&) {
        error = "guestBufferCacheEntryAllocationFailed";
        return false;
    }
    allocatedBytes_ += candidate.allocationSize;
    ++misses_;
    return output != nullptr;
}

bool GuestBufferCache::acquireLeaseInternal(
    const peanuts::gpu::GuestGpuAllocationIdentity& identity,
    uint64_t revision, const uint8_t* bytes, VkDeviceSize size,
    VkBufferUsageFlags usage, GuestBufferLease& output,
    bool& cacheHit, std::string& error, uint64_t titleSessionHandle,
    uint64_t titleGuestGpuVa,
    const PeanutsTitleGuestGpuBufferIdentity* titleIdentity) {
    output.reset();
    cacheHit = false;
    error.clear();
    const bool directTitleSource = titleSessionHandle != 0 &&
        titleGuestGpuVa != 0 && titleIdentity != nullptr &&
        titleIdentity->memory_handle != 0 &&
        titleIdentity->allocation_generation != 0;
    if (!identity.valid() || identity.size != static_cast<uint64_t>(size) ||
        revision == 0 || (bytes == nullptr && !directTitleSource) ||
        size == 0 || usage == 0 || (titleSessionHandle != 0 && !directTitleSource)) {
        error = "invalidGuestBufferCacheIdentityOrUpload";
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = std::find_if(live_.begin(), live_.end(), [&](const Entry& entry) {
        return entry.identity == identity && entry.usage == usage;
    });
    if (it != live_.end() && it->revision == revision && it->resource->size == size) {
        ++hits_;
        cacheHit = true;
        output = it->resource;
        (void)memoryManager_->touch(it->memoryAllocationId, it->lastUseSerial);
        (void)memoryManager_->setPinned(it->memoryAllocationId, true);
        return true;
    }
    if (size > maxBytes_) {
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }

    GuestBuffer candidate{};
    uint64_t uploadedContentRevision = 0;
    if (!allocateCandidateLocked(
            bytes, size, usage, candidate, error,
            titleSessionHandle, titleGuestGpuVa, titleIdentity,
            directTitleSource ? &uploadedContentRevision : nullptr))
        return false;
    if (directTitleSource) {
        if (uploadedContentRevision == 0) {
            destroyCandidateLocked(candidate);
            error = "guestBufferCacheTitleUploadRevisionInvalid";
            return false;
        }
        // Use the exact revision returned with the Rust-owned snapshot. The
        // guest may have written after the preceding identity query.
        revision = uploadedContentRevision;
    }
    if (candidate.allocationSize == 0 || candidate.allocationSize > maxBytes_) {
        destroyCandidateLocked(candidate);
        error = "guestBufferCacheInvalidAllocationSize";
        return false;
    }

    const uint64_t allocationId = memoryManager_->allocateId();
    if (allocationId == 0 ||
        memoryManager_->track(allocationId, candidate.allocationSize, 0, false) !=
            PEANUTS_VRAM_STATUS_OK) {
        destroyCandidateLocked(candidate);
        error = "guestBufferCacheVramTrackingFailed";
        return false;
    }

    const auto deleter = [lifetime = deviceLifetime_, manager = memoryManager_,
                          completed = completedSerialState_, allocationId](GuestBuffer* resource) {
        if (!resource) return;
        bool safelyReleased = false;
        bool deviceAlreadyRetired = false;
        if (resource->rustOwned) {
            {
                std::lock_guard<std::mutex> lock(lifetime->mutex);
                if (lifetime->alive && lifetime->rustMemoryContext != nullptr) {
                    const int32_t status = peanuts_rust_gpu_memory_release(
                        lifetime->rustMemoryContext, &resource->rustAllocation);
                    if (status == 0) {
                        safelyReleased = true;
                    } else {
                        ++lifetime->rustReleaseFailures;
                        try {
                            lifetime->orphanedRustAllocations.push_back({
                                resource->rustAllocation,
                                allocationId,
                                resource->titleSessionHandle,
                                resource->applicationPoolLeaseHandle,
                            });
                        } catch (const std::bad_alloc&) {
                            // Preserve the accounting pin; the context will be
                            // abandoned at VkDevice teardown if retry metadata
                            // cannot be allocated.
                        }
                    }
                } else {
                    deviceAlreadyRetired = true;
                }
            }
        } else {
            {
                std::lock_guard<std::mutex> lock(lifetime->mutex);
                if (lifetime->alive && lifetime->device != VK_NULL_HANDLE) {
                    destroyGuestBuffer(lifetime->device, *resource);
                    safelyReleased = true;
                } else {
                    deviceAlreadyRetired = true;
                }
            }
        }

        if (safelyReleased) {
            const int32_t committed = manager->commitEviction(
                allocationId, completed->load(std::memory_order_acquire));
            if (committed != PEANUTS_VRAM_STATUS_OK)
                (void)manager->forget(allocationId);
        } else if (deviceAlreadyRetired) {
            // vkDestroyDevice owns final native cleanup after context abandon.
            (void)manager->forget(allocationId);
        } else {
            (void)manager->setPinned(allocationId, true);
        }
        if ((safelyReleased || deviceAlreadyRetired) &&
            resource->titleSessionHandle != 0 &&
            resource->applicationPoolLeaseHandle != 0) {
            (void)peanuts_title_session_release_memory_pool_lease(
                resource->titleSessionHandle,
                resource->applicationPoolLeaseHandle);
        }
        delete resource;
    };

    GuestBuffer* raw = nullptr;
    try {
        raw = new GuestBuffer(candidate);
    } catch (const std::bad_alloc&) {
        if (candidate.rustOwned) {
            destroyCandidateLocked(candidate, allocationId);
        } else {
            destroyCandidateLocked(candidate);
            (void)memoryManager_->forget(allocationId);
        }
        error = "guestBufferCacheHostAllocationFailed";
        return false;
    }
    std::shared_ptr<GuestBuffer> owned;
    try {
        owned = std::shared_ptr<GuestBuffer>(raw, deleter);
    } catch (const std::bad_alloc&) {
        error = "guestBufferCacheLeaseControlAllocationFailed";
        return false;
    }

    Entry replacement{};
    replacement.identity = identity;
    replacement.revision = revision;
    replacement.usage = usage;
    replacement.memoryAllocationId = allocationId;
    replacement.resource = std::move(owned);
    try {
        it = std::find_if(live_.begin(), live_.end(), [&](const Entry& entry) {
            return entry.identity == identity && entry.usage == usage;
        });
        if (it != live_.end()) {
            const auto liveIndex = static_cast<size_t>(std::distance(live_.begin(), it));
            retired_.push_back(live_[liveIndex]);
            live_[liveIndex] = std::move(replacement);
            output = live_[liveIndex].resource;
        } else {
            live_.push_back(std::move(replacement));
            output = live_.back().resource;
        }
    } catch (const std::bad_alloc&) {
        error = "guestBufferCacheEntryAllocationFailed";
        return false;
    }
    (void)memoryManager_->setPinned(allocationId, true);
    allocatedBytes_ += candidate.allocationSize;
    ++misses_;
    return true;
}

bool GuestBufferCache::acquireLease(
    const peanuts::gpu::GuestGpuAllocationIdentity& identity,
    uint64_t revision, const uint8_t* bytes, VkDeviceSize size,
    VkBufferUsageFlags usage, GuestBufferLease& output,
    bool& cacheHit, std::string& error) {
    return acquireLeaseInternal(identity, revision, bytes, size, usage,
                                output, cacheHit, error, 0, 0, nullptr);
}

bool GuestBufferCache::acquireTitleGpuVaLease(
    uint64_t sessionHandle, uint64_t guestGpuVa, VkDeviceSize size,
    VkBufferUsageFlags usage, GuestBufferLease& output, bool& cacheHit,
    std::string& error) {
    output.reset();
    cacheHit = false;
    error.clear();
    if (sessionHandle == 0 || guestGpuVa == 0 || size == 0 ||
        size > static_cast<VkDeviceSize>(std::numeric_limits<size_t>::max()) ||
        usage == 0) {
        error = "invalidAuthenticatedTitleGpuBufferRequest";
        return false;
    }

    PeanutsTitleGuestGpuBufferIdentity titleIdentity{};
    const int32_t status = peanuts_title_session_guest_gpu_buffer_identity(
        sessionHandle, guestGpuVa, static_cast<size_t>(size), &titleIdentity);
    if (status != 0 || titleIdentity.memory_handle == 0 ||
        titleIdentity.allocation_generation == 0 ||
        titleIdentity.content_revision == 0) {
        error = "authenticatedTitleGpuBufferIdentityFailed:" +
                std::to_string(status);
        return false;
    }

    peanuts::gpu::GuestGpuAllocationIdentity identity{};
    identity.memoryHandle = titleIdentity.memory_handle;
    identity.allocationGeneration = titleIdentity.allocation_generation;
    identity.allocationOffset = titleIdentity.allocation_offset;
    identity.size = static_cast<uint64_t>(size);
    identity.processNamespace = sessionHandle;
    if (!identity.valid()) {
        error = "authenticatedTitleGpuBufferIdentityInvalid";
        return false;
    }
    return acquireLeaseInternal(
        identity, titleIdentity.content_revision, nullptr, size, usage,
        output, cacheHit, error, sessionHandle, guestGpuVa, &titleIdentity);
}

bool GuestBufferCache::acquire(uint64_t legacyKey, uint64_t revision,
                               const uint8_t* bytes, VkDeviceSize size,
                               VkBufferUsageFlags usage, GuestBuffer*& output,
                               bool& cacheHit, std::string& error) {
    output = nullptr;
    cacheHit = false;
    error.clear();
    if (legacyKey == 0 || revision == 0 || bytes == nullptr || size == 0 || usage == 0) {
        error = "invalidGuestBufferCacheKeyOrUpload";
        return false;
    }
    peanuts::gpu::GuestGpuAllocationIdentity identity{};
    identity.legacy = true;
    identity.legacyKey = legacyKey;
    identity.size = static_cast<uint64_t>(size);
    return acquire(identity, revision, bytes, size, usage, output, cacheHit, error);
}

bool GuestBufferCache::acquireLease(uint64_t legacyKey, uint64_t revision,
                                    const uint8_t* bytes, VkDeviceSize size,
                                    VkBufferUsageFlags usage, GuestBufferLease& output,
                                    bool& cacheHit, std::string& error) {
    output.reset();
    cacheHit = false;
    error.clear();
    if (legacyKey == 0 || revision == 0 || bytes == nullptr || size == 0 || usage == 0) {
        error = "invalidGuestBufferCacheKeyOrUpload";
        return false;
    }
    peanuts::gpu::GuestGpuAllocationIdentity identity{};
    identity.legacy = true;
    identity.legacyKey = legacyKey;
    identity.size = static_cast<uint64_t>(size);
    return acquireLease(identity, revision, bytes, size, usage, output, cacheHit, error);
}

void GuestBufferCache::markUsed(
    const GuestBufferLease& lease, uint64_t submissionSerial) {
    if (!lease) return;
    std::vector<GuestBufferLease> leases;
    try {
        leases.push_back(lease);
    } catch (const std::bad_alloc&) {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        ++deviceLifetime_->rustSubmissionFailures;
        return;
    }
    std::string ignored;
    (void)markSubmissionUsed(leases, submissionSerial, ignored);
}

void GuestBufferCache::markUsed(
    uint64_t allocationKey, VkBufferUsageFlags usage,
    uint64_t submissionSerial) {
    std::vector<GuestBufferLease> leases;
    try {
        std::lock_guard<std::mutex> lock(mutex_);
        auto collect = [&](const Entry& entry) {
            if (entry.identity.legacy && entry.identity.legacyKey == allocationKey &&
                entry.usage == usage && entry.resource) {
                leases.push_back(entry.resource);
            }
        };
        for (const auto& entry : live_) collect(entry);
        for (const auto& entry : retired_) collect(entry);
    } catch (const std::bad_alloc&) {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        ++deviceLifetime_->rustSubmissionFailures;
        return;
    }
    std::string ignored;
    (void)markSubmissionUsed(leases, submissionSerial, ignored);
}

bool GuestBufferCache::invalidateAllocation(
    const peanuts::gpu::GuestGpuAllocationIdentity& identity,
    size_t& invalidatedEntries, std::string& error) {
    invalidatedEntries = 0;
    error.clear();
    if (!identity.valid()) {
        error = "invalidGuestAllocationIdentity";
        return false;
    }
    const auto sameAllocation = [&identity](
        const peanuts::gpu::GuestGpuAllocationIdentity& candidate) {
        return candidate.sameAllocation(identity);
    };
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = live_.begin();
    while (it != live_.end()) {
        if (!sameAllocation(it->identity)) {
            ++it;
            continue;
        }
        try {
            retired_.push_back(*it);
        } catch (const std::bad_alloc&) {
            error = "guestBufferCacheRetirementAllocationFailed";
            return false;
        }
        it = live_.erase(it);
        ++invalidatedEntries;
    }
    syncMemoryPinsLocked();
    return true;
}

void GuestBufferCache::collect(uint64_t completedSubmissionSerial) {
    std::lock_guard<std::mutex> lock(mutex_);
    completedSubmissionSerial_ = std::max(completedSubmissionSerial_,
                                           completedSubmissionSerial);
    completedSerialState_->store(completedSubmissionSerial_, std::memory_order_release);

    // Complete Rust-internal serials only when their corresponding renderer
    // fence watermark is complete. Rust itself advances a second contiguous
    // watermark, so out-of-order fences cannot release a live backing early.
    if (!rustSubmissionSerials_.empty()) {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (deviceLifetime_->rustMemoryContext != nullptr) {
            auto serial = rustSubmissionSerials_.begin();
            while (serial != rustSubmissionSerials_.end() &&
                   serial->first <= completedSubmissionSerial_) {
                uint64_t ignoredWatermark = 0;
                const int32_t status = peanuts_rust_gpu_memory_complete_submission(
                    deviceLifetime_->rustMemoryContext, serial->second,
                    &ignoredWatermark);
                if (status != 0) {
                    ++deviceLifetime_->rustSubmissionFailures;
                    return;
                }
                serial = rustSubmissionSerials_.erase(serial);
            }
        } else {
            // The native device/context is being retired. Its backings will be
            // reclaimed by vkDestroyDevice, not through Ash after teardown.
            rustSubmissionSerials_.clear();
        }
    }

    retryOrphanedRustAllocationsLocked();
    auto it = retired_.begin();
    while (it != retired_.end()) {
        if (it->lastUseSerial <= completedSubmissionSerial_ &&
            it->resource && it->resource.use_count() == 1) {
            (void)memoryManager_->setPinned(it->memoryAllocationId, false);
            allocatedBytes_ -= std::min(allocatedBytes_, it->resource->allocationSize);
            it = retired_.erase(it);
        } else {
            ++it;
        }
    }
}

bool GuestBufferCache::trimToTarget(uint64_t targetBytes, size_t& evictedEntries,
                                    uint64_t& freedBytes, std::string& error) {
    std::lock_guard<std::mutex> lock(mutex_);
    syncMemoryPinsLocked();
    std::vector<uint64_t> plan;
    uint64_t projected = 0;
    uint32_t flags = 0;
    const int32_t status = memoryManager_->planTrim(
        targetBytes, completedSubmissionSerial_, plan, projected, flags);
    if (status != PEANUTS_VRAM_STATUS_OK &&
        status != PEANUTS_VRAM_STATUS_EVICTION_REQUIRED &&
        status != PEANUTS_VRAM_STATUS_HARD_LIMIT_BLOCKED) {
        error = "guestBufferCacheTrimPlanFailed:" + std::to_string(status);
        evictedEntries = 0;
        freedBytes = 0;
        return false;
    }
    if (!evictPlannedEntriesLocked(plan, evictedEntries, freedBytes, error))
        return false;
    VramManagerStatsFfi current{};
    if (!memoryManager_->stats(current) || current.used_bytes > targetBytes) {
        error = "guestBufferCacheTrimTargetNotReached";
        return false;
    }
    error.clear();
    return true;
}

bool GuestBufferCache::reset() {
    std::lock_guard<std::mutex> lock(mutex_);
    const auto hasExternalLease = [](const Entry& entry) {
        return entry.resource && entry.resource.use_count() > 1;
    };
    if (std::any_of(live_.begin(), live_.end(), hasExternalLease) ||
        std::any_of(retired_.begin(), retired_.end(), hasExternalLease)) {
        return false;
    }

    bool rustDeviceIdle = false;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (deviceLifetime_->rustMemoryContext != nullptr) {
            if (device_ == VK_NULL_HANDLE || vkDeviceWaitIdle(device_) != VK_SUCCESS)
                return false;
            uint64_t ignoredRustWatermark = 0;
            const int32_t status =
                peanuts_rust_gpu_memory_complete_all_after_device_idle(
                    deviceLifetime_->rustMemoryContext, &ignoredRustWatermark);
            if (status != 0) {
                ++deviceLifetime_->rustSubmissionFailures;
                return false;
            }
            // Rust uses an independent cache-local serial namespace. Do not
            // merge its watermark into the renderer's C++ serial watermark.
            rustSubmissionSerials_.clear();
            rustDeviceIdle = true;
        }
    }

    if (rustDeviceIdle) {
        uint64_t lastRendererSerial = completedSubmissionSerial_;
        for (const auto& entry : live_)
            lastRendererSerial = std::max(lastRendererSerial, entry.lastUseSerial);
        for (const auto& entry : retired_)
            lastRendererSerial = std::max(lastRendererSerial, entry.lastUseSerial);
        completedSubmissionSerial_ = lastRendererSerial;
        completedSerialState_->store(
            completedSubmissionSerial_, std::memory_order_release);
    }
    syncMemoryPinsLocked();
    for (auto& entry : live_)
        (void)memoryManager_->setPinned(entry.memoryAllocationId, false);
    for (auto& entry : retired_)
        (void)memoryManager_->setPinned(entry.memoryAllocationId, false);
    live_.clear();
    retired_.clear();
    allocatedBytes_ = 0;

    retryOrphanedRustAllocationsLocked();
    uint64_t reserveSessionHandle = 0;
    uint64_t reserveLeaseHandle = 0;
    {
        std::lock_guard<std::mutex> lifetimeLock(deviceLifetime_->mutex);
        if (!deviceLifetime_->orphanedRustAllocations.empty()) return false;
        if (deviceLifetime_->rustMemoryContext != nullptr) {
            const int32_t status = peanuts_rust_gpu_memory_context_destroy(
                deviceLifetime_->rustMemoryContext);
            if (status != 0) {
                deviceLifetime_->rustMemoryStatus = status;
                return false;
            }
            deviceLifetime_->rustMemoryContext = nullptr;
            deviceLifetime_->rustMemoryPoolReserveBytes = 0;
            deviceLifetime_->rustMemoryStatus = 0;
        }
        reserveSessionHandle = deviceLifetime_->titleSessionHandle;
        reserveLeaseHandle = deviceLifetime_->applicationPoolReserveLeaseHandle;
        deviceLifetime_->titleSessionHandle = 0;
        deviceLifetime_->applicationPoolReserveLeaseHandle = 0;
    }
    if (reserveSessionHandle != 0 && reserveLeaseHandle != 0) {
        // If the title has already stopped, its registry teardown has already
        // released this lease. A failed late release is therefore harmless.
        (void)peanuts_title_session_release_memory_pool_lease(
            reserveSessionHandle, reserveLeaseHandle);
    }
    // Both tracker layers start a new epoch after a successful device-idle
    // reset. Never carry the old completed watermark into new serial 1 work.
    rustSubmissionSerials_.clear();
    nextRustSubmissionSerial_ = 1;
    completedSubmissionSerial_ = 0;
    completedSerialState_->store(0, std::memory_order_release);
    return true;
}

uint64_t GuestBufferCache::hits() const { std::lock_guard<std::mutex> lock(mutex_); return hits_; }
uint64_t GuestBufferCache::misses() const { std::lock_guard<std::mutex> lock(mutex_); return misses_; }
size_t GuestBufferCache::liveCount() const { std::lock_guard<std::mutex> lock(mutex_); return live_.size(); }
size_t GuestBufferCache::retiredCount() const { std::lock_guard<std::mutex> lock(mutex_); return retired_.size(); }
uint64_t GuestBufferCache::allocatedBytes() const { std::lock_guard<std::mutex> lock(mutex_); return allocatedBytes_; }
uint64_t GuestBufferCache::maxBytes() const { return maxBytes_; }
}
