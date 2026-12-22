#pragma once
#include <cstdint>

namespace peanuts::gpu {

// Exact identity of a contiguous range within one handle-backed allocation.
// processNamespace is zero for the legacy synthetic C++ fixture and is the
// monotonic authenticated-title session handle for production title resources.
// Unlike a hash, equality compares every field and cannot alias on collision.
struct GuestGpuAllocationIdentity {
    uint32_t memoryHandle = 0;
    uint64_t allocationGeneration = 0;
    uint64_t allocationOffset = 0;
    uint64_t size = 0;
    uint64_t processNamespace = 0;

    // Compatibility namespace for synthetic tests/probes that have not yet
    // been migrated to guest allocation identities. Production title-backed
    // snapshots also set processNamespace to the opaque title-session handle.
    bool legacy = false;
    uint64_t legacyKey = 0;

    bool valid() const {
        return size != 0 && (legacy ? legacyKey != 0
                                    : memoryHandle != 0 && allocationGeneration != 0);
    }

    // True when two ranges belong to the same underlying allocation, even if
    // the requested subrange sizes/offsets differ. Title sessions are distinct
    // allocation namespaces because numeric handles/generations may be reused.
    bool sameAllocation(const GuestGpuAllocationIdentity& other) const {
        if (legacy != other.legacy) return false;
        if (legacy) return legacyKey == other.legacyKey;
        return memoryHandle == other.memoryHandle &&
               allocationGeneration == other.allocationGeneration &&
               processNamespace == other.processNamespace;
    }

    bool operator==(const GuestGpuAllocationIdentity& other) const {
        if (legacy != other.legacy) return false;
        if (legacy) return legacyKey == other.legacyKey && size == other.size;
        return memoryHandle == other.memoryHandle &&
               allocationGeneration == other.allocationGeneration &&
               allocationOffset == other.allocationOffset &&
               size == other.size &&
               processNamespace == other.processNamespace;
    }
    bool operator!=(const GuestGpuAllocationIdentity& other) const {
        return !(*this == other);
    }
};

} // namespace peanuts::gpu
