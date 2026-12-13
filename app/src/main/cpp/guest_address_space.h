#pragma once

#include <cstddef>
#include <cstdint>

namespace peanuts::cpu {

enum class GuestCompareWriteResult : uint8_t {
    Exchanged,
    Mismatch,
    InvalidRange,
};

// Atmosphere ARM64 ThreadLocalRegion layout. The kernel allocates 0x200 bytes
// per user thread; TPIDRRO_EL0 points to its base and thread_handle is at 0x110.
struct GuestThreadLocalRegionLayout {
    static constexpr size_t Size = 0x200;
    static constexpr size_t DisableCountOffset = 0x100;
    static constexpr size_t InterruptFlagOffset = 0x102;
    static constexpr size_t CacheMaintenanceFlagOffset = 0x104;
    static constexpr size_t ThreadCpuTimeOffset = 0x108;
    static constexpr size_t ThreadHandleOffset = 0x110;
};
static_assert(GuestThreadLocalRegionLayout::ThreadHandleOffset +
              sizeof(uint32_t) <= GuestThreadLocalRegionLayout::Size);

// Guest CPU virtual memory interface consumed by the A64 execution backend.
// Implementations own process isolation and permission/lifetime validation.
class GuestAddressSpace {
public:
    virtual ~GuestAddressSpace() = default;
    virtual bool read(uint64_t address, uint8_t* destination, size_t size) = 0;
    virtual bool write(uint64_t address, const uint8_t* source, size_t size) = 0;
    // Validate an output range without modifying guest memory. The default is
    // fail-closed for address-space implementations that cannot prove writes.
    virtual bool validateWrite(uint64_t, size_t) const { return false; }
    // Atomically compare and replace up to 16 bytes under the address-space lock.
    virtual GuestCompareWriteResult compareWrite(uint64_t address,
        const uint8_t* expected, const uint8_t* desired, size_t size) = 0;
    virtual bool fetchCode(uint64_t address, uint32_t& instruction) = 0;

    // Optional host-side per-thread TLR mapping. Implementations that cannot
    // provide a stable writable guest VA fail closed; this is not a Horizon
    // page-table or physical-page allocator.
    virtual bool allocateThreadLocalRegion(uint64_t& outAddress) {
        outAddress = 0;
        return false;
    }
    virtual bool releaseThreadLocalRegion(uint64_t) { return false; }

    // Host-side identity for teardown bookkeeping. The default is object
    // identity; address spaces with in-place reset should also advance their
    // lifecycle generation so stale cleanup cannot target newly reused VAs.
    virtual uint64_t lifecycleIdentity() const {
        return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(this));
    }
    virtual uint64_t lifecycleGeneration() const { return 1; }
};

} // namespace peanuts::cpu
