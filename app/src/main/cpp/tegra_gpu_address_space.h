#pragma once
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>
#include <shared_mutex>

namespace peanuts::gpu {

// Metadata-level model of Switch nvhost-as-gpu address-space operations.
// Page sizes and VA regions must be supplied by the caller from guest evidence;
// this class does not encode Tegra page-table formats or PTE permission bits.
class TegraGpuAddressSpace {
public:
    struct VaRegion {
        uint64_t base = 0;
        uint32_t pageSize = 0;
        uint64_t pageCount = 0;
    };
    struct ResolvedMapping {
        uint32_t memoryHandle = 0;
        uint64_t bufferOffset = 0;
        uint64_t contiguousBytes = 0;
        uint64_t allocationGeneration = 0;
        // Exact GPU VA used to resolve this range. External title readers use
        // it to revalidate the mapping rather than trusting stale metadata.
        uint64_t sourceGpuVa = 0;
    };

    bool addVaRegion(uint64_t base, uint32_t pageSize, uint64_t pageCount);
    // Registers a real backing allocation. A non-zero allocation generation is
    // mandatory so stale numeric handles cannot alias newly allocated storage.
    bool registerMemory(uint32_t handle, uint64_t allocationSize,
                        uint64_t allocationGeneration);
    // Explicit metadata-only registration for tests/models without backing bytes.
    // Such mappings must not be consumed by generation-qualified backing reads.
    bool registerMetadataMemory(uint32_t handle, uint64_t allocationSize);
    bool unregisterMemory(uint32_t handle);

    // Models ALLOC_SPACE using page count/page size supplied by the guest.
    bool allocateSpace(uint64_t pages, uint32_t pageSize, uint64_t alignment,
                       uint64_t& gpuVa);
    bool freeSpace(uint64_t gpuVa, uint64_t pages, uint32_t pageSize);

    // Fixed-offset subset of MAP_BUFFER_EX. Auto-placement, compression kinds,
    // cache policy and physical page-table construction remain unsupported.
    bool mapBufferAt(uint32_t memoryHandle, uint64_t bufferOffset,
                     uint64_t mappingSize, uint64_t gpuVa);
    bool unmapBuffer(uint64_t gpuVa);

    bool resolve(uint64_t gpuVa, uint64_t size, ResolvedMapping& result) const;
    size_t reservationCount() const;
    size_t mappingCount() const;
    std::string error() const;
    void clear();

private:
    struct Reservation {
        uint64_t base = 0;
        uint64_t size = 0;
        uint32_t pageSize = 0;
    };
    struct MemoryObject {
        uint32_t handle = 0;
        uint64_t size = 0;
        uint64_t allocationGeneration = 0;
    };
    struct Mapping {
        uint64_t gpuVa = 0;
        uint64_t size = 0;
        uint32_t memoryHandle = 0;
        uint64_t bufferOffset = 0;
        uint64_t allocationGeneration = 0;
    };

    static bool checkedEnd(uint64_t base, uint64_t size, uint64_t& end);
    const VaRegion* findRegion(uint64_t base, uint64_t size) const;
    const Reservation* findReservation(uint64_t base, uint64_t size) const;
    const MemoryObject* findMemory(uint32_t handle) const;
    bool registerMemoryInternal(uint32_t handle, uint64_t allocationSize,
                                uint64_t allocationGeneration);

    std::vector<VaRegion> vaRegions_;
    std::vector<Reservation> reservations_;
    std::vector<MemoryObject> memoryObjects_;
    std::vector<Mapping> mappings_;
    mutable std::shared_mutex mutex_;
    std::string error_;
};

} // namespace peanuts::gpu
