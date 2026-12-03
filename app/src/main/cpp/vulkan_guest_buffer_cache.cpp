#include "vulkan_guest_buffer_cache.h"
#include <algorithm>
#include <utility>

namespace peanuts::vulkan {
GuestBufferCache::GuestBufferCache(VkPhysicalDevice physicalDevice, VkDevice device)
    : physicalDevice_(physicalDevice), device_(device) {}

GuestBufferCache::~GuestBufferCache() {
    // The owner must ensure the VkDevice is idle before destroying the cache.
    reset();
}

bool GuestBufferCache::acquire(uint64_t allocationKey, uint64_t revision,
                               const uint8_t* bytes, VkDeviceSize size,
                               VkBufferUsageFlags usage, GuestBuffer*& output,
                               bool& cacheHit, std::string& error) {
    output = nullptr;
    cacheHit = false;
    error.clear();
    if (allocationKey == 0 || revision == 0 || bytes == nullptr || size == 0 || usage == 0) {
        error = "invalidGuestBufferCacheKeyOrUpload";
        return false;
    }
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = std::find_if(live_.begin(), live_.end(), [&](const Entry& entry) {
        return entry.key == allocationKey && entry.usage == usage;
    });
    if (it != live_.end() && it->revision == revision && it->resource.size == size) {
        ++hits_;
        cacheHit = true;
        output = &it->resource;
        return true;
    }

    GuestBuffer candidate{};
    if (!uploadGuestBuffer(physicalDevice_, device_, bytes, size, usage, candidate, error))
        return false;

    Entry replacement{};
    replacement.key = allocationKey;
    replacement.revision = revision;
    replacement.usage = usage;
    replacement.resource = candidate;
    if (it != live_.end()) {
        retired_.push_back(std::move(*it));
        *it = std::move(replacement);
    } else {
        live_.push_back(std::move(replacement));
    }
    ++misses_;
    auto current = std::find_if(live_.begin(), live_.end(), [&](const Entry& entry) {
        return entry.key == allocationKey && entry.usage == usage;
    });
    output = current == live_.end() ? nullptr : &current->resource;
    return output != nullptr;
}

void GuestBufferCache::markUsed(uint64_t allocationKey, VkBufferUsageFlags usage,
                                uint64_t submissionSerial) {
    std::lock_guard<std::mutex> lock(mutex_);
    for (auto& entry : live_) {
        if (entry.key == allocationKey && entry.usage == usage)
            entry.lastUseSerial = std::max(entry.lastUseSerial, submissionSerial);
    }
}
void GuestBufferCache::collect(uint64_t completedSubmissionSerial) {
    std::lock_guard<std::mutex> lock(mutex_);
    auto it = retired_.begin();
    while (it != retired_.end()) {
        if (it->lastUseSerial <= completedSubmissionSerial) {
            destroyGuestBuffer(device_, it->resource);
            it = retired_.erase(it);
        } else {
            ++it;
        }
    }
}
void GuestBufferCache::reset() {
    std::lock_guard<std::mutex> lock(mutex_);
    for (auto& entry : live_) destroyGuestBuffer(device_, entry.resource);
    for (auto& entry : retired_) destroyGuestBuffer(device_, entry.resource);
    live_.clear();
    retired_.clear();
}
uint64_t GuestBufferCache::hits() const { std::lock_guard<std::mutex> lock(mutex_); return hits_; }
uint64_t GuestBufferCache::misses() const { std::lock_guard<std::mutex> lock(mutex_); return misses_; }
size_t GuestBufferCache::liveCount() const { std::lock_guard<std::mutex> lock(mutex_); return live_.size(); }
size_t GuestBufferCache::retiredCount() const { std::lock_guard<std::mutex> lock(mutex_); return retired_.size(); }
}
