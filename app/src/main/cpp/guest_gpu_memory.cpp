#include "guest_gpu_memory.h"
#include <algorithm>
#include <limits>
#include <mutex>
#include <new>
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
    std::unique_lock<std::shared_mutex> lock(state_->mutex);
    const uint64_t usedBytes = mappedBytesLocked();
    if (size > state_->maxBytes || usedBytes > state_->maxBytes - size) {
        report.error = "guestGpuMemoryBudgetExceeded"; return report;
    }
    if (state_->regions.size() >= kMaxGuestGpuRegions) { report.error = "guestGpuRegionLimitExceeded"; return report; }
    for (const auto& region : state_->regions) {
        const uint64_t regionEnd = region.base + static_cast<uint64_t>(region.bytes.size());
        if (guestBase < regionEnd && region.base < end) { report.error = "overlappingGuestGpuRegion"; return report; }
    }
    try {
        Region region;
        region.base = guestBase;
        region.bytes.assign(source, source + size);
        state_->regions.push_back(std::move(region));
        std::sort(state_->regions.begin(), state_->regions.end(),
                  [](const Region& a, const Region& b) { return a.base < b.base; });
    } catch (const std::bad_alloc&) {
        report.error = "guestGpuMemoryAllocationFailed";
        return report;
    }
    report.ok = true;
    report.bytes = size;
    return report;
}
MemoryReport GuestGpuMemory::mapAllocation(uint32_t handle, const uint8_t* source, size_t size) {
    MemoryReport report;
    if (handle == 0) { report.error = "invalidGuestGpuAllocationHandle"; return report; }
    if (source == nullptr) { report.error = "nullGuestMemorySource"; return report; }
    if (size == 0) { report.error = "invalidGuestGpuAllocationSize"; return report; }
    std::unique_lock<std::shared_mutex> lock(state_->mutex);
    const uint64_t usedBytes = mappedBytesLocked();
    if (size > state_->maxBytes || usedBytes > state_->maxBytes - size) {
        report.error = "guestGpuMemoryBudgetExceeded"; return report;
    }
    if (state_->nextAllocationGeneration == 0) {
        report.error = "guestGpuAllocationGenerationExhausted"; return report;
    }
    if (std::any_of(state_->allocations.begin(), state_->allocations.end(),
        [handle](const Allocation& a) { return a.handle == handle; })) {
        report.error = "duplicateGuestGpuAllocationHandle"; return report;
    }
    const uint64_t generation = state_->nextAllocationGeneration;
    try {
        Allocation allocation;
        allocation.handle = handle;
        allocation.generation = generation;
        allocation.bytes.assign(source, source + size);
        state_->allocations.push_back(std::move(allocation));
    } catch (const std::bad_alloc&) {
        // Do not consume a generation or publish a partial allocation when
        // the device is under memory pressure.
        report.error = "guestGpuMemoryAllocationFailed";
        return report;
    }
    state_->nextAllocationGeneration = generation + 1u;
    report.generation = generation;
    report.contentRevision = 1;
    report.ok = true;
    report.bytes = size;
    return report;
}
MemoryReport GuestGpuMemory::unmapAllocation(uint32_t handle,
                                                uint64_t expectedGeneration) {
    MemoryReport report;
    std::unique_lock<std::shared_mutex> lock(state_->mutex);
    const auto it = std::find_if(state_->allocations.begin(), state_->allocations.end(),
        [handle](const Allocation& a) { return a.handle == handle; });
    if (it == state_->allocations.end()) { report.error = "guestGpuAllocationNotFound"; return report; }
    if (expectedGeneration != 0 && it->generation != expectedGeneration) {
        report.error = "guestGpuAllocationGenerationMismatch";
        report.generation = it->generation;
        return report;
    }
    report.bytes = it->bytes.size();
    report.generation = it->generation;
    state_->allocations.erase(it);
    report.ok = true; return report;
}
MemoryReport GuestGpuMemory::writeAllocation(uint32_t handle, uint64_t offset,
                                              const uint8_t* source, size_t size,
                                              uint64_t expectedGeneration) {
    MemoryReport report;
    if (source == nullptr) { report.error = "nullGuestMemorySource"; return report; }
    if (size == 0) { report.error = "invalidGuestGpuAllocationWriteSize"; return report; }
    std::unique_lock<std::shared_mutex> lock(state_->mutex);
    const auto it = std::find_if(state_->allocations.begin(), state_->allocations.end(),
        [handle](const Allocation& a) { return a.handle == handle; });
    if (it == state_->allocations.end()) { report.error = "guestGpuAllocationNotFound"; return report; }
    if (expectedGeneration != 0 && it->generation != expectedGeneration) {
        report.error = "guestGpuAllocationGenerationMismatch";
        report.generation = it->generation;
        return report;
    }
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

GuestGpuMemory::AllocationReadLease::AllocationReadLease(
    AllocationReadLease&& other) noexcept
    : state_(std::move(other.state_)),
      lock_(std::move(other.lock_)),
      allocation_(std::exchange(other.allocation_, nullptr)) {}

GuestGpuMemory::AllocationReadLease&
GuestGpuMemory::AllocationReadLease::operator=(AllocationReadLease&& other) noexcept {
    if (this == &other) return *this;
    // Release this lease's lock before dropping its state ownership. The
    // mutex must remain alive until shared_lock has unlocked it.
    lock_ = std::shared_lock<std::shared_mutex>{};
    allocation_ = nullptr;
    state_ = std::move(other.state_);
    lock_ = std::move(other.lock_);
    allocation_ = std::exchange(other.allocation_, nullptr);
    return *this;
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
    const std::shared_ptr<State> state = state_;
    std::shared_lock<std::shared_mutex> lock(state->mutex);
    const auto it = std::find_if(state->allocations.begin(), state->allocations.end(),
        [handle](const Allocation& a) { return a.handle == handle; });
    if (it == state->allocations.end()) { error = "guestGpuAllocationNotFound"; return false; }
    if (expectedGeneration != 0 && it->generation != expectedGeneration) {
        error = "guestGpuAllocationGenerationMismatch";
        return false;
    }
    output.state_ = state;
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
    MemoryReport report; std::unique_lock<std::shared_mutex> lock(state_->mutex);
    const auto it = std::find_if(state_->regions.begin(), state_->regions.end(), [guestBase](const Region& region) { return region.base == guestBase; });
    if (it == state_->regions.end()) { report.error = "guestGpuRegionNotFound"; return report; }
    report.bytes = it->bytes.size(); state_->regions.erase(it); report.ok = true; return report;
}
MemoryReport GuestGpuMemory::read(uint64_t guestAddress, uint8_t* destination, size_t size) const {
    MemoryReport report; uint64_t end = 0;
    if (destination == nullptr) { report.error = "nullGuestMemoryDestination"; return report; }
    if (!rangeEnd(guestAddress, size, end)) { report.error = "invalidGuestGpuReadRange"; return report; }
    std::shared_lock<std::shared_mutex> lock(state_->mutex);
    for (const auto& region : state_->regions) {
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
    std::unique_lock<std::shared_mutex> lock(state_->mutex);
    for (auto& region : state_->regions) {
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
    std::shared_lock<std::shared_mutex> lock(state_->mutex); return state_->regions.size();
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
    for (const auto& region : state_->regions) add(region.bytes.size());
    for (const auto& allocation : state_->allocations) add(allocation.bytes.size());
    return total;
}
size_t GuestGpuMemory::mappedBytes() const {
    std::shared_lock<std::shared_mutex> lock(state_->mutex);
    const uint64_t total = mappedBytesLocked();
    return total > std::numeric_limits<size_t>::max()
        ? std::numeric_limits<size_t>::max() : static_cast<size_t>(total);
}
void GuestGpuMemory::clear() {
    std::unique_lock<std::shared_mutex> lock(state_->mutex); state_->regions.clear(); state_->allocations.clear();
}
}
