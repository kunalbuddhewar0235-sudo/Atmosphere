#pragma once

#include <cstddef>
#include <cstdint>

namespace peanuts::cpu {

enum class GuestCompareWriteResult : uint8_t {
    Exchanged,
    Mismatch,
    InvalidRange,
};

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
};

} // namespace peanuts::cpu
