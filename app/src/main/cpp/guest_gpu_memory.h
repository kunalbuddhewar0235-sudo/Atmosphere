#pragma once
#include <cstddef>
#include <cstdint>
#include <shared_mutex>
#include <algorithm>
#include <string>
#include <vector>
namespace peanuts::gpu {
constexpr uint64_t kGuestGpuAddressLimit = (uint64_t{1} << 40u);
constexpr size_t kMaxGuestGpuRegions = 256;
constexpr uint64_t kDefaultMaxGuestGpuMemoryBytes = 512ULL * 1024ULL * 1024ULL;
struct MemoryReport {
    bool ok = false;
    std::string error;
    size_t bytes = 0;
    // Monotonic identity for a particular lifetime of a handle-backed allocation.
    uint64_t generation = 0;
    // Monotonic content revision within that allocation lifetime.
    uint64_t contentRevision = 0;
};
class GuestGpuMemory {
private:
    struct Allocation {
        uint32_t handle = 0;
        uint64_t generation = 0;
        uint64_t contentRevision = 1;
        std::vector<uint8_t> bytes;
    };
public:
    // Pins an allocation's storage and contents for the lifetime of this
    // lease. The shared memory lock prevents unmap/clear/write until released.
    class AllocationReadLease {
    public:
        AllocationReadLease() = default;
        AllocationReadLease(const AllocationReadLease&) = delete;
        AllocationReadLease& operator=(const AllocationReadLease&) = delete;
        AllocationReadLease(AllocationReadLease&&) noexcept = default;
        AllocationReadLease& operator=(AllocationReadLease&&) noexcept = default;
        explicit operator bool() const { return allocation_ != nullptr && lock_.owns_lock(); }
        MemoryReport read(uint64_t offset, uint8_t* destination, size_t size) const;
        uint32_t handle() const;
        uint64_t generation() const;
        uint64_t contentRevision() const;
    private:
        friend class GuestGpuMemory;
        std::shared_lock<std::shared_mutex> lock_;
        const Allocation* allocation_ = nullptr;
    };
    explicit GuestGpuMemory(uint64_t maxBytes = kDefaultMaxGuestGpuMemoryBytes)
        : maxBytes_(maxBytes) {}
    MemoryReport map(uint64_t guestBase, const uint8_t* source, size_t size);
    // Backing-store API for allocation handles returned by the GPU address-space
    // model. GPU virtual addresses are resolved separately before using this.
    MemoryReport mapAllocation(uint32_t handle, const uint8_t* source, size_t size);
    MemoryReport unmapAllocation(uint32_t handle);
    MemoryReport writeAllocation(uint32_t handle, uint64_t offset,
                                 const uint8_t* source, size_t size);
    MemoryReport readAllocation(uint32_t handle, uint64_t offset,
                                uint8_t* destination, size_t size) const;
    bool acquireAllocationReadLease(uint32_t handle, uint64_t expectedGeneration,
                                    AllocationReadLease& output,
                                    std::string& error) const;
    MemoryReport unmap(uint64_t guestBase);
    MemoryReport read(uint64_t guestAddress, uint8_t* destination, size_t size) const;
    MemoryReport write(uint64_t guestAddress, const uint8_t* source, size_t size);
    size_t regionCount() const;
    size_t mappedBytes() const;
    uint64_t maxBytes() const { return maxBytes_; }
    void clear();
private:
    struct Region { uint64_t base = 0; std::vector<uint8_t> bytes; };
    mutable std::shared_mutex mutex_;
    std::vector<Region> regions_;
    std::vector<Allocation> allocations_;
    uint64_t nextAllocationGeneration_ = 1;
    uint64_t maxBytes_ = kDefaultMaxGuestGpuMemoryBytes;
    uint64_t mappedBytesLocked() const;
};
}
