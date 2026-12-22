#include "vulkan_guest_buffer_cache.h"
#include <algorithm>
#include <utility>
#include <new>
#include <limits>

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
        device_ == VK_NULL_HANDLE || maxBytes_ == 0) {
        deviceLifetime_->rustMemoryStatus = -1;
        return;
    }
    constexpr uint64_t kRustMemoryBudgetCap = 1024ULL * 1024ULL * 1024ULL;
    constexpr uint64_t kGpuPageSize = 4096;
    const uint64_t budget = std::min(maxBytes_, kRustMemoryBudgetCap);
    const uint64_t pageCount = std::max<uint64_t>(
        1, (budget + kGpuPageSize - 1) / kGpuPageSize);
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
    if (status == 0 && context == nullptr) deviceLifetime_->rustMemoryStatus = -2;
}

GuestBufferCache::~GuestBufferCache() {
    // reset() waits for device idle before asking Rust to release its managed
    // allocations. A caller-held lease can prevent reset; in that case abandon
    // Rust wrappers before VkDevice destruction so a late deleter never calls
    // into a stale Vulkan dispatch table.
    if (!reset()) {
        if (device_ != VK_NULL_HANDLE) (void)vkDeviceWaitIdle(device_);
        std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
        if (deviceLifetime_->rustMemoryContext != nullptr) {
            (void)peanuts_rust_gpu_memory_context_abandon_after_device_idle(
                deviceLifetime_->rustMemoryContext);
            deviceLifetime_->rustMemoryContext = nullptr;
        }
        if (memoryManager_) {
            for (const auto& orphan : deviceLifetime_->orphanedRustAllocations)
                (void)memoryManager_->forget(orphan.second);
        }
        deviceLifetime_->orphanedRustAllocations.clear();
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
    if (additionalBytes > maxBytes_) {
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }

    syncMemoryPinsLocked();
    std::vector<uint64_t> plan;
    uint64_t projected = 0;
    uint32_t flags = 0;
    const int32_t status = memoryManager_->planEviction(
        additionalBytes, completedSubmissionSerial_, plan, projected, flags);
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
        additionalBytes > stats.budget_bytes ||
        stats.used_bytes > stats.budget_bytes - additionalBytes) {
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
    if (!uploadGuestBuffer(physicalDevice_, device_, bytes, size, usage, candidate,
                           error, &GuestBufferCache::preflightUploadAllocation, this))
        return false;
    if (candidate.allocationSize == 0 || candidate.allocationSize > maxBytes_) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheInvalidAllocationSize";
        return false;
    }

    const uint64_t allocationId = memoryManager_->allocateId();
    if (allocationId == 0 ||
        memoryManager_->track(allocationId, candidate.allocationSize, 0, true) !=
            PEANUTS_VRAM_STATUS_OK) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheVramTrackingFailed";
        return false;
    }

    const auto deleter = [lifetime = deviceLifetime_, manager = memoryManager_,
                          completed = completedSerialState_, allocationId](GuestBuffer* resource) {
        if (!resource) return;
        bool destroyedOnLiveDevice = false;
        {
            std::lock_guard<std::mutex> lock(lifetime->mutex);
            if (lifetime->alive && lifetime->device != VK_NULL_HANDLE) {
                destroyGuestBuffer(lifetime->device, *resource);
                destroyedOnLiveDevice = true;
            }
        }
        if (destroyedOnLiveDevice) {
            const int32_t committed = manager->commitEviction(
                allocationId, completed->load(std::memory_order_acquire));
            if (committed != PEANUTS_VRAM_STATUS_OK) (void)manager->forget(allocationId);
        } else {
            // VkDevice teardown owns cleanup when a lease outlives its cache.
            (void)manager->forget(allocationId);
        }
        delete resource;
    };

    GuestBuffer* raw = nullptr;
    try {
        raw = new GuestBuffer(candidate);
    } catch (const std::bad_alloc&) {
        destroyGuestBuffer(device_, candidate);
        (void)memoryManager_->forget(allocationId);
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

bool GuestBufferCache::acquireLease(
    const peanuts::gpu::GuestGpuAllocationIdentity& identity,
    uint64_t revision, const uint8_t* bytes, VkDeviceSize size,
    VkBufferUsageFlags usage, GuestBufferLease& output,
    bool& cacheHit, std::string& error) {
    output.reset();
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
    if (!uploadGuestBuffer(physicalDevice_, device_, bytes, size, usage, candidate,
                           error, &GuestBufferCache::preflightUploadAllocation, this))
        return false;
    if (candidate.allocationSize == 0 || candidate.allocationSize > maxBytes_) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheInvalidAllocationSize";
        return false;
    }

    const uint64_t allocationId = memoryManager_->allocateId();
    if (allocationId == 0 ||
        memoryManager_->track(allocationId, candidate.allocationSize, 0, false) !=
            PEANUTS_VRAM_STATUS_OK) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheVramTrackingFailed";
        return false;
    }

    const auto deleter = [lifetime = deviceLifetime_, manager = memoryManager_,
                          completed = completedSerialState_, allocationId](GuestBuffer* resource) {
        if (!resource) return;
        bool destroyedOnLiveDevice = false;
        {
            std::lock_guard<std::mutex> lock(lifetime->mutex);
            if (lifetime->alive && lifetime->device != VK_NULL_HANDLE) {
                destroyGuestBuffer(lifetime->device, *resource);
                destroyedOnLiveDevice = true;
            }
        }
        if (destroyedOnLiveDevice) {
            const int32_t committed = manager->commitEviction(
                allocationId, completed->load(std::memory_order_acquire));
            if (committed != PEANUTS_VRAM_STATUS_OK) (void)manager->forget(allocationId);
        } else {
            (void)manager->forget(allocationId);
        }
        delete resource;
    };

    GuestBuffer* raw = nullptr;
    try {
        raw = new GuestBuffer(candidate);
    } catch (const std::bad_alloc&) {
        destroyGuestBuffer(device_, candidate);
        (void)memoryManager_->forget(allocationId);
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

void GuestBufferCache::markUsed(const GuestBufferLease& lease, uint64_t submissionSerial) {
    if (!lease) return;
    std::lock_guard<std::mutex> lock(mutex_);
    for (auto& entry : live_) {
        if (entry.resource.get() != lease.get()) continue;
        entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
        (void)memoryManager_->touch(entry.memoryAllocationId, entry.lastUseSerial);
        (void)memoryManager_->setPinned(entry.memoryAllocationId, true);
    }
    for (auto& entry : retired_) {
        if (entry.resource.get() != lease.get()) continue;
        entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
        (void)memoryManager_->touch(entry.memoryAllocationId, entry.lastUseSerial);
        (void)memoryManager_->setPinned(entry.memoryAllocationId, true);
    }
}

void GuestBufferCache::markUsed(uint64_t allocationKey, VkBufferUsageFlags usage,
                                uint64_t submissionSerial) {
    std::lock_guard<std::mutex> lock(mutex_);
    auto update = [&](Entry& entry) {
        if (!entry.identity.legacy || entry.identity.legacyKey != allocationKey ||
            entry.usage != usage) return;
        entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
        (void)memoryManager_->touch(entry.memoryAllocationId, entry.lastUseSerial);
        (void)memoryManager_->setPinned(entry.memoryAllocationId, true);
    };
    for (auto& entry : live_) update(entry);
    for (auto& entry : retired_) update(entry);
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
        if (candidate.legacy != identity.legacy) return false;
        if (identity.legacy) return candidate.legacyKey == identity.legacyKey;
        return candidate.memoryHandle == identity.memoryHandle &&
               candidate.allocationGeneration == identity.allocationGeneration;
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
    syncMemoryPinsLocked();
    for (auto& entry : live_) (void)memoryManager_->setPinned(entry.memoryAllocationId, false);
    for (auto& entry : retired_) (void)memoryManager_->setPinned(entry.memoryAllocationId, false);
    live_.clear();
    retired_.clear();
    allocatedBytes_ = 0;
    return true;
}

uint64_t GuestBufferCache::hits() const { std::lock_guard<std::mutex> lock(mutex_); return hits_; }
uint64_t GuestBufferCache::misses() const { std::lock_guard<std::mutex> lock(mutex_); return misses_; }
size_t GuestBufferCache::liveCount() const { std::lock_guard<std::mutex> lock(mutex_); return live_.size(); }
size_t GuestBufferCache::retiredCount() const { std::lock_guard<std::mutex> lock(mutex_); return retired_.size(); }
uint64_t GuestBufferCache::allocatedBytes() const { std::lock_guard<std::mutex> lock(mutex_); return allocatedBytes_; }
uint64_t GuestBufferCache::maxBytes() const { return maxBytes_; }
}
