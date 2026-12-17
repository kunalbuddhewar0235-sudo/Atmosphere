#include "maxwell_decoder.h"
#include <algorithm>
#include <new>

namespace peanuts::maxwell {

DecodeResult decodePushbuffer(const uint32_t* words, size_t wordCount,
                              size_t maxWrites) {
    DecodeResult result;
    if (wordCount != 0 && words == nullptr) {
        result.error = "nullInput";
        return result;
    }
    if (wordCount > 1048576u) {
        result.error = "inputLimitExceeded";
        return result;
    }

    // Decode into private candidate storage. A malformed trailing packet must
    // never expose a valid-looking prefix to register-state or Vulkan consumers.
    std::vector<MethodWrite> candidateWrites;
    // Every emitted write consumes at least one input word. Reserve once at
    // the proven input/write ceiling to avoid repeated growth on Android.
    try {
        candidateWrites.reserve(std::min(wordCount, maxWrites));
    } catch (const std::bad_alloc&) {
        result.error = "allocationFailure";
        return result;
    }
    size_t cursor = 0;
    while (cursor < wordCount) {
        const uint32_t header = words[cursor++];
        const uint8_t opcode = static_cast<uint8_t>(header >> 29u);
        const uint8_t subchannel =
            static_cast<uint8_t>((header >> 13u) & 0x7u);
        const uint32_t count = (header >> 16u) & 0x1FFFu;
        const uint32_t method = (header & 0x1FFFu) << 2u;
        ++result.packets;

        if (opcode == static_cast<uint8_t>(PacketType::Immediate)) {
            if (candidateWrites.size() >= maxWrites) {
                result.error = "writeLimitExceeded";
                return result;
            }
            candidateWrites.push_back({
                subchannel, static_cast<uint16_t>(method), count});
            continue;
        }

        // Maxwell FIFO_DMA opcodes follow the hardware packet formats:
        // 1 = incrementing, 3 = non-incrementing, 5 = increment-once.
        // Both non-immediate packet types consume exactly COUNT payload words.
        size_t payloadCount = 0;
        if (opcode == static_cast<uint8_t>(PacketType::Incrementing) ||
            opcode == static_cast<uint8_t>(PacketType::NonIncrementing) ||
            opcode == static_cast<uint8_t>(PacketType::IncrementOnce)) {
            if (count == 0) {
                result.error = "zeroPayloadCount";
                return result;
            }
            payloadCount = count;
        } else {
            result.error = "unsupportedHeaderOpcode";
            return result;
        }

        if (payloadCount > wordCount - cursor) {
            result.error = "truncatedPayload";
            return result;
        }
        if (candidateWrites.size() > maxWrites ||
            payloadCount > maxWrites - candidateWrites.size()) {
            result.error = "writeLimitExceeded";
            return result;
        }

        for (size_t i = 0; i < payloadCount; ++i) {
            uint64_t address = method;
            if (opcode == static_cast<uint8_t>(PacketType::Incrementing)) {
                address += static_cast<uint64_t>(i) * 4u;
            } else if (opcode == static_cast<uint8_t>(PacketType::IncrementOnce) &&
                       i != 0) {
                // ONE_INC advances after its first method, then behaves as
                // NON_INC for all remaining payload words.
                address += 4u;
            }
            if (address > 0x7FFFu || (address & 3u) != 0) {
                result.error = "methodAddressOverflow";
                return result;
            }
            candidateWrites.push_back({
                subchannel, static_cast<uint16_t>(address), words[cursor + i]});
        }
        cursor += payloadCount;
    }

    result.writes.swap(candidateWrites);
    result.ok = true;
    return result;
}

} // namespace peanuts::maxwell
