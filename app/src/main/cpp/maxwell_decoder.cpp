#include "maxwell_decoder.h"

namespace peanuts::maxwell {

DecodeResult decodePushbuffer(const uint32_t* words, size_t wordCount,
                              size_t maxWrites) {
    DecodeResult out;
    if (wordCount != 0 && words == nullptr) {
        out.error = "nullInput";
        return out;
    }
    if (wordCount > 1048576u) {
        out.error = "inputLimitExceeded";
        return out;
    }

    // Do not publish a partial write stream if a later packet is malformed.
    // Consumers can now rely on writes being empty whenever ok is false.
    const auto fail = [&out](const char* error) {
        out.error = error;
        out.writes.clear();
        out.ok = false;
    };

    size_t cursor = 0;
    while (cursor < wordCount) {
        const uint32_t header = words[cursor++];
        const uint8_t opcode = static_cast<uint8_t>(header >> 29u);
        const uint8_t subchannel = static_cast<uint8_t>((header >> 13u) & 0x7u);
        const uint32_t count = (header >> 16u) & 0x1fffu;
        const uint32_t method = (header & 0x1fffu) << 2u;
        ++out.packets;

        if (opcode == static_cast<uint8_t>(PacketType::Immediate)) {
            if (out.writes.size() >= maxWrites) {
                fail("writeLimitExceeded");
                return out;
            }
            out.writes.push_back(
                {subchannel, static_cast<uint16_t>(method), count});
            continue;
        }

        size_t payloadCount = 0;
        if (opcode == static_cast<uint8_t>(PacketType::OneIncrement)) {
            payloadCount = 1;
        } else if (opcode == static_cast<uint8_t>(PacketType::Incrementing) ||
                   opcode == static_cast<uint8_t>(PacketType::NonIncrementing)) {
            if (count == 0) {
                fail("zeroPayloadCount");
                return out;
            }
            payloadCount = count;
        } else {
            fail("unsupportedHeaderOpcode");
            return out;
        }

        if (payloadCount > wordCount - cursor) {
            fail("truncatedPayload");
            return out;
        }
        if (out.writes.size() > maxWrites ||
            payloadCount > maxWrites - out.writes.size()) {
            fail("writeLimitExceeded");
            return out;
        }

        for (size_t i = 0; i < payloadCount; ++i) {
            const uint32_t address =
                opcode == static_cast<uint8_t>(PacketType::Incrementing)
                    ? method + static_cast<uint32_t>(i) * 4u
                    : method;
            if (address > 0x7fffu || (address & 3u) != 0) {
                fail("methodAddressOverflow");
                return out;
            }
            out.writes.push_back(
                {subchannel, static_cast<uint16_t>(address), words[cursor + i]});
        }
        cursor += payloadCount;
    }

    out.ok = true;
    return out;
}

} // namespace peanuts::maxwell
