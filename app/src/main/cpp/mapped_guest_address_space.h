#pragma once

#include "guest_address_space.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <map>
#include <memory>
#include <mutex>
#include <shared_mutex>
#include <vector>

namespace peanuts::cpu {

enum class GuestMemoryPermission : uint8_t {
    None = 0,
    Read = 1u << 0u,
    Write = 1u << 1u,
    Execute = 1u << 2u,
};

constexpr GuestMemoryPermission operator|(GuestMemoryPermission lhs,
                                            GuestMemoryPermission rhs) {
    return static_cast<GuestMemoryPermission>(
        static_cast<uint8_t>(lhs) | static_cast<uint8_t>(rhs));
}
constexpr bool hasPermission(GuestMemoryPermission value,
                             GuestMemoryPermission required) {
    return (static_cast<uint8_t>(value) & static_cast<uint8_t>(required)) ==
           static_cast<uint8_t>(required);
}

// Host-side guest CPU VA mapping abstraction. It is deliberately not a model
// of Horizon page tables or Tegra GPU virtual memory.
class MappedGuestAddressSpace final : public GuestAddressSpace {
public:
    // 4 GiB is the default per-process logical and committed-backing ceiling,
    // not a preallocation. Backing pages are committed lazily to avoid touching
    // unused guest RAM on 8 GiB Android devices such as the Snapdragon 7s Gen 3.
    static constexpr size_t kDefaultBudgetBytes = size_t{4} * 1024u * 1024u * 1024u;
    static constexpr size_t kBackingPageSize = 0x1000;
    static constexpr size_t kThreadLocalPageSize = 0x1000;
    static_assert(kBackingPageSize == kThreadLocalPageSize);
    static constexpr size_t kThreadLocalRegionsPerPage =
        kThreadLocalPageSize / GuestThreadLocalRegionLayout::Size;
    static constexpr uint64_t kThreadLocalArenaTop = 0x0000007FFF000000ull;
    static constexpr uint64_t kThreadLocalArenaFloor = 0x0000007000000000ull;
    static_assert(kThreadLocalRegionsPerPage == 8);

    // Logical guest VA and committed host backing have independent ceilings.
    // The backing budget defaults to the process-wide 4 GiB cap even when a
    // smaller logical test/configuration budget is supplied. Explicit backing
    // budgets are page-granular, with a minimum of one 4 KiB page.
    explicit MappedGuestAddressSpace(
        size_t budgetBytes = kDefaultBudgetBytes,
        size_t backingBudgetBytes = 0);

    bool map(uint64_t guestBase, size_t size, GuestMemoryPermission permissions,
             const uint8_t* initialData = nullptr);
    bool unmap(uint64_t guestBase);
    bool protect(uint64_t guestBase, GuestMemoryPermission permissions);

    bool read(uint64_t address, uint8_t* destination, size_t size) override;
    bool write(uint64_t address, const uint8_t* source, size_t size) override;
    bool validateWrite(uint64_t address, size_t size) const override;
    GuestCompareWriteResult compareWrite(uint64_t address,
        const uint8_t* expected, const uint8_t* desired, size_t size) override;
    bool fetchCode(uint64_t address, uint32_t& instruction) override;
    bool allocateThreadLocalRegion(uint64_t& outAddress) override;
    bool releaseThreadLocalRegion(uint64_t address) override;
    uint64_t lifecycleIdentity() const override { return instanceId_; }
    uint64_t lifecycleGeneration() const override;

    size_t mappedBytes() const;
    // Allocated host backing bytes; unmapped logical pages consume no backing.
    size_t committedBytes() const;
    size_t mappingCount() const;
    size_t budgetBytes() const { return budgetBytes_; }
    size_t backingBudgetBytes() const { return backingBudgetBytes_; }
    void clear();

private:
    using BackingPage = std::array<uint8_t, kBackingPageSize>;
    struct Region {
        uint64_t end = 0; // exclusive; checked when mapping is created
        size_t size = 0;
        GuestMemoryPermission permissions = GuestMemoryPermission::None;
        bool threadLocalPage = false;
        // Null entries are logically zero-filled and allocate only on first write.
        std::vector<std::unique_ptr<BackingPage>> pages;
    };
    struct ThreadLocalPage {
        std::array<bool, kThreadLocalRegionsPerPage> used{};
    };

    bool validateRangeLocked(uint64_t address, size_t size,
                             GuestMemoryPermission permission) const;
    bool transferReadLocked(uint64_t address, uint8_t* destination,
                            size_t size) const;
    bool transferWriteLocked(uint64_t address, const uint8_t* source,
                             size_t size);
    bool ensureRangePagesLocked(uint64_t address, size_t size);

    const size_t budgetBytes_;
    const size_t backingBudgetBytes_;
    const uint64_t instanceId_;
    mutable std::shared_mutex mutex_;
    uint64_t lifecycleGeneration_ = 1;
    std::map<uint64_t, Region> regions_;
    std::map<uint64_t, ThreadLocalPage> threadLocalPages_;
    size_t mappedBytes_ = 0;
    size_t committedBytes_ = 0;
};

} // namespace peanuts::cpu
