#pragma once

#include "guest_address_space.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <map>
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
    static constexpr size_t kDefaultBudgetBytes = size_t{4} * 1024u * 1024u * 1024u;
    static constexpr size_t kThreadLocalPageSize = 0x1000;
    static constexpr size_t kThreadLocalRegionsPerPage =
        kThreadLocalPageSize / GuestThreadLocalRegionLayout::Size;
    static constexpr uint64_t kThreadLocalArenaTop = 0x0000007FFF000000ull;
    static constexpr uint64_t kThreadLocalArenaFloor = 0x0000007000000000ull;
    static_assert(kThreadLocalRegionsPerPage == 8);

    explicit MappedGuestAddressSpace(size_t budgetBytes = kDefaultBudgetBytes);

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

    size_t mappedBytes() const;
    size_t mappingCount() const;
    size_t budgetBytes() const { return budgetBytes_; }
    void clear();

private:
    struct Region {
        uint64_t end = 0; // exclusive; checked when mapping is created
        GuestMemoryPermission permissions = GuestMemoryPermission::None;
        bool threadLocalPage = false;
        std::vector<uint8_t> bytes;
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

    const size_t budgetBytes_;
    mutable std::shared_mutex mutex_;
    std::map<uint64_t, Region> regions_;
    std::map<uint64_t, ThreadLocalPage> threadLocalPages_;
    size_t mappedBytes_ = 0;
};

} // namespace peanuts::cpu
