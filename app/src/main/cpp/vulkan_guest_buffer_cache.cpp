#include "vulkan_guest_buffer_cache.h"
#include <algorithm>
#include <utility>
#include <new>

namespace peanuts::vulkan {
GuestBufferCache::GuestBufferCache(VkPhysicalDevice physicalDevice, VkDevice device, uint64_t maxBytes)
    : physicalDevice_(physicalDevice), device_(device),
      deviceLifetime_(std::make_shared<DeviceLifetime>(device)), maxBytes_(maxBytes) {}

GuestBufferCache::~GuestBufferCache() {
    // Invalidate the device token only after dropping cache-owned references.
    // A lease that outlives the cache then skips Vulkan calls; VkDevice teardown
    // reclaims its remaining child objects without dereferencing a dead handle.
    reset();
    std::lock_guard<std::mutex> lock(deviceLifetime_->mutex);
    deviceLifetime_->alive = false;
    deviceLifetime_->device = VK_NULL_HANDLE;
}

bool GuestBufferCache::acquire(const peanuts::gpu::GuestGpuAllocationIdentity& identity,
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
        output = it->resource.get();
        return true;
    }

    if (size > maxBytes_ || allocatedBytes_ > maxBytes_ - size) {
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }

    GuestBuffer candidate{};
    if (!uploadGuestBuffer(physicalDevice_, device_, bytes, size, usage, candidate, error))
        return false;
    // Vulkan may pad the backing allocation beyond the guest-visible buffer
    // size. Enforce the cache budget against the real VkDeviceMemory footprint.
    if (candidate.allocationSize == 0) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheInvalidAllocationSize";
        return false;
    }
    if (candidate.allocationSize > maxBytes_ ||
        allocatedBytes_ > maxBytes_ - candidate.allocationSize) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }

    const auto deleter = [lifetime = deviceLifetime_](GuestBuffer* resource) {
        if (!resource) return;
        {
            std::lock_guard<std::mutex> lock(lifetime->mutex);
            if (lifetime->alive && lifetime->device != VK_NULL_HANDLE)
                destroyGuestBuffer(lifetime->device, *resource);
        }
        delete resource;
    };
    GuestBuffer* raw = nullptr;
    try {
        raw = new GuestBuffer(candidate);
    } catch (const std::bad_alloc&) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheHostAllocationFailed";
        return false;
    }
    std::shared_ptr<GuestBuffer> owned;
    try {
        owned = std::shared_ptr<GuestBuffer>(raw, deleter);
    } catch (const std::bad_alloc&) {
        // shared_ptr invokes the supplied deleter if control-block allocation
        // fails, releasing both the host wrapper and its Vulkan objects.
        error = "guestBufferCacheLeaseControlAllocationFailed";
        return false;
    }

    Entry replacement{};
    replacement.identity = identity;
    replacement.revision = revision;
    replacement.usage = usage;
    replacement.resource = std::move(owned);
    try {
        if (it != live_.end()) {
            // Copy the old entry into retirement first. If deque allocation
            // fails, the live entry remains untouched.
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

bool GuestBufferCache::acquireLease(const peanuts::gpu::GuestGpuAllocationIdentity& identity,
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
        return true;
    }
    if (size > maxBytes_ || allocatedBytes_ > maxBytes_ - size) {
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }
    GuestBuffer candidate{};
    if (!uploadGuestBuffer(physicalDevice_, device_, bytes, size, usage, candidate, error))
        return false;
    // The lease API is the production guest-draw path. Charge and enforce
    // capacity against Vulkan's actual VkDeviceMemory footprint, not only the
    // guest-visible VkBuffer size; alignment padding can otherwise exceed the
    // cache budget after upload.
    if (candidate.allocationSize == 0) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheInvalidAllocationSize";
        return false;
    }
    if (candidate.allocationSize > maxBytes_ ||
        allocatedBytes_ > maxBytes_ - candidate.allocationSize) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheCapacityExceeded";
        return false;
    }

    const auto deleter = [lifetime = deviceLifetime_](GuestBuffer* resource) {
        if (!resource) return;
        {
            std::lock_guard<std::mutex> lock(lifetime->mutex);
            if (lifetime->alive && lifetime->device != VK_NULL_HANDLE)
                destroyGuestBuffer(lifetime->device, *resource);
        }
        delete resource;
    };
    GuestBuffer* raw = nullptr;
    try {
        raw = new GuestBuffer(candidate);
    } catch (const std::bad_alloc&) {
        destroyGuestBuffer(device_, candidate);
        error = "guestBufferCacheHostAllocationFailed";
        return false;
    }
    std::shared_ptr<GuestBuffer> owned;
    try {
        owned = std::shared_ptr<GuestBuffer>(raw, deleter);
    } catch (const std::bad_alloc&) {
        // shared_ptr invokes the supplied deleter if control-block allocation
        // fails, releasing both the host wrapper and its Vulkan objects.
        error = "guestBufferCacheLeaseControlAllocationFailed";
        return false;
    }

    Entry replacement{};
    replacement.identity = identity;
    replacement.revision = revision;
    replacement.usage = usage;
    replacement.resource = std::move(owned);
    try {
        if (it != live_.end()) {
            // Copy the old entry into retirement first. If deque allocation
            // fails, the live entry remains untouched.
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
    // Preserve the legacy API's validation contract for synthetic probes.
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
    // Keep lease and raw-pointer compatibility overloads behaviorally aligned.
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
    for (auto& entry : live_) if (entry.resource.get() == lease.get())
        entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
    for (auto& entry : retired_) if (entry.resource.get() == lease.get())
        entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
}

void GuestBufferCache::markUsed(uint64_t allocationKey, VkBufferUsageFlags usage,
                                uint64_t submissionSerial) {
    std::lock_guard<std::mutex> lock(mutex_);
    for (auto& entry : live_) {
        if (entry.identity.legacy && entry.identity.legacyKey == allocationKey && entry.usage == usage)
            entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
    }
    for (auto& entry : retired_) {
        if (entry.identity.legacy && entry.identity.legacyKey == allocationKey && entry.usage == usage)
            entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
    }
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
        if (identity.legacy)
            return candidate.legacyKey == identity.legacyKey;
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
        // Retire before removing the live entry. If allocation fails, no
        // reference or accounting is lost; callers can retry remaining entries.
        try {
            retired_.push_back(*it);
        } catch (const std::bad_alloc&) {
            error = "guestBufferCacheRetirementAllocationFailed";
            return false;
        }
        it = live_.erase(it);
        ++invalidatedEntries;
    }
    return true;
}

void GuestBufferCache::collect(uint64_t completedSubmissionSerial) {
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = retired_.begin();
    while (it != retired_.end()) {
        if (it->lastUseSerial <= completedSubmissionSerial && it->resource.use_count() == 1) {
            allocatedBytes_ -= it->resource->allocationSize;
            it = retired_.erase(it);
        } else {
            ++it;
        }
    }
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
