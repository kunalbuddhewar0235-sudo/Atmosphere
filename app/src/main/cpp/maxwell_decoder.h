#pragma once
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>
#include "peanuts_rust_core_ffi.h"

namespace peanuts::maxwell {
// FIFO_DMA packet opcodes: INC=1, NON_INC=3, IMMD=4, ONE_INC=5.
enum class PacketType : uint8_t {
    Incrementing = 1,
    NonIncrementing = 3,
    Immediate = 4,
    IncrementOnce = 5
};
using MethodWrite = PeanutsMaxwellMethodWrite;
struct DecodeResult {
 bool ok=false;
 std::string error;
 size_t packets=0;
 std::vector<MethodWrite> writes;
};
DecodeResult decodePushbuffer(const uint32_t* words, size_t wordCount, size_t maxWrites=65536);
}
