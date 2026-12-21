#pragma once

#include "mapped_guest_address_space.h"

#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::runtime {

struct StaticElfLoadResult {
    uint64_t entryPoint = 0;
    uint64_t stackPointer = 0;
    size_t segmentCount = 0;
    size_t mappedImageBytes = 0;
};

// Static ELF64/AArch64 ET_EXEC loading uses the Rust core for all format,
// bounds, segment and stack planning. This C++ adapter only materializes the
// validated mapping plan into the existing Dynarmic-owned address space. It is
// not an NRO/NSO loader, dynamic linker or Horizon process loader.
bool loadStaticElf64Aarch64(const uint8_t* image, size_t imageSize,
                            peanuts::cpu::MappedGuestAddressSpace& memory,
                            StaticElfLoadResult& result,
                            std::string* error = nullptr);

} // namespace peanuts::runtime
