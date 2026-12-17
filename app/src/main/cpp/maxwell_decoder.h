#pragma once
#include <cstddef>
#include <cstdint>
#include <string>
#include <vector>

namespace peanuts::maxwell {
// FIFO_DMA packet opcodes: INC=1, NON_INC=3, IMMD=4, ONE_INC=5.
enum class PacketType : uint8_t {
    Incrementing = 1,
    NonIncrementing = 3,
    Immediate = 4,
    IncrementOnce = 5
};
struct MethodWrite { uint8_t subchannel; uint16_t method; uint32_t value; };
struct DecodeResult {
 bool ok=false;
 std::string error;
 size_t packets=0;
 std::vector<MethodWrite> writes;
};
DecodeResult decodePushbuffer(const uint32_t* words, size_t wordCount, size_t maxWrites=65536);
}
