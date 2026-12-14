#include "maxwell_decoder.h"

namespace peanuts::maxwell {

DecodeResult decodePushbuffer(const uint32_t* words, size_t wordCount, size_t maxWrites) {
    DecodeResult out;
    const auto fail = [&out](const char* error) {
        // Never expose a partially decoded command stream to a downstream
        // state mutator. The packet count remains useful diagnostic context.
        out.ok = false;
        out.error = error;
        out.writes.clear();
        return out;
    };

    if (wordCount != 0 && words == nullptr) return fail("nullInput");
    if (wordCount > 1048576u) return fail("inputLimitExceeded");

    size_t cursor = 0;
    while (cursor < wordCount) {
        const uint32_t header = words[cursor++];
        const uint8_t opcode = static_cast<uint8_t>(header >> 29);
        const uint8_t subchannel = static_cast<uint8_t>((header >> 13) & 0x7u);
        const uint32_t count = (header >> 16) & 0x1fffu;
        const uint32_t method = (header & 0x1fffu) << 2;
        ++out.packets;

        if (opcode == static_cast<uint8_t>(PacketType::Immediate)) {
            if (out.writes.size() >= maxWrites)
                return fail("writeLimitExceeded");
            out.writes.push_back({subchannel, static_cast<uint16_t>(method), count});
            continue;
        }

        size_t payloadCount = 0;
        if (opcode == static_cast<uint8_t>(PacketType::OneIncrement)) {
            payloadCount = 1;
        } else if (opcode == static_cast<uint8_t>(PacketType::Incrementing) ||
                   opcode == static_cast<uint8_t>(PacketType::NonIncrementing)) {
            if (count == 0) return fail("zeroPayloadCount");
            payloadCount = count;
        } else {
            return fail("unsupportedHeaderOpcode");
        }

        if (payloadCount > wordCount - cursor)
            return fail("truncatedPayload");
        if (out.writes.size() > maxWrites ||
            payloadCount > maxWrites - out.writes.size())
            return fail("writeLimitExceeded");

        for (size_t i = 0; i < payloadCount; ++i) {
            const uint32_t address =
                opcode == static_cast<uint8_t>(PacketType::Incrementing)
                    ? method + static_cast<uint32_t>(i) * 4u
                    : method;
            if (address > 0x7fffu || (address & 3u) != 0)
                return fail("methodAddressOverflow");
            out.writes.push_back(
                {subchannel, static_cast<uint16_t>(address), words[cursor + i]});
        }
        cursor += payloadCount;
    }

    out.ok = true;
    return out;
}

} // namespace peanuts::maxwell
