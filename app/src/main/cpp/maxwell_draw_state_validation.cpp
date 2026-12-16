#include "maxwell_draw_state_validation.h"
#include <algorithm>
#include <limits>
#include <vector>

namespace peanuts::maxwell {
namespace {
uint8_t attributeWidth(uint8_t f) {
    switch (f) {
        case 0x01: return 16;
        case 0x02: return 12;
        case 0x03: case 0x04: return 8;
        case 0x05: return 6;
        case 0x2f: case 0x0a: case 0x33: case 0x30: case 0x31: case 0x0f:
        case 0x12: return 4;
        case 0x13: return 3;
        case 0x32: case 0x18: case 0x1b: return 2;
        case 0x1d: case 0x34: return 1;
        default: return 0;
    }
}
uint32_t decodeIndex(const uint8_t* bytes, uint8_t width) {
    uint32_t value = 0;
    for (uint8_t i = 0; i < width; ++i)
        value |= static_cast<uint32_t>(bytes[i]) << (8u * i);
    return value;
}
}

bool MaxwellDrawStateValidator::build(uint8_t subchannel,
                                      std::vector<DrawStateDiagnostic>& output) {
    error_.clear();
    if (subchannel >= 8) { error_ = "invalidSubchannel"; return false; }
    std::vector<DrawStateDiagnostic> candidate;

    for (size_t drawIndex = 0; drawIndex < state_.drawCount(); ++drawIndex) {
        const auto& draw = state_.drawCommands()[drawIndex];
        if (draw.subchannel != subchannel) continue;

        if (!draw.vertexInput) {
            error_ = "drawVertexInputSnapshotMissing";
            return false;
        }
        const auto& drawAttributes = draw.vertexInput->vertexAttributes;
        const auto& drawStreams = draw.vertexInput->vertexStreams;
        DrawStateDiagnostic item{};
        item.draw = draw;
        bool vertexOk = true;
        bool addressOk = true;
        bool indexOk = true;
        uint32_t minIndex = 0, maxIndex = 0;

        if (draw.indexed) {
            if (draw.indexLimitAddress <= draw.indexGpuAddress || draw.indexElementBytes == 0) {
                indexOk = false;
            } else if (draw.count > kMaximumIndexReadBytes / draw.indexElementBytes) {
                // Never size a temporary host vector directly from an untrusted
                // guest draw count. Reject oversized snapshots before validating
                // mappings or attempting an allocation.
                item.indexReadLimitExceeded = true;
                indexOk = false;
            } else {
                // NVIDIA's class header names LIMIT_ADDRESS but the available
                // evidence does not settle inclusive/exclusive semantics. Keep
                // the strict common range [base, limit).
                item.indexBufferBytes = draw.indexLimitAddress - draw.indexGpuAddress;
                peanuts::gpu::TegraGpuBufferValidation::ValidatedRange mapped{};
                indexOk = buffers_.validateIndexRange(draw.indexGpuAddress, item.indexBufferBytes,
                                                        draw.indexElementBytes, mapped);
            }
            if (indexOk) {
                const uint64_t indexOffset =
                    static_cast<uint64_t>(draw.first) * draw.indexElementBytes;
                const uint64_t readBytes =
                    static_cast<uint64_t>(draw.count) * draw.indexElementBytes;
                if (indexOffset > item.indexBufferBytes ||
                    readBytes > item.indexBufferBytes - indexOffset ||
                    draw.indexGpuAddress > std::numeric_limits<uint64_t>::max() - indexOffset ||
                    readBytes > std::numeric_limits<size_t>::max()) {
                    indexOk = false;
                } else {
                    std::vector<uint8_t> indexData(static_cast<size_t>(readBytes));
                    item.indexValuesReadable = buffers_.readMapped(
                        draw.indexGpuAddress + indexOffset, indexData.data(), indexData.size());
                    if (item.indexValuesReadable) {
                        minIndex = std::numeric_limits<uint32_t>::max();
                        for (uint32_t i = 0; i < draw.count; ++i) {
                            const uint32_t value = decodeIndex(
                                indexData.data() + static_cast<size_t>(i) * draw.indexElementBytes,
                                draw.indexElementBytes);
                            minIndex = std::min(minIndex, value);
                            maxIndex = std::max(maxIndex, value);
                        }
                        item.minimumReferencedVertex = minIndex;
                        item.maximumReferencedVertex = maxIndex;
                    }
                }
            }
            item.indexBufferMapped = indexOk;
        } else {
            item.indexBufferMapped = true;
        }

        for (uint8_t attribute = 0; attribute < 32; ++attribute) {
            const auto& attr = drawAttributes[attribute];
            if (!attr.valid || !attr.active) continue;
            ++item.activeAttributes;
            if (attr.bufferId >= 16) { vertexOk = false; continue; }
            const auto& stream = drawStreams[attr.bufferId];
            const uint8_t width = attributeWidth(attr.componentFormat);
            if (!stream.formatValid || !stream.enabled || !stream.addressValid ||
                !stream.limitValid || stream.limitAddress < stream.address ||
                stream.stride == 0 || width == 0 || attr.numericType < 1 ||
                attr.numericType > 7) {
                vertexOk = false;
                continue;
            }
            if (!stream.perInstanceValid ||
                (stream.perInstance && (!stream.divisorValid || stream.divisor == 0))) {
                vertexOk = false;
                continue;
            }
            if (static_cast<uint32_t>(attr.offset) + width > stream.stride) {
                vertexOk = false;
                continue;
            }

            // Instance-rate streams need instance-count/first-instance bounds;
            // draw records do not yet carry those semantics. Never validate
            // them as if they were per-vertex streams.
            if (stream.perInstance) {
                addressOk = false;
                continue;
            }
            uint64_t firstVertex = draw.first;
            uint64_t vertexCount = draw.count;
            if (draw.indexed) {
                if (!item.indexValuesReadable) {
                    addressOk = false;
                    continue;
                }
                firstVertex = minIndex;
                vertexCount = static_cast<uint64_t>(maxIndex) - minIndex + 1u;
            }
            peanuts::gpu::TegraGpuBufferValidation::ValidatedRange mapped{};
            if (!buffers_.validateVertexFetch(stream.address, firstVertex, vertexCount,
                                              stream.stride, attr.offset, width, mapped)) {
                addressOk = false;
                continue;
            }
            const uint64_t lastVertex = firstVertex + vertexCount - 1u;
            if (lastVertex < firstVertex ||
                lastVertex > (std::numeric_limits<uint64_t>::max() - attr.offset - width + 1u) / stream.stride) {
                addressOk = false;
                continue;
            }
            const uint64_t lastByteOffset =
                lastVertex * stream.stride + attr.offset + width - 1u;
            if (stream.address > std::numeric_limits<uint64_t>::max() - lastByteOffset ||
                stream.address + lastByteOffset > stream.limitAddress) {
                addressOk = false;
                continue;
            }
            ++item.validatedVertexStreams;
        }
        item.vertexBindingsComplete = vertexOk && item.activeAttributes > 0;
        item.vertexFetchRangesValidated = item.vertexBindingsComplete && addressOk &&
                                          item.validatedVertexStreams > 0 &&
                                          (!draw.indexed || item.indexValuesReadable);
        item.allReferencedAddressesMapped = item.vertexFetchRangesValidated &&
                                            (!draw.indexed || item.indexBufferMapped);
        if (!item.vertexBindingsComplete) item.status = "incompleteOrUnsupportedVertexBindings";
        else if (item.indexReadLimitExceeded)
            item.status = "indexReadLimitExceeded";
        else if (draw.indexed && !item.indexValuesReadable)
            item.status = "indexedVertexValuesUnavailable";
        else if (!addressOk) item.status = "vertexFetchRangeNotMapped";
        else if (!item.indexBufferMapped) item.status = "indexBufferRangeNotMapped";
        else item.status = "vertexFetchRangesValidated";
        candidate.push_back(item);
    }

    if (candidate.empty()) { error_ = "noDrawsForSubchannel"; return false; }
    output.swap(candidate);
    return true;
}

} // namespace peanuts::maxwell
