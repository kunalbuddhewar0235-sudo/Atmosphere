#include "maxwell_command_stream.h"
#include <limits>
#include <utility>
#include <vector>

namespace peanuts::maxwell {

bool decodeMappedPushbuffer(
    const peanuts::gpu::TegraGpuBufferValidation& buffers,
    uint64_t guestGpuVa,
    size_t wordCount,
    DecodeResult& output,
    std::string& error,
    size_t maxWords,
    size_t maxWrites) {
    error.clear();
    output = {};
    if (wordCount == 0) {
        error = "emptyCommandList";
        return false;
    }
    if (maxWords == 0 || wordCount > maxWords) {
        error = "commandWordLimitExceeded";
        return false;
    }
    if (wordCount > std::numeric_limits<size_t>::max() / sizeof(uint32_t)) {
        error = "commandListSizeOverflow";
        return false;
    }

    const size_t byteCount = wordCount * sizeof(uint32_t);
    peanuts::gpu::TegraGpuBufferValidation::ValidatedRange range{};
    if (!buffers.validateCommandList(guestGpuVa, static_cast<uint64_t>(wordCount), range)) {
        error = buffers.error();
        return false;
    }

    std::vector<uint8_t> bytes(byteCount);
    if (!buffers.readMapped(guestGpuVa, bytes.data(), bytes.size())) {
        error = buffers.error();
        return false;
    }

    // Pushbuffer payload words are little-endian. Decode explicitly rather
    // than depending on the host CPU's byte order.
    std::vector<uint32_t> words(wordCount);
    for (size_t i = 0; i < wordCount; ++i) {
        const size_t offset = i * sizeof(uint32_t);
        words[i] = static_cast<uint32_t>(bytes[offset]) |
                   (static_cast<uint32_t>(bytes[offset + 1]) << 8u) |
                   (static_cast<uint32_t>(bytes[offset + 2]) << 16u) |
                   (static_cast<uint32_t>(bytes[offset + 3]) << 24u);
    }

    DecodeResult candidate = decodePushbuffer(words.data(), words.size(), maxWrites);
    output = std::move(candidate);
    if (!output.ok) {
        error = output.error;
        return false;
    }
    return true;
}

} // namespace peanuts::maxwell
