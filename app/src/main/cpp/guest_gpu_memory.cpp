#include "guest_gpu_memory.h"
#include <algorithm>
#include <limits>
#include <mutex>
#include <shared_mutex>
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
    MemoryReport report; uint64_t end = 0;
    if (source == nullptr) { report.error = "nullGuestMemorySource"; return report; }
    if (!rangeEnd(guestBase, size, end)) { report.error = "invalidGuestGpuRange"; return report; }
    std::unique_lock<std::shared_mutex> lock(mutex_);
    const uint64_t usedBytes = mappedBytesLocked();
    if (size > maxBytes_ || usedBytes > maxBytes_ - size) {
        report.error = "guestGpuMemoryBudgetExceeded"; return report;
    }
    if (regions_.size() >= kMaxGuestGpuRegions) { report.error = "guestGpuRegionLimitExceeded"; return report; }
    for (const auto& region : regions_) {
        const uint64_t regionEnd = region.base + static_cast<uint64_t>(region.bytes.size());
        if (guestBase < regionEnd && region.base < end) { report.error = "overlappingGuestGpuRegion"; return report; }
    }
    Region region; region.base = guestBase; region.bytes.assign(source, source + size);
    regions_.push_back(std::move(region));
    std::sort(regions_.begin(), regions_.end(), [](const Region& a, const Region& b) { return a.base < b.base; });
    report.ok = true; report.bytes = size; return report;
}
MemoryReport GuestGpuMemory::mapAllocation(uint32_t handle, const uint8_t* source, size_t size) {
    MemoryReport report;
    if (handle == 0) { report.error = "invalidGuestGpuAllocationHandle"; return report; }
    if (source == nullptr) { report.error = "nullGuestMemorySource"; return report; }
    if (size == 0) { report.error = "invalidGuestGpuAllocationSize"; return report; }
    std::unique_lock<std::shared_mutex> lock(mutex_);
    const uint64_t usedBytes = mappedBytesLocked();
    if (size > maxBytes_ || usedBytes > maxBytes_ - size) {
        report.error = "guestGpuMemoryBudgetExceeded"; return report;
    }
    if (nextAllocationGeneration_ == 0) {
        report.error = "guestGpuAllocationGenerationExhausted"; return report;
    }
    if (std::any_of(allocations_.begin(), allocations_.end(),
        [handle](const Allocation& a) { return a.handle == handle; })) {
        report.error = "duplicateGuestGpuAllocationHandle"; return report;
    }
    Allocation allocation;
    allocation.handle = handle;
    allocation.generation = nextAllocationGeneration_++;
    allocation.bytes.assign(source, source + size);
    report.generation = allocation.generation;
    report.contentRevision = allocation.contentRevision;
    allocations_.push_back(std::move(allocation));
    report.ok = true; report.bytes = size; return report;
}
MemoryReport GuestGpuMemory::unmapAllocation(uint32_t handle) {
    MemoryReport report;
    std::unique_lock<std::shared_mutex> lock(mutex_);
    const auto it = std::find_if(allocations_.begin(), allocations_.end(),
        [handle](const Allocation& a) { return a.handle == handle; });
    if (it == allocations_.end()) { report.error = "guestGpuAllocationNotFound"; return report; }
    report.bytes = it->bytes.size();
    report.generation = it->generation;
    allocations_.erase(it);
    report.ok = true; return report;
}
MemoryReport GuestGpuMemory::writeAllocation(uint32_t handle, uint64_t offset,
                                              const uint8_t* source, size_t size) {
    MemoryReport report;
    if (source == nullptr) { report.error = "nullGuestMemorySource"; return report; }
    if (size == 0) { report.error = "invalidGuestGpuAllocationWriteSize"; return report; }
    std::unique_lock<std::shared_mutex> lock(mutex_);
    const auto it = std::find_if(allocations_.begin(), allocations_.end(),
        [handle](const Allocation& a) { return a.handle == handle; });
    if (it == allocations_.end()) { report.error = "guestGpuAllocationNotFound"; return report; }
    if (offset > it->bytes.size() || size > it->bytes.size() - static_cast<size_t>(offset)) {
        report.error = "guestGpuAllocationWriteOutOfBounds"; return report;
    }
    if (it->contentRevision == std::numeric_limits<uint64_t>::max()) {
        report.error = "guestGpuAllocationContentRevisionExhausted"; return report;
    }
    std::copy_n(source, size, it->bytes.data() + static_cast<size_t>(offset));
    ++it->contentRevision;
    report.ok = true; report.bytes = size;
    report.generation = it->generation; report.contentRevision = it->contentRevision;
    return report;
}

MemoryReport GuestGpuMemory::AllocationReadLease::read(
    uint64_t offset, uint8_t* destination, size_t size) const {
    MemoryReport report;
    if (!*this) { report.error = "guestGpuAllocationLeaseUnavailable"; return report; }
    if (destination == nullptr) { report.error = "nullGuestMemoryDestination"; return report; }
    if (size == 0) { report.error = "invalidGuestGpuAllocationReadSize"; return report; }
    if (offset > allocation_->bytes.size() ||
        size > allocation_->bytes.size() - static_cast<size_t>(offset)) {
        report.error = "guestGpuAllocationReadOutOfBounds"; return report;
    }
    std::copy_n(allocation_->bytes.data() + static_cast<size_t>(offset), size, destination);
    report.ok = true;
    report.bytes = size;
    report.generation = allocation_->generation;
    report.contentRevision = allocation_->contentRevision;
    return report;
}
uint32_t GuestGpuMemory::AllocationReadLease::handle() const {
    return *this ? allocation_->handle : 0;
}
uint64_t GuestGpuMemory::AllocationReadLease::generation() const {
    return *this ? allocation_->generation : 0;
}
uint64_t GuestGpuMemory::AllocationReadLease::contentRevision() const {
    return *this ? allocation_->contentRevision : 0;
}
bool GuestGpuMemory::acquireAllocationReadLease(
    uint32_t handle, uint64_t expectedGeneration, AllocationReadLease& output,
    std::string& error) const {
    output = AllocationReadLease{};
    error.clear();
    std::shared_lock<std::shared_mutex> lock(mutex_);
    const auto it = std::find_if(allocations_.begin(), allocations_.end(),
        [handle](const Allocation& a) { return a.handle == handle; });
    if (it == allocations_.end()) { error = "guestGpuAllocationNotFound"; return false; }
    if (expectedGeneration != 0 && it->generation != expectedGeneration) {
        error = "guestGpuAllocationGenerationMismatch";
        return false;
    }
    output.lock_ = std::move(lock);
    output.allocation_ = &*it;
    return true;
}
MemoryReport GuestGpuMemory::readAllocation(uint32_t handle, uint64_t offset,
                                             uint8_t* destination, size_t size) const {
    MemoryReport report;
    if (destination == nullptr) { report.error = "nullGuestMemoryDestination"; return report; }
    if (size == 0) { report.error = "invalidGuestGpuAllocationReadSize"; return report; }
    AllocationReadLease lease;
    if (!acquireAllocationReadLease(handle, 0, lease, report.error)) return report;
    return lease.read(offset, destination, size);
}

MemoryReport GuestGpuMemory::unmap(uint64_t guestBase) {
    MemoryReport report; std::unique_lock<std::shared_mutex> lock(mutex_);
    const auto it = std::find_if(regions_.begin(), regions_.end(), [guestBase](const Region& region) { return region.base == guestBase; });
    if (it == regions_.end()) { report.error = "guestGpuRegionNotFound"; return report; }
    report.bytes = it->bytes.size(); regions_.erase(it); report.ok = true; return report;
}
MemoryReport GuestGpuMemory::read(uint64_t guestAddress, uint8_t* destination, size_t size) const {
    MemoryReport report; uint64_t end = 0;
    if (destination == nullptr) { report.error = "nullGuestMemoryDestination"; return report; }
    if (!rangeEnd(guestAddress, size, end)) { report.error = "invalidGuestGpuReadRange"; return report; }
    std::shared_lock<std::shared_mutex> lock(mutex_);
    for (const auto& region : regions_) {
        const uint64_t regionEnd = region.base + static_cast<uint64_t>(region.bytes.size());
        if (guestAddress >= region.base && end <= regionEnd) {
            const size_t offset = static_cast<size_t>(guestAddress - region.base);
            std::copy_n(region.bytes.data() + offset, size, destination);
            report.ok = true; report.bytes = size; return report;
        }
    }
    report.error = "guestGpuReadUnmappedOrCrossRegion"; return report;
}
MemoryReport GuestGpuMemory::write(uint64_t guestAddress, const uint8_t* source, size_t size) {
    MemoryReport report; uint64_t end = 0;
    if (source == nullptr) { report.error = "nullGuestMemorySource"; return report; }
    if (!rangeEnd(guestAddress, size, end)) { report.error = "invalidGuestGpuWriteRange"; return report; }
    std::unique_lock<std::shared_mutex> lock(mutex_);
    for (auto& region : regions_) {
        const uint64_t regionEnd = region.base + static_cast<uint64_t>(region.bytes.size());
        if (guestAddress >= region.base && end <= regionEnd) {
            const size_t offset = static_cast<size_t>(guestAddress - region.base);
            std::copy_n(source, size, region.bytes.data() + offset);
            report.ok = true; report.bytes = size; return report;
        }
    }
    report.error = "guestGpuWriteUnmappedOrCrossRegion"; return report;
}
size_t GuestGpuMemory::regionCount() const {
    std::shared_lock<std::shared_mutex> lock(mutex_); return regions_.size();
}
uint64_t GuestGpuMemory::mappedBytesLocked() const {
    uint64_t total = 0;
    const auto add = [&total](size_t bytes) {
        if (bytes > std::numeric_limits<uint64_t>::max() - total) {
            total = std::numeric_limits<uint64_t>::max();
            return;
        }
        total += static_cast<uint64_t>(bytes);
    };
    for (const auto& region : regions_) add(region.bytes.size());
    for (const auto& allocation : allocations_) add(allocation.bytes.size());
    return total;
}
size_t GuestGpuMemory::mappedBytes() const {
    std::shared_lock<std::shared_mutex> lock(mutex_);
    const uint64_t total = mappedBytesLocked();
    return total > std::numeric_limits<size_t>::max()
        ? std::numeric_limits<size_t>::max() : static_cast<size_t>(total);
}
void GuestGpuMemory::clear() {
    std::unique_lock<std::shared_mutex> lock(mutex_); regions_.clear(); allocations_.clear();
}
}
