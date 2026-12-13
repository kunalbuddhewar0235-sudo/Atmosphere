#include "mapped_guest_address_space.h"

#include <algorithm>
#include <array>
#include <atomic>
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

size_t pageCountFor(size_t size) {
    return size / MappedGuestAddressSpace::kBackingPageSize +
           (size % MappedGuestAddressSpace::kBackingPageSize != 0 ? 1u : 0u);
}

uint64_t allocateAddressSpaceIdentity() {
    static std::atomic<uint64_t> nextIdentity{1};
    uint64_t identity = nextIdentity.load(std::memory_order_relaxed);
    while (identity != 0) {
        const uint64_t next = identity == std::numeric_limits<uint64_t>::max()
            ? 0 : identity + 1;
        if (nextIdentity.compare_exchange_weak(
                identity, next, std::memory_order_relaxed,
                std::memory_order_relaxed))
            return identity;
    }
    // Identity exhaustion is fail-closed; no identity is ever recycled.
    return 0;
}

} // namespace

MappedGuestAddressSpace::MappedGuestAddressSpace(
    size_t budgetBytes, size_t backingBudgetBytes)
    : budgetBytes_(std::min(budgetBytes, kDefaultBudgetBytes)),
      backingBudgetBytes_(std::min(
          std::max(backingBudgetBytes == 0 ? kDefaultBudgetBytes : backingBudgetBytes,
                   kBackingPageSize),
          kDefaultBudgetBytes)),
      instanceId_(allocateAddressSpaceIdentity()) {}

bool MappedGuestAddressSpace::map(uint64_t guestBase, size_t size,
                                  GuestMemoryPermission permissions,
                                  const uint8_t* initialData) {
    uint64_t end = 0;
    if (!checkedEnd(guestBase, size, end) ||
        permissions == GuestMemoryPermission::None) {
        return false;
    }

    std::unique_lock lock(mutex_);
    if (instanceId_ == 0 || lifecycleGeneration_ == 0 ||
        size > budgetBytes_ - mappedBytes_)
        return false;

    auto next = regions_.lower_bound(guestBase);
    if (next != regions_.end() && next->first < end) return false;
    if (next != regions_.begin()) {
        const auto previous = std::prev(next);
        if (previous->second.end > guestBase) return false;
    }

    // The logical mapping ceiling also caps physical backing. Fragmented tiny
    // mappings can otherwise consume one 4 KiB backing page apiece and exceed
    // the configured process budget by orders of magnitude.
    const size_t pagesToCommit = initialData ? pageCountFor(size) : 0;
    if (pagesToCommit >
        (backingBudgetBytes_ - committedBytes_) / kBackingPageSize)
        return false;

    size_t newlyCommitted = 0;
    try {
        Region region;
        region.end = end;
        region.size = size;
        region.permissions = permissions;
        region.threadLocalPage = false;
        region.pages.resize(pageCountFor(size));

        // ELF/image mappings with initial bytes commit only pages containing
        // supplied data. Anonymous BSS/heap mappings remain logically zero
        // without touching physical backing until the guest writes them.
        if (initialData) {
            size_t copied = 0;
            for (size_t pageIndex = 0; pageIndex < region.pages.size(); ++pageIndex) {
                auto page = std::make_unique<BackingPage>();
                const size_t chunk = std::min(
                    size - copied, kBackingPageSize);
                std::memcpy(page->data(), initialData + copied, chunk);
                region.pages[pageIndex] = std::move(page);
                copied += chunk;
                newlyCommitted += kBackingPageSize;
            }
        }
        const auto inserted = regions_.emplace(guestBase, std::move(region));
        if (!inserted.second) return false;
    } catch (const std::bad_alloc&) {
        return false;
    }

    mappedBytes_ += size;
    committedBytes_ += newlyCommitted;
    return true;
}

bool MappedGuestAddressSpace::unmap(uint64_t guestBase) {
    std::unique_lock lock(mutex_);
    const auto it = regions_.find(guestBase);
    if (it == regions_.end() || it->second.threadLocalPage) return false;
    mappedBytes_ -= it->second.size;
    for (const auto& page : it->second.pages) {
        if (page) committedBytes_ -= kBackingPageSize;
    }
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
                region.size != kThreadLocalPageSize ||
                region.pages.size() != 1 || !region.pages[0])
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
        const auto& region = it->second;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t pageIndex = offset / kBackingPageSize;
        const size_t pageOffset = offset % kBackingPageSize;
        const size_t regionRemaining = region.size - offset;
        const size_t chunk = std::min({
            size - copied, regionRemaining, kBackingPageSize - pageOffset});
        if (pageIndex >= region.pages.size()) return false;
        if (region.pages[pageIndex]) {
            std::memcpy(destination + copied,
                        region.pages[pageIndex]->data() + pageOffset, chunk);
        } else {
            std::memset(destination + copied, 0, chunk);
        }
        copied += chunk;
        cursor += chunk;
    }
    return true;
}

bool MappedGuestAddressSpace::ensureRangePagesLocked(uint64_t address,
                                                      size_t size) {
    uint64_t end = 0;
    if (!checkedEnd(address, size, end)) return false;

    // Count every missing backing page first. This avoids committing the first
    // few pages of a fragmented write only to discover later that the process
    // backing budget cannot cover the complete range.
    size_t pagesNeeded = 0;
    uint64_t cursor = address;
    while (cursor < end) {
        auto it = regions_.upper_bound(cursor);
        if (it == regions_.begin()) return false;
        --it;
        const Region& region = it->second;
        if (cursor < it->first || cursor >= region.end) return false;

        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t firstPage = offset / kBackingPageSize;
        const uint64_t chunkEnd = std::min(end, region.end);
        const size_t lastOffset = static_cast<size_t>(chunkEnd - 1 - it->first);
        const size_t lastPage = lastOffset / kBackingPageSize;
        if (lastPage >= region.pages.size()) return false;

        for (size_t pageIndex = firstPage; pageIndex <= lastPage; ++pageIndex) {
            if (!region.pages[pageIndex]) ++pagesNeeded;
        }
        cursor = chunkEnd;
    }

    // Preserve the common write fast path: already-committed ranges need
    // only the counting scan and no second traversal or allocation.
    if (pagesNeeded == 0) return true;

    const size_t availablePages =
        (backingBudgetBytes_ - committedBytes_) / kBackingPageSize;
    if (pagesNeeded > availablePages) return false;

    // Preflight succeeded. Allocation failure may leave earlier pages
    // zero-filled and committed, but cannot exceed the physical backing cap or
    // modify guest-visible bytes.
    cursor = address;
    while (cursor < end) {
        auto it = regions_.upper_bound(cursor);
        if (it == regions_.begin()) return false;
        --it;
        Region& region = it->second;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t firstPage = offset / kBackingPageSize;
        const uint64_t chunkEnd = std::min(end, region.end);
        const size_t lastOffset = static_cast<size_t>(chunkEnd - 1 - it->first);
        const size_t lastPage = lastOffset / kBackingPageSize;
        for (size_t pageIndex = firstPage; pageIndex <= lastPage; ++pageIndex) {
            if (region.pages[pageIndex]) continue;
            try {
                region.pages[pageIndex] = std::make_unique<BackingPage>();
                committedBytes_ += kBackingPageSize;
            } catch (const std::bad_alloc&) {
                return false;
            }
        }
        cursor = chunkEnd;
    }
    return true;
}

bool MappedGuestAddressSpace::transferWriteLocked(
    uint64_t address, const uint8_t* source, size_t size) {
    if (!source || !validateRangeLocked(address, size,
                                         GuestMemoryPermission::Write)) {
        return false;
    }
    // Precommit every touched page before copying any bytes. Allocation failure
    // can consume a few zero pages, but can never expose a partial guest write.
    if (!ensureRangePagesLocked(address, size)) return false;

    uint64_t cursor = address;
    size_t copied = 0;
    while (copied < size) {
        auto it = regions_.upper_bound(cursor);
        --it;
        Region& region = it->second;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t pageIndex = offset / kBackingPageSize;
        const size_t pageOffset = offset % kBackingPageSize;
        const size_t regionRemaining = region.size - offset;
        const size_t chunk = std::min({
            size - copied, regionRemaining, kBackingPageSize - pageOffset});
        if (pageIndex >= region.pages.size() || !region.pages[pageIndex])
            return false;
        std::memcpy(region.pages[pageIndex]->data() + pageOffset,
                    source + copied, chunk);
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
    // not Read. Comparison is internal to the store transaction and therefore
    // reads zero from uncommitted pages without requiring guest Read permission.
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
        const auto& region = it->second;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t pageIndex = offset / kBackingPageSize;
        const size_t pageOffset = offset % kBackingPageSize;
        const size_t regionRemaining = region.size - offset;
        const size_t chunk = std::min({
            size - copied, regionRemaining, kBackingPageSize - pageOffset});
        if (pageIndex >= region.pages.size())
            return GuestCompareWriteResult::InvalidRange;
        if (region.pages[pageIndex]) {
            std::memcpy(current.data() + copied,
                        region.pages[pageIndex]->data() + pageOffset, chunk);
        } else {
            std::memset(current.data() + copied, 0, chunk);
        }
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
        const auto& region = it->second;
        const size_t offset = static_cast<size_t>(cursor - it->first);
        const size_t pageIndex = offset / kBackingPageSize;
        const size_t pageOffset = offset % kBackingPageSize;
        const size_t regionRemaining = region.size - offset;
        const size_t chunk = std::min({
            sizeof(bytes) - copied, regionRemaining, kBackingPageSize - pageOffset});
        if (pageIndex >= region.pages.size()) return false;
        if (region.pages[pageIndex]) {
            std::memcpy(bytes + copied,
                        region.pages[pageIndex]->data() + pageOffset, chunk);
        } else {
            std::memset(bytes + copied, 0, chunk);
        }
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
    if (instanceId_ == 0 || lifecycleGeneration_ == 0) return false;

    // Reuse an available 0x200-byte slot from a partially used TLS page first.
    for (auto& pageEntry : threadLocalPages_) {
        const uint64_t pageBase = pageEntry.first;
        auto regionIt = regions_.find(pageBase);
        if (regionIt == regions_.end() || !regionIt->second.threadLocalPage ||
            regionIt->second.size != kThreadLocalPageSize ||
            regionIt->second.pages.size() != 1 ||
            !regionIt->second.pages[0])
            return false; // Internal page/index disagreement: fail closed.

        for (size_t slot = 0; slot < kThreadLocalRegionsPerPage; ++slot) {
            if (pageEntry.second.used[slot]) continue;
            pageEntry.second.used[slot] = true;
            const uint64_t address =
                pageBase + slot * GuestThreadLocalRegionLayout::Size;
            std::memset(regionIt->second.pages[0]->data() +
                        slot * GuestThreadLocalRegionLayout::Size,
                        0, GuestThreadLocalRegionLayout::Size);
            outAddress = address;
            return true;
        }
    }

    if (kThreadLocalPageSize > budgetBytes_ - mappedBytes_ ||
        kBackingPageSize > backingBudgetBytes_ - committedBytes_)
        return false;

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
        region.size = kThreadLocalPageSize;
        region.permissions = GuestMemoryPermission::Read |
                             GuestMemoryPermission::Write;
        region.threadLocalPage = true;
        region.pages.resize(1);
        region.pages[0] = std::make_unique<BackingPage>();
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
    committedBytes_ += kBackingPageSize;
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
        regionIt->second.size != kThreadLocalPageSize ||
        regionIt->second.pages.size() != 1 ||
        !regionIt->second.pages[0])
        return false;

    const size_t slot = offset / GuestThreadLocalRegionLayout::Size;
    if (!pageIt->second.used[slot]) return false;

    // A released region is always zeroed before it can be handed to another
    // guest thread, so thread handles and TLS contents cannot bleed across reuse.
    std::memset(regionIt->second.pages[0]->data() + offset, 0,
                GuestThreadLocalRegionLayout::Size);
    pageIt->second.used[slot] = false;

    const bool allFree = std::none_of(
        pageIt->second.used.begin(), pageIt->second.used.end(),
        [](bool used) { return used; });
    if (allFree) {
        mappedBytes_ -= regionIt->second.size;
        for (const auto& page : regionIt->second.pages) {
            if (page) committedBytes_ -= kBackingPageSize;
        }
        regions_.erase(regionIt);
        threadLocalPages_.erase(pageIt);
    }
    return true;
}

size_t MappedGuestAddressSpace::mappedBytes() const {
    std::shared_lock lock(mutex_);
    return mappedBytes_;
}

size_t MappedGuestAddressSpace::committedBytes() const {
    std::shared_lock lock(mutex_);
    return committedBytes_;
}

size_t MappedGuestAddressSpace::mappingCount() const {
    std::shared_lock lock(mutex_);
    return regions_.size();
}

uint64_t MappedGuestAddressSpace::lifecycleGeneration() const {
    std::shared_lock lock(mutex_);
    return lifecycleGeneration_;
}

void MappedGuestAddressSpace::clear() {
    std::unique_lock lock(mutex_);
    regions_.clear();
    threadLocalPages_.clear();
    mappedBytes_ = 0;
    committedBytes_ = 0;
    // A stale TLS registry entry from before clear must never release a slot
    // allocated at the same deterministic VA in the new address-space epoch.
    if (lifecycleGeneration_ != 0) {
        lifecycleGeneration_ =
            lifecycleGeneration_ == std::numeric_limits<uint64_t>::max()
            ? 0 : lifecycleGeneration_ + 1;
    }
}

} // namespace peanuts::cpu
