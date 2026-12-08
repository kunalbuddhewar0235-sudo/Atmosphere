#pragma once
#include "guest_gpu_allocation_identity.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::gpu {

// A bounded immutable CPU snapshot of one contiguous guest GPU VA mapping.
// This resolves metadata mappings only; it does not emulate Tegra page tables.
struct GuestGpuBufferSnapshot {
    GuestGpuAllocationIdentity identity{};
    uint32_t memoryHandle = 0;
    uint64_t allocationGeneration = 0;
    uint64_t contentRevision = 0;
    uint64_t allocationOffset = 0;
    uint64_t guestGpuVa = 0;
    std::vector<uint8_t> bytes;
};

bool snapshotMappedGuestBuffer(
    const TegraGpuAddressSpace& addressSpace,
    const TegraGpuBufferValidation& validation,
    uint64_t guestGpuVa,
    size_t size,
    GuestGpuBufferSnapshot& output,
    std::string& error);

} // namespace peanuts::gpu
