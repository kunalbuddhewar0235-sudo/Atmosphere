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
        region.threadLocalPage = false;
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
    if (it == regions_.end() || it->second.threadLocalPage) return false;
    mappedBytes_ -= it->second.bytes.size();
    regions_.erase(it);
    return true;
}

bool MappedGuestAddressSpace::protect(uint64_t guestBase,
                                      GuestMemoryPermission permissions) {
    if (permissions == GuestMemoryPermission::None) return false;
    std::unique_lock lock(mutex_);
    const auto it = regions_.find(guestBase);
    if (it == regions_.end() || it->second.threadLocalPage) return false;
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

        const uint64_t chunkEnd = std::min(end, region.end);
        if (region.threadLocalPage) {
            // TLR backing is page-granular, but each 0x200-byte slot has an
            // independent lifetime. A freed slot must become inaccessible
            // even while another thread keeps the containing page mapped.
            const auto page = threadLocalPages_.find(it->first);
            if (page == threadLocalPages_.end() ||
                region.bytes.size() != kThreadLocalPageSize)
                return false;
            const size_t firstSlot = static_cast<size_t>(
                (cursor - it->first) / GuestThreadLocalRegionLayout::Size);
            const size_t lastSlot = static_cast<size_t>(
                (chunkEnd - 1 - it->first) / GuestThreadLocalRegionLayout::Size);
            if (lastSlot >= kThreadLocalRegionsPerPage) return false;
            for (size_t slot = firstSlot; slot <= lastSlot; ++slot) {
                if (!page->second.used[slot]) return false;
            }
        }
        cursor = chunkEnd;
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

bool MappedGuestAddressSpace::allocateThreadLocalRegion(uint64_t& outAddress) {
    outAddress = 0;
    std::unique_lock lock(mutex_);

    // Reuse an available 0x200-byte slot from a partially used TLS page first.
    for (auto& pageEntry : threadLocalPages_) {
        const uint64_t pageBase = pageEntry.first;
        auto regionIt = regions_.find(pageBase);
        if (regionIt == regions_.end() || !regionIt->second.threadLocalPage ||
            regionIt->second.bytes.size() != kThreadLocalPageSize)
            return false; // Internal page/index disagreement: fail closed.

        for (size_t slot = 0; slot < kThreadLocalRegionsPerPage; ++slot) {
            if (pageEntry.second.used[slot]) continue;
            pageEntry.second.used[slot] = true;
            const uint64_t address =
                pageBase + slot * GuestThreadLocalRegionLayout::Size;
            std::memset(regionIt->second.bytes.data() +
                        slot * GuestThreadLocalRegionLayout::Size,
                        0, GuestThreadLocalRegionLayout::Size);
            outAddress = address;
            return true;
        }
    }

    if (kThreadLocalPageSize > budgetBytes_ - mappedBytes_) return false;

    // This is a deterministic host-runtime VA arena inside a 39-bit user VA
    // range. Existing guest mappings are respected; no Horizon ASLR claim is
    // made. Jump below overlapping mappings instead of scanning every page.
    constexpr uint64_t pageMask = ~(static_cast<uint64_t>(kThreadLocalPageSize) - 1);
    uint64_t pageBase = kThreadLocalArenaTop;
    bool found = false;
    while (pageBase >= kThreadLocalArenaFloor) {
        const uint64_t pageEnd = pageBase + kThreadLocalPageSize;
        auto next = regions_.lower_bound(pageBase);
        if (next != regions_.end() && next->first < pageEnd) {
            if (next->first < kThreadLocalPageSize) return false;
            const uint64_t nextCandidate = (next->first - kThreadLocalPageSize) & pageMask;
            if (nextCandidate >= pageBase) return false;
            pageBase = nextCandidate;
            continue;
        }
        if (next != regions_.begin()) {
            const auto previous = std::prev(next);
            if (previous->second.end > pageBase) {
                if (previous->first < kThreadLocalPageSize) return false;
                const uint64_t nextCandidate =
                    (previous->first - kThreadLocalPageSize) & pageMask;
                if (nextCandidate >= pageBase) return false;
                pageBase = nextCandidate;
                continue;
            }
        }
        found = true;
        break;
    }
    if (!found || pageBase < kThreadLocalArenaFloor ||
        pageBase > std::numeric_limits<uint64_t>::max() - kThreadLocalPageSize)
        return false;

    bool regionInserted = false;
    try {
        Region region;
        region.end = pageBase + kThreadLocalPageSize;
        region.permissions = GuestMemoryPermission::Read |
                             GuestMemoryPermission::Write;
        region.threadLocalPage = true;
        region.bytes.resize(kThreadLocalPageSize, 0);
        const auto regionResult = regions_.emplace(pageBase, std::move(region));
        if (!regionResult.second) return false;
        regionInserted = true;

        ThreadLocalPage metadata{};
        metadata.used[0] = true;
        const auto pageResult = threadLocalPages_.emplace(pageBase, metadata);
        if (!pageResult.second) {
            regions_.erase(pageBase);
            return false;
        }
    } catch (const std::bad_alloc&) {
        if (regionInserted) regions_.erase(pageBase);
        return false;
    }

    mappedBytes_ += kThreadLocalPageSize;
    outAddress = pageBase;
    return true;
}

bool MappedGuestAddressSpace::releaseThreadLocalRegion(uint64_t address) {
    if (address % GuestThreadLocalRegionLayout::Size != 0) return false;
    const uint64_t pageBase =
        address & ~(static_cast<uint64_t>(kThreadLocalPageSize) - 1);
    const size_t offset = static_cast<size_t>(address - pageBase);
    if (offset + GuestThreadLocalRegionLayout::Size > kThreadLocalPageSize ||
        offset % GuestThreadLocalRegionLayout::Size != 0)
        return false;

    std::unique_lock lock(mutex_);
    auto pageIt = threadLocalPages_.find(pageBase);
    auto regionIt = regions_.find(pageBase);
    if (pageIt == threadLocalPages_.end() || regionIt == regions_.end() ||
        !regionIt->second.threadLocalPage ||
        regionIt->second.bytes.size() != kThreadLocalPageSize)
        return false;

    const size_t slot = offset / GuestThreadLocalRegionLayout::Size;
    if (!pageIt->second.used[slot]) return false;

    // A released region is always zeroed before it can be handed to another
    // guest thread, so thread handles and TLS contents cannot bleed across reuse.
    std::memset(regionIt->second.bytes.data() + offset, 0,
                GuestThreadLocalRegionLayout::Size);
    pageIt->second.used[slot] = false;

    const bool allFree = std::none_of(
        pageIt->second.used.begin(), pageIt->second.used.end(),
        [](bool used) { return used; });
    if (allFree) {
        mappedBytes_ -= regionIt->second.bytes.size();
        regions_.erase(regionIt);
        threadLocalPages_.erase(pageIt);
    }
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
    threadLocalPages_.clear();
    mappedBytes_ = 0;
}

} // namespace peanuts::cpu
