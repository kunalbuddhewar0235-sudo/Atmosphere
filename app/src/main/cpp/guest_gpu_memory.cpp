#include "guest_gpu_memory.h"
#include <algorithm>
#include <cstring>
#include <limits>
#include <new>
#include <utility>

namespace peanuts::gpu {

GuestGpuMemory::GuestGpuMemory(size_t maxTotalBytes, size_t maxRegionBytes)
    : maxTotalBytes_(maxTotalBytes), maxRegionBytes_(maxRegionBytes) {}

bool GuestGpuMemory::permits(MemoryAccess actual, MemoryAccess requested) {
    const auto a = static_cast<uint8_t>(actual);
    const auto r = static_cast<uint8_t>(requested);
    return (a & r) == r;
}

bool GuestGpuMemory::validRange(uint64_t address, size_t size) const {
    return size != 0 && static_cast<uint64_t>(size) <= std::numeric_limits<uint64_t>::max() &&
           address <= std::numeric_limits<uint64_t>::max() - static_cast<uint64_t>(size);
}

const GuestGpuMemory::Region* GuestGpuMemory::find(uint64_t address, size_t size) const {
    if (!validRange(address, size)) return nullptr;
    for (const auto& region : regions_) {
        const uint64_t regionSize = static_cast<uint64_t>(region.bytes.size());
        if (address < region.base) continue;
        const uint64_t offset = address - region.base;
        if (offset <= regionSize && size <= regionSize - static_cast<size_t>(offset))
            return &region;
    }
    return nullptr;
}

GuestGpuMemory::Region* GuestGpuMemory::find(uint64_t address, size_t size) {
    return const_cast<Region*>(static_cast<const GuestGpuMemory*>(this)->find(address, size));
}

bool GuestGpuMemory::map(uint64_t guestBase, size_t size, MemoryAccess access) {
    error_.clear();
    if (!validRange(guestBase, size)) { error_ = "invalidGuestAddressRange"; return false; }
    if (size > maxRegionBytes_) { error_ = "regionSizeLimitExceeded"; return false; }
    if (size > maxTotalBytes_ - std::min(allocatedBytes_, maxTotalBytes_)) {
        error_ = "memoryCapacityExceeded"; return false;
    }
    const uint64_t end = guestBase + static_cast<uint64_t>(size);
    for (const auto& region : regions_) {
        const uint64_t otherEnd = region.base + static_cast<uint64_t>(region.bytes.size());
        if (guestBase < otherEnd && region.base < end) {
            error_ = "guestAddressOverlap"; return false;
        }
    }
    try {
        Region region{guestBase, std::vector<uint8_t>(size, 0), access};
        regions_.push_back(std::move(region));
    } catch (const std::bad_alloc&) {
        error_ = "hostAllocationFailed"; return false;
    }
    allocatedBytes_ += size;
    std::sort(regions_.begin(), regions_.end(),
              [](const Region& a, const Region& b) { return a.base < b.base; });
    return true;
}

bool GuestGpuMemory::unmap(uint64_t guestBase) {
    error_.clear();
    const auto it = std::find_if(regions_.begin(), regions_.end(),
        [guestBase](const Region& r) { return r.base == guestBase; });
    if (it == regions_.end()) { error_ = "mappingNotFound"; return false; }
    allocatedBytes_ -= it->bytes.size();
    regions_.erase(it);
    return true;
}

bool GuestGpuMemory::contains(uint64_t address, size_t size, MemoryAccess access) const {
    const Region* region = find(address, size);
    return region != nullptr && permits(region->access, access);
}

bool GuestGpuMemory::read(uint64_t address, void* destination, size_t size) const {
    if (destination == nullptr || size == 0) return false;
    const Region* region = find(address, size);
    if (region == nullptr || !permits(region->access, MemoryAccess::Read)) return false;
    const size_t offset = static_cast<size_t>(address - region->base);
    std::memcpy(destination, region->bytes.data() + offset, size);
    return true;
}

bool GuestGpuMemory::write(uint64_t address, const void* source, size_t size) {
    error_.clear();
    if (source == nullptr || size == 0) { error_ = "invalidMemoryCopy"; return false; }
    Region* region = find(address, size);
    if (region == nullptr) { error_ = "unmappedGuestAddress"; return false; }
    if (!permits(region->access, MemoryAccess::Write)) { error_ = "guestMemoryWriteDenied"; return false; }
    const size_t offset = static_cast<size_t>(address - region->base);
    std::memcpy(region->bytes.data() + offset, source, size);
    return true;
}

void GuestGpuMemory::clear() {
    regions_.clear();
    allocatedBytes_ = 0;
    error_.clear();
}

} // namespace peanuts::gpu
