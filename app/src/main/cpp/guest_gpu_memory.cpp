#include "guest_gpu_memory.h"
#include <algorithm>
#include <limits>
#include <utility>

namespace peanuts::gpu {
namespace {
bool rangeEnd(uint64_t base, size_t size, uint64_t& end) {
    if (size == 0 || size > std::numeric_limits<uint64_t>::max() - base) return false;
    end = base + static_cast<uint64_t>(size);
    return base < kGuestGpuAddressLimit && end <= kGuestGpuAddressLimit;
}
}

MemoryReport GuestGpuMemory::map(uint64_t guestBase, const uint8_t* source, size_t size) {
    MemoryReport report;
    uint64_t end = 0;
    if (source == nullptr) { report.error = "nullGuestMemorySource"; return report; }
    if (!rangeEnd(guestBase, size, end)) { report.error = "invalidGuestGpuRange"; return report; }
    if (regions_.size() >= kMaxGuestGpuRegions) { report.error = "guestGpuRegionLimitExceeded"; return report; }

    for (const auto& region : regions_) {
        const uint64_t regionEnd = region.base + static_cast<uint64_t>(region.bytes.size());
        if (guestBase < regionEnd && region.base < end) {
            report.error = "overlappingGuestGpuRegion";
            return report;
        }
    }

    Region region;
    region.base = guestBase;
    region.bytes.assign(source, source + size);
    regions_.push_back(std::move(region));
    std::sort(regions_.begin(), regions_.end(),
              [](const Region& a, const Region& b) { return a.base < b.base; });
    report.ok = true;
    report.bytes = size;
    return report;
}

MemoryReport GuestGpuMemory::unmap(uint64_t guestBase) {
    MemoryReport report;
    const auto it = std::find_if(regions_.begin(), regions_.end(),
        [guestBase](const Region& region) { return region.base == guestBase; });
    if (it == regions_.end()) { report.error = "guestGpuRegionNotFound"; return report; }
    report.bytes = it->bytes.size();
    regions_.erase(it);
    report.ok = true;
    return report;
}

MemoryReport GuestGpuMemory::read(uint64_t guestAddress, uint8_t* destination, size_t size) const {
    MemoryReport report;
    uint64_t end = 0;
    if (destination == nullptr) { report.error = "nullGuestMemoryDestination"; return report; }
    if (!rangeEnd(guestAddress, size, end)) { report.error = "invalidGuestGpuReadRange"; return report; }

    for (const auto& region : regions_) {
        const uint64_t regionEnd = region.base + static_cast<uint64_t>(region.bytes.size());
        if (guestAddress >= region.base && end <= regionEnd) {
            const size_t offset = static_cast<size_t>(guestAddress - region.base);
            std::copy_n(region.bytes.data() + offset, size, destination);
            report.ok = true;
            report.bytes = size;
            return report;
        }
    }
    report.error = "guestGpuReadUnmappedOrCrossRegion";
    return report;
}

size_t GuestGpuMemory::mappedBytes() const {
    size_t total = 0;
    for (const auto& region : regions_) {
        if (region.bytes.size() > std::numeric_limits<size_t>::max() - total) {
            return std::numeric_limits<size_t>::max();
        }
        total += region.bytes.size();
    }
    return total;
}

void GuestGpuMemory::clear() {
    regions_.clear();
}
}
