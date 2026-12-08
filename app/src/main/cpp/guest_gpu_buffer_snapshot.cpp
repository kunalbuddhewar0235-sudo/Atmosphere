#include "guest_gpu_buffer_snapshot.h"
#include <utility>

namespace peanuts::gpu {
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
    candidate.identity.memoryHandle = mapping.memoryHandle;
    candidate.identity.allocationGeneration = candidate.allocationGeneration;
    candidate.identity.allocationOffset = mapping.bufferOffset;
    candidate.identity.size = static_cast<uint64_t>(size);
    if (!candidate.identity.valid()) {
        error = "guestGpuSnapshotInvalidAllocationIdentity";
        return false;
    }
    output = std::move(candidate);
    return true;
}

} // namespace peanuts::gpu
