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

    // Every emitted method write consumes at least one input word, so this is
    // the exact upper bound for caller-owned output storage. Rust performs a
    // full validation/count pass before writing, preserving transactional
    // failure behavior without allocating an intermediate Rust Vec.
    const size_t outputCapacity = std::min(wordCount, maxWrites);
    std::vector<MethodWrite> candidateWrites;
    try {
        candidateWrites.resize(outputCapacity);
    } catch (const std::bad_alloc&) {
        result.error = "allocationFailure";
        return result;
    }

    size_t writeCount = 0;
    size_t packetCount = 0;
    const int32_t status = peanuts_maxwell_decode_pushbuffer(
        words, wordCount, maxWrites, candidateWrites.data(),
        candidateWrites.size(), &writeCount, &packetCount);
    result.packets = packetCount;

    if (status != PEANUTS_MAXWELL_DECODE_OK) {
        switch (status) {
            case PEANUTS_MAXWELL_DECODE_NULL_INPUT:
                result.error = "nullInput";
                break;
            case PEANUTS_MAXWELL_DECODE_INPUT_LIMIT_EXCEEDED:
                result.error = "inputLimitExceeded";
                break;
            case PEANUTS_MAXWELL_DECODE_WRITE_LIMIT_EXCEEDED:
                result.error = "writeLimitExceeded";
                break;
            case PEANUTS_MAXWELL_DECODE_ZERO_PAYLOAD_COUNT:
                result.error = "zeroPayloadCount";
                break;
            case PEANUTS_MAXWELL_DECODE_UNSUPPORTED_HEADER_OPCODE:
                result.error = "unsupportedHeaderOpcode";
                break;
            case PEANUTS_MAXWELL_DECODE_TRUNCATED_PAYLOAD:
                result.error = "truncatedPayload";
                break;
            case PEANUTS_MAXWELL_DECODE_METHOD_ADDRESS_OVERFLOW:
                result.error = "methodAddressOverflow";
                break;
            case PEANUTS_MAXWELL_DECODE_OUTPUT_BUFFER_TOO_SMALL:
                result.error = "outputBufferTooSmall";
                break;
            case PEANUTS_MAXWELL_DECODE_INVALID_OUTPUT:
                result.error = "rustDecoderInvalidOutput";
                break;
            default:
                result.error = "rustDecoderStatus:" + std::to_string(status);
                break;
        }
        return result;
    }

    if (writeCount > candidateWrites.size()) {
        result.error = "rustDecoderOutputCountOutOfRange";
        return result;
    }
    candidateWrites.resize(writeCount);
    result.writes.swap(candidateWrites);
    result.ok = true;
    return result;
}

} // namespace peanuts::maxwell
