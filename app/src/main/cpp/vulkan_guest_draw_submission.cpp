#include "vulkan_guest_draw_submission.h"
#include <exception>
#include <new>
#include <utility>

namespace peanuts::vulkan {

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

void markGuestPushbufferSubmissionUsed(
    GuestBufferCache& cache,
    const GuestPushbufferSubmissionReport& report,
    uint64_t submissionSerial) {
    for (const auto& draw : report.draws)
        markDrawSubmissionUsed(cache, draw, submissionSerial);
}

} // namespace peanuts::vulkan
