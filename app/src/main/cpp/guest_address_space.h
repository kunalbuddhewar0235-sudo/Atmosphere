#pragma once

#include <cstddef>
#include <cstdint>

namespace peanuts::cpu {

// Guest CPU virtual memory interface consumed by the A64 execution backend.
// Implementations own process isolation and permission/lifetime validation.
class GuestAddressSpace {
public:
    virtual ~GuestAddressSpace() = default;
    virtual bool read(uint64_t address, uint8_t* destination, size_t size) = 0;
    virtual bool write(uint64_t address, const uint8_t* source, size_t size) = 0;
    virtual bool fetchCode(uint64_t address, uint32_t& instruction) = 0;
};

} // namespace peanuts::cpu
