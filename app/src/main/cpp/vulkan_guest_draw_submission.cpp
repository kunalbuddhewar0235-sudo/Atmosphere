#include "vulkan_guest_draw_submission.h"
#include "peanuts_rust_core_ffi.h"
#include <atomic>
#include <cstring>
#include <exception>
#include <limits>
#include <new>
#include <utility>

namespace peanuts::vulkan {
namespace {
constexpr uint32_t kGraphicsBatchAbiVersion = 1;
constexpr uint32_t kGraphicsDrawPayloadVersion = 1;
constexpr uint32_t kGraphicsOpcodeValidatedDraw = 1;
constexpr size_t kGraphicsBatchMaximumBytes = 16u * 1024u * 1024u;
constexpr size_t kMaximumVertexBindings = 16;
constexpr size_t kMaximumVertexAttributes = 32;
std::atomic<uint64_t> g_nextGraphicsBatchSequence{1};

bool checkedAddSize(size_t left, size_t right, size_t& output) {
    if (right > std::numeric_limits<size_t>::max() - left) return false;
    output = left + right;
    return true;
}

bool checkedMultiplySize(size_t left, size_t right, size_t& output) {
    if (left != 0 && right > std::numeric_limits<size_t>::max() / left) return false;
    output = left * right;
    return true;
}

// Serialize the already-validated Maxwell draw descriptions into the v1 flat
// batch and synchronously pass the complete buffer through Rust's validator.
// No guest payload bytes or Vulkan handles cross this boundary.
bool validateGraphicsDrawBatch(
    const std::vector<peanuts::maxwell::GuestDrawCandidate>& draws,
    GuestPushbufferSubmissionReport& report,
    std::string& error) {
    error.clear();
    if (draws.empty() || draws.size() > kMaximumGuestDrawBatchSize) {
        error = "graphicsBatchPacketCountOutOfRange";
        return false;
    }

    size_t packetTableBytes = 0;
    size_t totalBytes = 0;
    if (!checkedMultiplySize(draws.size(), sizeof(PeanutsGraphicsCommandPacket),
                             packetTableBytes) ||
        !checkedAddSize(sizeof(PeanutsGraphicsBatchHeader), packetTableBytes,
                        totalBytes)) {
        error = "graphicsBatchSizeOverflow";
        return false;
    }

    for (const auto& draw : draws) {
        const auto& description = draw.description;
        if (description.bindings.size() > kMaximumVertexBindings ||
            description.attributes.size() > kMaximumVertexAttributes) {
            error = "graphicsDrawDescriptorCountOutOfRange";
            return false;
        }
        size_t bindingBytes = 0;
        size_t attributeBytes = 0;
        size_t payloadBytes = sizeof(PeanutsGraphicsDrawPayloadHeader);
        if (!checkedMultiplySize(description.bindings.size(),
                                 sizeof(PeanutsGraphicsVertexBindingPayload),
                                 bindingBytes) ||
            !checkedMultiplySize(description.attributes.size(),
                                 sizeof(PeanutsGraphicsVertexAttributePayload),
                                 attributeBytes) ||
            !checkedAddSize(payloadBytes, bindingBytes, payloadBytes) ||
            !checkedAddSize(payloadBytes, attributeBytes, payloadBytes) ||
            !checkedAddSize(totalBytes, payloadBytes, totalBytes) ||
            totalBytes > kGraphicsBatchMaximumBytes ||
            totalBytes > std::numeric_limits<uint32_t>::max()) {
            error = "graphicsBatchSizeOutOfRange";
            return false;
        }
    }

    std::vector<uint8_t> bytes(totalBytes, 0);
    const uint64_t sequence =
        g_nextGraphicsBatchSequence.fetch_add(1, std::memory_order_relaxed);
    const PeanutsGraphicsBatchHeader batchHeader{
        kGraphicsBatchAbiVersion,
        static_cast<uint32_t>(sizeof(PeanutsGraphicsBatchHeader)),
        static_cast<uint32_t>(totalBytes),
        static_cast<uint32_t>(draws.size()),
        sequence
    };
    std::memcpy(bytes.data(), &batchHeader, sizeof(batchHeader));

    size_t payloadCursor = sizeof(PeanutsGraphicsBatchHeader) + packetTableBytes;
    for (size_t index = 0; index < draws.size(); ++index) {
        const auto& draw = draws[index];
        const auto& description = draw.description;
        const size_t bindingBytes =
            description.bindings.size() * sizeof(PeanutsGraphicsVertexBindingPayload);
        const size_t attributeBytes =
            description.attributes.size() * sizeof(PeanutsGraphicsVertexAttributePayload);
        const size_t payloadBytes =
            sizeof(PeanutsGraphicsDrawPayloadHeader) + bindingBytes + attributeBytes;

        const PeanutsGraphicsCommandPacket packet{
            kGraphicsOpcodeValidatedDraw,
            0,
            static_cast<uint32_t>(payloadCursor),
            static_cast<uint32_t>(payloadBytes)
        };
        const size_t packetOffset =
            sizeof(PeanutsGraphicsBatchHeader) +
            index * sizeof(PeanutsGraphicsCommandPacket);
        std::memcpy(bytes.data() + packetOffset, &packet, sizeof(packet));

        const PeanutsGraphicsDrawPayloadHeader drawHeader{
            kGraphicsDrawPayloadVersion,
            static_cast<uint32_t>(draw.subchannel),
            static_cast<uint32_t>(description.topology),
            description.rawMaxwellTopology,
            description.indexed ? 1u : 0u,
            description.firstVertexOrIndex,
            description.elementCount,
            description.indexElementBytes,
            static_cast<uint32_t>(description.bindings.size()),
            static_cast<uint32_t>(description.attributes.size()),
            description.indexGpuAddress,
            description.indexRequiredBytes,
            description.compatibilityKey
        };
        size_t cursor = payloadCursor;
        std::memcpy(bytes.data() + cursor, &drawHeader, sizeof(drawHeader));
        cursor += sizeof(drawHeader);

        for (const auto& binding : description.bindings) {
            const PeanutsGraphicsVertexBindingPayload payload{
                binding.bufferId,
                binding.strideBytes,
                binding.instanced ? 1u : 0u,
                binding.divisor,
                binding.gpuAddress,
                binding.requiredBytes
            };
            std::memcpy(bytes.data() + cursor, &payload, sizeof(payload));
            cursor += sizeof(payload);
        }
        for (const auto& attribute : description.attributes) {
            const PeanutsGraphicsVertexAttributePayload payload{
                attribute.attributeIndex,
                attribute.bufferId,
                attribute.offsetBytes,
                static_cast<uint32_t>(attribute.backendFormat),
                attribute.rawComponentFormat,
                attribute.rawNumericType,
                attribute.byteWidth,
                attribute.swapRedBlue ? 1u : 0u
            };
            std::memcpy(bytes.data() + cursor, &payload, sizeof(payload));
            cursor += sizeof(payload);
        }
        payloadCursor = cursor;
    }

    if (payloadCursor != totalBytes) {
        error = "graphicsBatchSerializationLengthMismatch";
        return false;
    }

    PeanutsGraphicsBatchValidation validation{};
    const int32_t status = peanuts_graphics_validate_submission_batch(
        bytes.data(), bytes.size(), &validation);
    if (status != 0) {
        error = "rustGraphicsBatchValidationStatus:" + std::to_string(status);
        return false;
    }
    if (validation.valid != 1 ||
        validation.abi_version != kGraphicsBatchAbiVersion ||
        validation.packet_count != static_cast<uint32_t>(draws.size()) ||
        validation.total_bytes != static_cast<uint32_t>(totalBytes) ||
        validation.frame_sequence != sequence) {
        error = "rustGraphicsBatchValidationMetadataMismatch";
        return false;
    }

    report.graphicsBatchValidated = true;
    report.graphicsBatchPacketCount = validation.packet_count;
    report.graphicsBatchBytes = validation.total_bytes;
    report.graphicsBatchSequence = validation.frame_sequence;
    return true;
}
} // namespace

bool recordGuestPushbufferDraws(
    peanuts::runtime::GuestDrawRuntime& guestRuntime,
    uint64_t guestGpuVa, size_t wordCount,
    GuestBufferCache& cache,
    VkCommandBuffer commandBuffer,
    const GuestDrawPipelineResolver& resolvePipeline,
    bool indexUint8Supported,
    GuestPushbufferSubmissionReport& output,
    std::string& error) {
    error.clear();
    GuestPushbufferSubmissionReport candidate{};
    const auto fail = [&](const std::string& reason) {
        candidate.error = reason;
        candidate.commandBufferMayContainPartialCommands =
            candidate.recordedDraws != 0;
        error = candidate.error;
        output = std::move(candidate);
        return false;
    };

    if (commandBuffer == VK_NULL_HANDLE)
        return fail("invalidGuestDrawCommandBuffer");
    if (!resolvePipeline)
        return fail("missingGuestDrawPipelineResolver");

    try {
        if (!guestRuntime.processPushbuffer(guestGpuVa, wordCount,
                                            candidate.command)) {
            return fail(candidate.command.error.empty()
                ? "guestPushbufferProcessingFailed" : candidate.command.error);
        }
        if (candidate.command.draws.empty())
            return fail("guestPushbufferContainsNoDraws");

        for (size_t i = 0; i < candidate.command.draws.size(); ++i) {
            const auto& description = candidate.command.draws[i].description;
            if (!description.readyForVulkanPipeline) {
                const std::string reason = description.status.empty()
                    ? "drawDescriptionNotReadyForVulkanPipeline"
                    : description.status;
                return fail("draw[" + std::to_string(i) + "]: " + reason);
            }
        }

        // Reject malformed or oversized serialized descriptors before any
        // guest buffer upload, lease acquisition, pipeline lookup or Vulkan cmd.
        std::string graphicsBatchError;
        if (!validateGraphicsDrawBatch(candidate.command.draws, candidate,
                                       graphicsBatchError)) {
            return fail(graphicsBatchError.empty()
                ? "graphicsBatchValidationFailed" : graphicsBatchError);
        }

        std::vector<AcquiredGuestDraw> acquired;
        if (!acquireGuestDrawBatchResources(
                guestRuntime, candidate.command.draws, cache,
                indexUint8Supported, acquired, error)) {
            return fail(error.empty()
                ? "guestDrawBatchResourceAcquisitionFailed" : error);
        }
        if (acquired.size() != candidate.command.draws.size())
            return fail("guestDrawBatchResourceCountMismatch");

        std::vector<VkPipeline> pipelines;
        pipelines.reserve(candidate.command.draws.size());
        for (size_t i = 0; i < candidate.command.draws.size(); ++i) {
            VkPipeline pipeline = VK_NULL_HANDLE;
            std::string pipelineError;
            bool resolved = false;
            try {
                resolved = resolvePipeline(
                    candidate.command.draws[i].description,
                    pipeline, pipelineError);
            } catch (const std::exception& exception) {
                pipelineError = exception.what();
            } catch (...) {
                pipelineError = "unknownPipelineResolverException";
            }
            if (!resolved || pipeline == VK_NULL_HANDLE) {
                return fail("draw[" + std::to_string(i) + "]: " +
                    (pipelineError.empty()
                        ? "guestDrawPipelineUnavailable" : pipelineError));
            }
            pipelines.push_back(pipeline);
        }

        // Allocate report storage before issuing any Vulkan commands so host
        // allocation failure cannot orphan a successfully recorded draw.
        candidate.draws.reserve(acquired.size());
        for (size_t i = 0; i < acquired.size(); ++i) {
            DrawRecordingReport drawReport{};
            std::string recordError;
            if (!recordValidatedDraw(
                    commandBuffer, pipelines[i],
                    candidate.command.draws[i].description,
                    acquired[i].resources, drawReport)) {
                candidate.draws.push_back(std::move(drawReport));
                return fail("draw[" + std::to_string(i) + "]: " +
                    (candidate.draws.back().error.empty()
                        ? "guestDrawRecordingFailed"
                        : candidate.draws.back().error));
            }
            candidate.draws.push_back(std::move(drawReport));
            ++candidate.recordedDraws;
        }

        candidate.complete = true;
        candidate.commandBufferMayContainPartialCommands = false;
        output = std::move(candidate);
        return true;
    } catch (const std::bad_alloc&) {
        return fail("guestPushbufferSubmissionAllocationFailed");
    } catch (const std::exception& exception) {
        return fail(std::string("guestPushbufferSubmissionException:") +
                    exception.what());
    } catch (...) {
        return fail("guestPushbufferSubmissionUnknownException");
    }
}

bool recordAuthenticatedTitlePushbufferDraws(
    uint64_t titleSessionHandle,
    uint64_t pushbufferGpuVa, size_t wordCount,
    GuestBufferCache& cache,
    VkCommandBuffer commandBuffer,
    const GuestDrawPipelineResolver& resolvePipeline,
    bool indexUint8Supported,
    GuestPushbufferSubmissionReport& output,
    std::string& error) {
    error.clear();
    peanuts::runtime::GuestDrawRuntime guestRuntime;
    if (!guestRuntime.initializeForAuthenticatedTitleSession(
            titleSessionHandle, error)) {
        output = {};
        output.error = error.empty()
            ? "authenticatedTitleDrawRuntimeInitializationFailed" : error;
        return false;
    }
    return recordGuestPushbufferDraws(
        guestRuntime, pushbufferGpuVa, wordCount, cache, commandBuffer,
        resolvePipeline, indexUint8Supported, output, error);
}

void markGuestPushbufferSubmissionUsed(
    GuestBufferCache& cache,
    const GuestPushbufferSubmissionReport& report,
    uint64_t submissionSerial) {
    std::vector<GuestBufferLease> leases;
    try {
        size_t leaseCount = 0;
        for (const auto& draw : report.draws) {
            if (draw.retainedBufferLeases.size() >
                std::numeric_limits<size_t>::max() - leaseCount) {
                throw std::bad_alloc();
            }
            leaseCount += draw.retainedBufferLeases.size();
        }
        leases.reserve(leaseCount);
        for (const auto& draw : report.draws) {
            leases.insert(leases.end(), draw.retainedBufferLeases.begin(),
                          draw.retainedBufferLeases.end());
        }
    } catch (const std::bad_alloc&) {
        // Preserve per-draw C++ lease tracking as a safe fallback if the
        // aggregate batch cannot be materialized.
        for (const auto& draw : report.draws)
            markDrawSubmissionUsed(cache, draw, submissionSerial);
        return;
    }

    std::string error;
    if (!cache.markSubmissionUsed(leases, submissionSerial, error)) {
        // Keep C++ submission serials on every lease even when Rust rejects
        // its optional second-layer bookkeeping.
        for (const auto& lease : leases) cache.markUsed(lease, submissionSerial);
    }
}

} // namespace peanuts::vulkan
