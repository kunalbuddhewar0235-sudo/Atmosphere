#include "guest_gpu_buffer_snapshot.h"
#include <utility>

namespace peanuts::gpu {
namespace {
uint64_t hashByte(uint64_t hash, uint8_t value) {
    hash ^= value;
    return hash * 1099511628211ull;
}
uint64_t makeCacheKey(uint32_t handle, uint64_t generation,
                      uint64_t offset, uint64_t size) {
    uint64_t hash = 1469598103934665603ull;
    for (unsigned i = 0; i < 4; ++i)
        hash = hashByte(hash, static_cast<uint8_t>(handle >> (i * 8u)));
    for (unsigned i = 0; i < 8; ++i)
        hash = hashByte(hash, static_cast<uint8_t>(generation >> (i * 8u)));
    for (unsigned i = 0; i < 8; ++i)
        hash = hashByte(hash, static_cast<uint8_t>(offset >> (i * 8u)));
    for (unsigned i = 0; i < 8; ++i)
        hash = hashByte(hash, static_cast<uint8_t>(size >> (i * 8u)));
    return hash == 0 ? 1 : hash;
}
}

bool snapshotMappedGuestBuffer(
    const TegraGpuAddressSpace& addressSpace,
    const TegraGpuBufferValidation& validation,
    uint64_t guestGpuVa,
    size_t size,
    GuestGpuBufferSnapshot& output,
    std::string& error) {
    error.clear();
    if (size == 0) {
        error = "emptyGuestGpuSnapshot";
        return false;
    }
    TegraGpuAddressSpace::ResolvedMapping mapping{};
    if (!addressSpace.resolve(guestGpuVa, static_cast<uint64_t>(size), mapping)) {
        error = "guestGpuSnapshotUnmappedOrCrossMapping";
        return false;
    }
    GuestGpuBufferSnapshot candidate{};
    candidate.memoryHandle = mapping.memoryHandle;
    candidate.allocationOffset = mapping.bufferOffset;
    candidate.guestGpuVa = guestGpuVa;
    candidate.bytes.resize(size);
    if (!validation.readResolvedMapping(mapping, candidate.bytes.data(), size,
                                        &candidate.allocationGeneration,
                                        &candidate.contentRevision)) {
        candidate.bytes.clear();
        error = "guestGpuSnapshotReadFailed:" + validation.error();
        return false;
    }
    candidate.cacheKey = makeCacheKey(mapping.memoryHandle,
                                      candidate.allocationGeneration,
                                      mapping.bufferOffset,
                                      static_cast<uint64_t>(size));
    output = std::move(candidate);
    return true;
}

} // namespace peanuts::gpu
