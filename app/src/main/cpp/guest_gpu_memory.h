#pragma once
#include <cstddef>
#include <cstdint>
#include <algorithm>
#include <memory>
#include <shared_mutex>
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
    uint64_t generation = 0;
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
    struct Region {
        uint64_t base = 0;
        std::vector<uint8_t> bytes;
    };
    struct State {
        explicit State(uint64_t budget) : maxBytes(budget) {}
        mutable std::shared_mutex mutex;
        std::vector<Region> regions;
        std::vector<Allocation> allocations;
        uint64_t nextAllocationGeneration = 1;
        uint64_t maxBytes = kDefaultMaxGuestGpuMemoryBytes;
    };

public:
    // A lease owns the backing state as well as its shared lock. Therefore
    // allocation bytes and the mutex remain alive even if the GuestGpuMemory
    // wrapper is destroyed before the lease is released.
    class AllocationReadLease {
    public:
        AllocationReadLease() = default;
        AllocationReadLease(const AllocationReadLease&) = delete;
        AllocationReadLease& operator=(const AllocationReadLease&) = delete;
        AllocationReadLease(AllocationReadLease&& other) noexcept;
        AllocationReadLease& operator=(AllocationReadLease&& other) noexcept;
        ~AllocationReadLease() = default;

        explicit operator bool() const {
            return state_ != nullptr && allocation_ != nullptr && lock_.owns_lock();
        }
        MemoryReport read(uint64_t offset, uint8_t* destination, size_t size) const;
        uint32_t handle() const;
        uint64_t generation() const;
        uint64_t contentRevision() const;

    private:
        friend class GuestGpuMemory;
        // Member order is intentional: lock_ is destroyed before state_.
        std::shared_ptr<State> state_;
        std::shared_lock<std::shared_mutex> lock_;
        const Allocation* allocation_ = nullptr;
    };

    explicit GuestGpuMemory(uint64_t maxBytes = kDefaultMaxGuestGpuMemoryBytes)
        : state_(std::make_shared<State>(maxBytes)) {}
    GuestGpuMemory(const GuestGpuMemory&) = delete;
    GuestGpuMemory& operator=(const GuestGpuMemory&) = delete;
    GuestGpuMemory(GuestGpuMemory&&) = delete;
    GuestGpuMemory& operator=(GuestGpuMemory&&) = delete;

    MemoryReport map(uint64_t guestBase, const uint8_t* source, size_t size);
    MemoryReport mapAllocation(uint32_t handle, const uint8_t* source, size_t size);
    MemoryReport unmapAllocation(uint32_t handle,
                                 uint64_t expectedGeneration = 0);
    MemoryReport writeAllocation(uint32_t handle, uint64_t offset,
                                 const uint8_t* source, size_t size,
                                 uint64_t expectedGeneration = 0);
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
    uint64_t maxBytes() const { return state_->maxBytes; }
    void clear();

private:
    std::shared_ptr<State> state_;
    uint64_t mappedBytesLocked() const;
};
}
