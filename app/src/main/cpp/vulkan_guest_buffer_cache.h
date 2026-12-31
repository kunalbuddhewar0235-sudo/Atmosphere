#pragma once
#include "vulkan_guest_buffer_bridge.h"
#include "guest_gpu_allocation_identity.h"
#include "peanuts_vram_memory_manager.h"
#include <cstdint>
#include <deque>
#include <mutex>
#include <memory>
#include <string>
#include <atomic>
#include <map>
#include <vector>

namespace peanuts::vulkan {

using GuestBufferLease = std::shared_ptr<const GuestBuffer>;

// Device-scoped cache for immutable guest allocation ranges. Cache identity
// compares the exact allocation handle, generation, offset, size and (for
// authenticated title memory) the opaque title-session namespace. A revision
// must change whenever guest bytes change.
class GuestBufferCache {
public:
    GuestBufferCache(VkInstance instance, VkPhysicalDevice physicalDevice,
                     VkDevice device,
                     uint64_t maxBytes = kDefaultVramBudgetBytes,
                     SharedVramMemoryManager memoryManager = {});
    GuestBufferCache(VkPhysicalDevice physicalDevice, VkDevice device,
                     uint64_t maxBytes = kDefaultVramBudgetBytes,
                     SharedVramMemoryManager memoryManager = {});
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
    // Direct ingress from a persistent authenticated Rust title session.
    // Cache misses are allocated and populated by Rust without staging a
    // C++ byte-vector snapshot. Mapping identity is rechecked atomically by Rust.
    bool acquireTitleGpuVaLease(uint64_t sessionHandle, uint64_t guestGpuVa,
                                VkDeviceSize size, VkBufferUsageFlags usage,
                                GuestBufferLease& output, bool& cacheHit,
                                std::string& error);

    // Compatibility overloads for synthetic cache tests/probes. Production
    // guest draw ingestion must use the exact allocation-identity overloads.
    // These remain intentionally callable so -Werror builds can exercise them.
    bool acquire(uint64_t legacyKey, uint64_t revision, const uint8_t* bytes,
                 VkDeviceSize size, VkBufferUsageFlags usage, GuestBuffer*& output,
                 bool& cacheHit, std::string& error);
    bool acquireLease(uint64_t legacyKey, uint64_t revision, const uint8_t* bytes,
                      VkDeviceSize size, VkBufferUsageFlags usage,
                      GuestBufferLease& output, bool& cacheHit, std::string& error);
    // Associates retained Rust-owned buffer revisions with one renderer
    // submission. This batches all resource IDs into one Rust fence record.
    bool markSubmissionUsed(const std::vector<GuestBufferLease>& leases,
                            uint64_t submissionSerial, std::string& error);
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
    // Evict safe least-recently-used guest buffers until the requested target
    // is reached or every remaining allocation is pinned / in flight.
    bool trimToTarget(uint64_t targetBytes, size_t& evictedEntries,
                      uint64_t& freedBytes, std::string& error);
    // Called before adopting a non-cache Vulkan image or buffer allocation.
    bool ensureCapacityForExternalAllocation(uint64_t allocationBytes,
                                             std::string& error);
    // Atomically preflight and account an already-created external Vulkan
    // allocation under the same cache lock used by guest-buffer uploads.
    // The returned ID is pinned until the Vulkan owner destroys the resource
    // and forgets the allocation.
    bool reserveExternalAllocation(uint64_t allocationBytes,
                                   uint64_t& allocationId,
                                   std::string& error);
    SharedVramMemoryManager memoryManager() const { return memoryManager_; }
    bool rustMemoryEnabled() const;
    int32_t rustMemoryStatus() const;
    uint64_t rustSubmissionFailures() const;
    // Debug-only one-shot failure injection into the production Rust/Ash Vulkan allocator.
    bool injectRustAllocationFailureForTesting(uint32_t failpoint, std::string& error);
    // Runs actual VkBuffer allocation, fragmentation, readback and pool reclamation
    // against the Vulkan device borrowed by this cache and its Rust memory context.
    bool runRustMemoryReclamationTest(std::string& reportJson, std::string& error);
    bool readCpuSnapshot(const GuestBuffer& buffer, uint64_t offset,
                         std::vector<uint8_t>& output, std::string& error) const;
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
        void* rustMemoryContext = nullptr;
        // Physical Vulkan pool-block slack is reserved by Rust but has no
        // per-buffer C++ allocation token; include it in the shared VRAM cap.
        uint64_t rustMemoryPoolReserveBytes = 0;
        int32_t rustMemoryStatus = -1;
        uint64_t rustReleaseFailures = 0;
        uint64_t rustSubmissionFailures = 0;
        std::vector<std::pair<PeanutsRustGpuAllocation, uint64_t>> orphanedRustAllocations;
        bool alive = true;
    };
    struct Entry {
        peanuts::gpu::GuestGpuAllocationIdentity identity{};
        uint64_t revision = 0;
        VkBufferUsageFlags usage = 0;
        uint64_t lastUseSerial = 0;
        uint64_t memoryAllocationId = 0;
        bool rawPointerExposed = false;
        std::shared_ptr<GuestBuffer> resource;
    };
    VkInstance instance_ = VK_NULL_HANDLE;
    VkPhysicalDevice physicalDevice_ = VK_NULL_HANDLE;
    VkDevice device_ = VK_NULL_HANDLE;
    std::shared_ptr<DeviceLifetime> deviceLifetime_;
    mutable std::mutex mutex_;
    SharedVramMemoryManager memoryManager_;
    std::shared_ptr<std::atomic<uint64_t>> completedSerialState_;
    uint64_t completedSubmissionSerial_ = 0;
    std::deque<Entry> live_;
    std::deque<Entry> retired_;
    uint64_t hits_ = 0;
    uint64_t misses_ = 0;
    uint64_t maxBytes_ = 0;
    uint64_t allocatedBytes_ = 0;
    uint64_t nextRustSubmissionSerial_ = 1;
    std::multimap<uint64_t, uint64_t> rustSubmissionSerials_;

    static bool preflightUploadAllocation(void* context, uint64_t allocationBytes,
                                          std::string& error);
    bool ensureRustMemoryContextLocked();
    void syncMemoryPinsLocked();
    void pinEntryForSubmissionLocked(Entry& entry, uint64_t submissionSerial) noexcept;
    bool makeRoomLocked(uint64_t additionalBytes, std::string& error);
    bool acquireLeaseInternal(
        const peanuts::gpu::GuestGpuAllocationIdentity& identity,
        uint64_t revision, const uint8_t* bytes, VkDeviceSize size,
        VkBufferUsageFlags usage, GuestBufferLease& output, bool& cacheHit,
        std::string& error, uint64_t titleSessionHandle, uint64_t titleGuestGpuVa,
        const PeanutsTitleGuestGpuBufferIdentity* titleIdentity);
    bool allocateCandidateLocked(const uint8_t* bytes, VkDeviceSize size,
                                 VkBufferUsageFlags usage, GuestBuffer& output,
                                 std::string& error, uint64_t titleSessionHandle = 0,
                                 uint64_t titleGuestGpuVa = 0,
                                 const PeanutsTitleGuestGpuBufferIdentity* titleIdentity = nullptr,
                                 uint64_t* outputContentRevision = nullptr);
    void destroyCandidateLocked(GuestBuffer& buffer, uint64_t accountingId = 0) noexcept;
    void retryOrphanedRustAllocationsLocked();
    bool evictPlannedEntriesLocked(const std::vector<uint64_t>& allocationIds,
                                   size_t& evictedEntries, uint64_t& freedBytes,
                                   std::string& error);
};
}
