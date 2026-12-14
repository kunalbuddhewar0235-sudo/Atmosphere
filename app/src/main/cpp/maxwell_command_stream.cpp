#include "maxwell_command_stream.h"
#include <limits>
#include <new>
#include <utility>
#include <vector>

namespace peanuts::maxwell {

bool decodeMappedPushbuffer(
    peanuts::gpu::TegraGpuBufferValidation& buffers,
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
    // The decoder has a hard protocol-independent safety ceiling. A caller
    // may lower maxWords, but must never raise this absolute allocation bound.
    constexpr size_t kAbsoluteMaximumWords = 1048576u;
    if (maxWords == 0 || wordCount > maxWords ||
        wordCount > kAbsoluteMaximumWords) {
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

    try {
        // Store guest bytes directly in the final word buffer, then normalize
        // each word from little-endian in place. This avoids holding a second
        // wordCount*4 byte vector during command ingestion on memory-constrained
        // Android devices.
        std::vector<uint32_t> words(wordCount);
        auto* const rawBytes = reinterpret_cast<uint8_t*>(words.data());

        // Read through the exact mapping snapshot returned by validation.
        // Resolving the same VA a second time could silently consume a remapped
        // allocation if the guest GPU address space changed between operations.
        if (!buffers.readResolvedMapping(range.mapping, rawBytes, byteCount)) {
            error = buffers.error();
            return false;
        }

        // Pushbuffer payload words are little-endian. Decode explicitly rather
        // than depending on the host CPU's byte order. Each store overwrites
        // only the four input bytes already consumed for that same word.
        for (size_t i = 0; i < wordCount; ++i) {
            const size_t offset = i * sizeof(uint32_t);
            const uint32_t word =
                static_cast<uint32_t>(rawBytes[offset]) |
                (static_cast<uint32_t>(rawBytes[offset + 1]) << 8u) |
                (static_cast<uint32_t>(rawBytes[offset + 2]) << 16u) |
                (static_cast<uint32_t>(rawBytes[offset + 3]) << 24u);
            words[i] = word;
        }

        DecodeResult candidate =
            decodePushbuffer(words.data(), words.size(), maxWrites);
        output = std::move(candidate);
        if (!output.ok) {
            error = output.error;
            return false;
        }
        return true;
    } catch (const std::bad_alloc&) {
        error = "commandListAllocationFailed";
        output = {};
        return false;
    }
}

} // namespace peanuts::maxwell
