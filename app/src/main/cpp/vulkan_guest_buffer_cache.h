#pragma once
#include "vulkan_guest_buffer_bridge.h"
#include "guest_gpu_allocation_identity.h"
#include <cstdint>
#include <deque>
#include <mutex>
#include <memory>
#include <string>
#include <atomic>

namespace peanuts::vulkan {

using GuestBufferLease = std::shared_ptr<const GuestBuffer>;

// Device-scoped cache for immutable snapshots of guest allocations.
// The caller supplies an exact guest allocation/range identity and a monotonically
// increasing content revision. A revision must change whenever guest bytes change.
class GuestBufferCache {
public:
    GuestBufferCache(VkPhysicalDevice physicalDevice, VkDevice device, uint64_t maxBytes = 64ULL * 1024ULL * 1024ULL);
    ~GuestBufferCache();

    GuestBufferCache(const GuestBufferCache&) = delete;
    GuestBufferCache& operator=(const GuestBufferCache&) = delete;

    bool acquire(const peanuts::gpu::GuestGpuAllocationIdentity& identity,
                 uint64_t revision, const uint8_t* bytes, VkDeviceSize size,
                 VkBufferUsageFlags usage, GuestBuffer*& output,
                 bool& cacheHit, std::string& error);
    bool acquireLease(const peanuts::gpu::GuestGpuAllocationIdentity& identity,
                      uint64_t revision, const uint8_t* bytes, VkDeviceSize size,
                      VkBufferUsageFlags usage, GuestBufferLease& output,
                      bool& cacheHit, std::string& error);

    // Compatibility overloads for synthetic cache tests/probes. Production
    // guest draw ingestion must use the exact allocation-identity overloads.
    // These remain intentionally callable so -Werror builds can exercise them.
    bool acquire(uint64_t legacyKey, uint64_t revision, const uint8_t* bytes,
                 VkDeviceSize size, VkBufferUsageFlags usage, GuestBuffer*& output,
                 bool& cacheHit, std::string& error);
    bool acquireLease(uint64_t legacyKey, uint64_t revision, const uint8_t* bytes,
                      VkDeviceSize size, VkBufferUsageFlags usage,
                      GuestBufferLease& output, bool& cacheHit, std::string& error);
    // Associates a retained exact revision with submitted GPU work.
    void markUsed(const GuestBufferLease& lease, uint64_t submissionSerial);
    // Call after recording/submitting work that references this allocation.
    void markUsed(uint64_t allocationKey, VkBufferUsageFlags usage,
                  uint64_t submissionSerial);
    // Retire every cached revision belonging to one exact allocation generation.
    // External leases and submission serials still gate actual destruction.
    bool invalidateAllocation(
        const peanuts::gpu::GuestGpuAllocationIdentity& identity,
        size_t& invalidatedEntries, std::string& error);
    // Only destroy retired buffers whose last-use serial has completed.
    void collect(uint64_t completedSubmissionSerial);
    // Call only after device idle / all referencing work has completed.
    // Refuses to clear accounting while external leases still own resources.
    bool reset();

    uint64_t hits() const;
    uint64_t misses() const;
    size_t liveCount() const;
    size_t retiredCount() const;
    uint64_t allocatedBytes() const;
    uint64_t maxBytes() const;

private:
    struct DeviceLifetime {
        explicit DeviceLifetime(VkDevice value) : device(value) {}
        std::mutex mutex;
        VkDevice device = VK_NULL_HANDLE;
        bool alive = true;
    };
    struct Entry {
        peanuts::gpu::GuestGpuAllocationIdentity identity{};
        uint64_t revision = 0;
        VkBufferUsageFlags usage = 0;
        uint64_t lastUseSerial = 0;
        std::shared_ptr<GuestBuffer> resource;
    };
    VkPhysicalDevice physicalDevice_ = VK_NULL_HANDLE;
    VkDevice device_ = VK_NULL_HANDLE;
    std::shared_ptr<DeviceLifetime> deviceLifetime_;
    mutable std::mutex mutex_;
    std::deque<Entry> live_;
    std::deque<Entry> retired_;
    uint64_t hits_ = 0;
    uint64_t misses_ = 0;
    uint64_t maxBytes_ = 0;
    uint64_t allocatedBytes_ = 0;
};
}
