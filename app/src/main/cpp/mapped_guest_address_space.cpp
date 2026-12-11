#include "mapped_guest_address_space.h"

#include <algorithm>
#include <array>
#include <cstring>
#include <limits>
#include <new>
#include <mutex>

namespace peanuts::cpu {
namespace {

bool checkedEnd(uint64_t base, size_t size, uint64_t& end) {
    if (size == 0 || size > std::numeric_limits<uint64_t>::max() - base) {
        return false;
    }
    end = base + static_cast<uint64_t>(size);
    return end > base;
}

} // namespace

MappedGuestAddressSpace::MappedGuestAddressSpace(size_t budgetBytes)
    : budgetBytes_(std::min(budgetBytes, kDefaultBudgetBytes)) {}

bool MappedGuestAddressSpace::map(uint64_t guestBase, size_t size,
                                  GuestMemoryPermission permissions,
                                  const uint8_t* initialData) {
    uint64_t end = 0;
    if (!checkedEnd(guestBase, size, end) ||
        permissions == GuestMemoryPermission::None) {
        return false;
    }

    std::unique_lock lock(mutex_);
    if (size > budgetBytes_ - mappedBytes_) return false;

    auto next = regions_.lower_bound(guestBase);
    if (next != regions_.end() && next->first < end) return false;
    if (next != regions_.begin()) {
        const auto previous = std::prev(next);
        if (previous->second.end > guestBase) return false;
    }

    try {
        Region region;
        region.end = end;
        region.permissions = permissions;
        region.bytes.resize(size, 0);
        if (initialData) std::memcpy(region.bytes.data(), initialData, size);
        regions_.emplace(guestBase, std::move(region));
    } catch (const std::bad_alloc&) {
        return false;
    }
    mappedBytes_ += size;
    return true;
}

bool MappedGuestAddressSpace::unmap(uint64_t guestBase) {
    std::unique_lock lock(mutex_);
    const auto it = regions_.find(guestBase);
    if (it == regions_.end()) return false;
    mappedBytes_ -= it->second.bytes.size();
    regions_.erase(it);
    return true;
}

bool MappedGuestAddressSpace::protect(uint64_t guestBase,
                                      GuestMemoryPermission permissions) {
    if (permissions == GuestMemoryPermission::None) return false;
    std::unique_lock lock(mutex_);
    const auto it = regions_.find(guestBase);
    if (it == regions_.end()) return false;
    it->second.permissions = permissions;
    return true;
}

bool MappedGuestAddressSpace::validateRangeLocked(
    uint64_t address, size_t size, GuestMemoryPermission permission) const {
    uint64_t end = 0;
    if (!checkedEnd(address, size, end)) return false;

    uint64_t cursor = address;
    while (cursor < end) {
        auto it = regions_.upper_bound(cursor);
        if (it == regions_.begin()) return false;
        --it;
        const auto& region = it->second;
        if (cursor < it->first || cursor >= region.end ||
            !hasPermission(region.permissions, permission)) {
            return false;
        }
        cursor = std::min(end, region.end);
    }
    return true;
}

bool MappedGuestAddressSpace::transferReadLocked(
    uint64_t address, uint8_t* destination, size_t size) const {
    if (!destination || !validateRangeLocked(address, size,
                                               GuestMemoryPermission::Read)) {
        return false;
    }
    uint64_t cursor = address;
    size_t copied = 0;
    while (copied < size) {
        auto it = regions_.upper_bound(cursor);
        --it;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t chunk = std::min(size - copied,
            it->second.bytes.size() - offset);
        std::memcpy(destination + copied, it->second.bytes.data() + offset, chunk);
        copied += chunk;
        cursor += chunk;
    }
    return true;
}

bool MappedGuestAddressSpace::transferWriteLocked(
    uint64_t address, const uint8_t* source, size_t size) {
    if (!source || !validateRangeLocked(address, size,
                                         GuestMemoryPermission::Write)) {
        return false;
    }
    uint64_t cursor = address;
    size_t copied = 0;
    while (copied < size) {
        auto it = regions_.upper_bound(cursor);
        --it;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t chunk = std::min(size - copied,
            it->second.bytes.size() - offset);
        std::memcpy(it->second.bytes.data() + offset, source + copied, chunk);
        copied += chunk;
        cursor += chunk;
    }
    return true;
}

bool MappedGuestAddressSpace::read(uint64_t address, uint8_t* destination,
                                   size_t size) {
    std::shared_lock lock(mutex_);
    return transferReadLocked(address, destination, size);
}

bool MappedGuestAddressSpace::write(uint64_t address, const uint8_t* source,
                                    size_t size) {
    std::unique_lock lock(mutex_);
    return transferWriteLocked(address, source, size);
}

bool MappedGuestAddressSpace::validateWrite(uint64_t address, size_t size) const {
    std::shared_lock lock(mutex_);
    return validateRangeLocked(address, size, GuestMemoryPermission::Write);
}

GuestCompareWriteResult MappedGuestAddressSpace::compareWrite(
    uint64_t address, const uint8_t* expected, const uint8_t* desired,
    size_t size) {
    // A64 exclusive accesses supported by Dynarmic are at most 128 bits.
    // Reject larger requests rather than silently allocating under this lock.
    if (!expected || !desired || size == 0 || size > 16)
        return GuestCompareWriteResult::InvalidRange;

    std::unique_lock lock(mutex_);
    // STXR is a store access: guest permission checking requires Write,
    // not Read. The comparison reads backing bytes internally while holding
    // the same lock; it is not a guest-visible load.
    if (!validateRangeLocked(address, size, GuestMemoryPermission::Write))
        return GuestCompareWriteResult::InvalidRange;

    std::array<uint8_t, 16> current{};
    uint64_t cursor = address;
    size_t copied = 0;
    while (copied < size) {
        auto it = regions_.upper_bound(cursor);
        if (it == regions_.begin())
            return GuestCompareWriteResult::InvalidRange;
        --it;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t chunk = std::min(size - copied,
            it->second.bytes.size() - offset);
        std::memcpy(current.data() + copied,
                    it->second.bytes.data() + offset, chunk);
        copied += chunk;
        cursor += chunk;
    }
    if (std::memcmp(current.data(), expected, size) != 0)
        return GuestCompareWriteResult::Mismatch;
    if (!transferWriteLocked(address, desired, size))
        return GuestCompareWriteResult::InvalidRange;
    return GuestCompareWriteResult::Exchanged;
}

bool MappedGuestAddressSpace::fetchCode(uint64_t address,
                                        uint32_t& instruction) {
    uint8_t bytes[sizeof(instruction)]{};
    std::shared_lock lock(mutex_);
    if (!validateRangeLocked(address, sizeof(bytes),
                             GuestMemoryPermission::Execute)) {
        return false;
    }
    uint64_t cursor = address;
    size_t copied = 0;
    while (copied < sizeof(bytes)) {
        auto it = regions_.upper_bound(cursor);
        --it;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t chunk = std::min(sizeof(bytes) - copied,
            it->second.bytes.size() - offset);
        std::memcpy(bytes + copied, it->second.bytes.data() + offset, chunk);
        copied += chunk;
        cursor += chunk;
    }
    instruction = static_cast<uint32_t>(bytes[0]) |
        (static_cast<uint32_t>(bytes[1]) << 8u) |
        (static_cast<uint32_t>(bytes[2]) << 16u) |
        (static_cast<uint32_t>(bytes[3]) << 24u);
    return true;
}

size_t MappedGuestAddressSpace::mappedBytes() const {
    std::shared_lock lock(mutex_);
    return mappedBytes_;
}

size_t MappedGuestAddressSpace::mappingCount() const {
    std::shared_lock lock(mutex_);
    return regions_.size();
}

void MappedGuestAddressSpace::clear() {
    std::unique_lock lock(mutex_);
    regions_.clear();
    mappedBytes_ = 0;
}

} // namespace peanuts::cpu
