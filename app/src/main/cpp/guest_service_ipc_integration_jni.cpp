#include "guest_process_executor.h"
#include "guest_process_scheduler.h"
#include "mapped_guest_address_space.h"

#include <jni.h>
#include <array>
#include <cstdint>
#include <memory>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>

namespace {
using peanuts::cpu::A64ThreadState;
using peanuts::cpu::GuestMemoryPermission;
using peanuts::cpu::MappedGuestAddressSpace;
using peanuts::runtime::GuestProcessExecutor;
using peanuts::runtime::GuestRoundRobinScheduler;

class DiagnosticEchoEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t* request, size_t requestSize,
                  std::vector<uint8_t>& reply) override {
        ++calls;
        if (request == nullptr || requestSize != 0x1000 || request[0] != 0x10 ||
            request[2] != 0x30 || request[3] != 0x40)
            return false;
        reply = {
            static_cast<uint8_t>(request[0] + 0x40),
            static_cast<uint8_t>(request[1] ^ 0xA5),
            static_cast<uint8_t>(request[2] + 1),
            static_cast<uint8_t>(request[3] ^ 0x5A)
        };
        return true;
    }

    size_t calls = 0;
};

bool runCycle(size_t cycle, size_t& threadsCreated,
              size_t& serviceRequests, size_t& schedulerHandoffs,
              std::string& failure) {
    constexpr size_t kThreadCount = 3;
    constexpr uint64_t kCodeAddress = 0x10000;
    constexpr uint64_t kBufferBase = 0x20000;
    constexpr uint64_t kStackBase = 0x40000;
    constexpr uint64_t kStackTop = kStackBase + 0x4000;
    constexpr size_t kGuestPageBytes = 0x1000;

    // Controlled guest code: SVC 0x22 (SendSyncRequestWithUserBuffer),
    // followed by source-verified SVC 0x0A (ExitThread).
    std::array<uint8_t, kGuestPageBytes> code{};
    const uint32_t instructions[2] = {0xD4000441u, 0xD4000141u};
    for (size_t i = 0; i < 2; ++i) {
        code[i * 4] = static_cast<uint8_t>(instructions[i]);
        code[i * 4 + 1] = static_cast<uint8_t>(instructions[i] >> 8u);
        code[i * 4 + 2] = static_cast<uint8_t>(instructions[i] >> 16u);
        code[i * 4 + 3] = static_cast<uint8_t>(instructions[i] >> 24u);
    }

    auto memory = std::make_unique<MappedGuestAddressSpace>(2u * 1024u * 1024u);
    if (!memory->map(kCodeAddress, kGuestPageBytes,
                     GuestMemoryPermission::Read | GuestMemoryPermission::Execute,
                     code.data())) {
        failure = "guest code mapping failed";
        return false;
    }

    std::array<std::array<uint8_t, kGuestPageBytes>, kThreadCount> buffers{};
    for (size_t i = 0; i < kThreadCount; ++i) {
        buffers[i][0] = 0x10;
        buffers[i][1] = static_cast<uint8_t>(0x20u + i);
        buffers[i][2] = 0x30;
        buffers[i][3] = 0x40;
        if (!memory->map(kBufferBase + i * kGuestPageBytes, kGuestPageBytes,
                         GuestMemoryPermission::Read | GuestMemoryPermission::Write,
                         buffers[i].data())) {
            failure = "guest IPC buffer mapping failed";
            return false;
        }
    }
    if (!memory->map(kStackBase, 0x4000,
                     GuestMemoryPermission::Read | GuestMemoryPermission::Write)) {
        failure = "guest stack mapping failed";
        return false;
    }

    GuestProcessExecutor process;
    if (!process.create(std::move(memory)) ||
        !process.beginLoading() || !process.finishLoading()) {
        failure = "production guest process setup failed";
        return false;
    }

    auto endpoint = std::make_shared<DiagnosticEchoEndpoint>();
    peanuts::runtime::GuestProcessSyncRuntime::Handle serviceHandle = 0;
    const auto opened = process.openServiceSession(endpoint, serviceHandle);
    if (opened != peanuts::runtime::GuestProcessSyncRuntime::ServiceSessionResult::Success ||
        serviceHandle == 0) {
        failure = "process-owned service session creation failed";
        process.reset();
        return false;
    }

    GuestRoundRobinScheduler<GuestProcessExecutor> scheduler(process);
    for (size_t i = 0; i < kThreadCount; ++i) {
        A64ThreadState initial{};
        initial.pc = kCodeAddress;
        initial.sp = kStackTop;
        initial.x[0] = kBufferBase + i * kGuestPageBytes;
        initial.x[1] = kGuestPageBytes;
        initial.x[2] = serviceHandle;
        const uint64_t threadId = i + 1;
        if (!process.addThread(threadId, initial) ||
            !scheduler.enqueueReadyThread(threadId)) {
            failure = "guest thread or scheduler admission failed";
            process.reset();
            return false;
        }
        ++threadsCreated;
    }

    size_t exited = 0;
    size_t slices = 0;
    while (exited < kThreadCount && slices < 12) {
        ++slices;
        const auto step = scheduler.runNextSliceWithServices(64);
        if (step.disposition ==
            GuestRoundRobinScheduler<GuestProcessExecutor>::Disposition::ServiceHandled) {
            if (step.serviceDisposition != peanuts::cpu::GuestSvcDisposition::Handled ||
                !step.requeued) {
                failure = "SVC 0x22 was not synchronously handled and requeued";
                break;
            }
            ++serviceRequests;
            ++schedulerHandoffs;

            GuestProcessExecutor::ThreadRecord record{};
            if (!process.thread(step.threadId, record) || record.context.x[0] != 0) {
                failure = "guest IPC success result was not saved in X0";
                break;
            }

            std::array<uint8_t, 4> actual{};
            const uint64_t guestBuffer = kBufferBase +
                (step.threadId - 1) * kGuestPageBytes;
            bool readOk = false;
            if (!process.withAddressSpace([&](peanuts::cpu::GuestAddressSpace& addressSpace) {
                    readOk = addressSpace.read(guestBuffer, actual.data(), actual.size());
                }) || !readOk) {
                failure = "guest IPC reply could not be read back";
                break;
            }
            const auto& request = buffers[step.threadId - 1];
            const std::array<uint8_t, 4> expected{{
                static_cast<uint8_t>(request[0] + 0x40),
                static_cast<uint8_t>(request[1] ^ 0xA5),
                static_cast<uint8_t>(request[2] + 1),
                static_cast<uint8_t>(request[3] ^ 0x5A)
            }};
            if (actual != expected) {
                failure = "guest IPC reply bytes did not match endpoint response";
                break;
            }
        } else if (step.disposition ==
                   GuestRoundRobinScheduler<GuestProcessExecutor>::Disposition::ThreadExited) {
            ++exited;
        } else {
            std::ostringstream detail;
            detail << "unexpected scheduler disposition "
                   << static_cast<unsigned>(step.disposition)
                   << " at cycle " << cycle << " slice " << slices;
            failure = detail.str();
            break;
        }
    }

    if (failure.empty() &&
        (exited != kThreadCount || endpoint->calls != kThreadCount ||
         serviceRequests != (cycle + 1) * kThreadCount)) {
        failure = "not all guest threads completed exactly one IPC request";
    }
    if (failure.empty() &&
        !scheduler.queueInvariantReportForTesting().ok())
        failure = "scheduler queue invariant failed after guest IPC workload";

    const auto closeResult = process.closeServiceSession(serviceHandle);
    if (failure.empty() &&
        closeResult != peanuts::runtime::GuestProcessSyncRuntime::ServiceSessionResult::Success)
        failure = "process-owned service session did not close cleanly";
    if (failure.empty() && process.serviceSessionCount() != 0)
        failure = "service session remained registered after close";
    if (failure.empty() && process.threadCount() != 0)
        failure = "guest thread records were not fully retired";
    if (failure.empty() && !process.requestStop())
        failure = "guest process did not stop after all diagnostic threads exited";

    process.reset();
    return failure.empty();
}
std::string escapeJson(const std::string& value) {
    constexpr char kHex[] = "0123456789ABCDEF";
    std::string escaped;
    escaped.reserve(value.size());
    for (unsigned char ch : value) {
        switch (ch) {
        case '"': escaped += "\\\""; break;
        case '\\': escaped += "\\\\"; break;
        case '\b': escaped += "\\b"; break;
        case '\f': escaped += "\\f"; break;
        case '\n': escaped += "\\n"; break;
        case '\r': escaped += "\\r"; break;
        case '\t': escaped += "\\t"; break;
        default:
            if (ch < 0x20) {
                escaped += "\\u00";
                escaped.push_back(kHex[ch >> 4u]);
                escaped.push_back(kHex[ch & 0x0Fu]);
            } else {
                escaped.push_back(static_cast<char>(ch));
            }
            break;
        }
    }
    return escaped;
}

} // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestServiceIpcProductionRegression(
    JNIEnv* env, jobject) {
    constexpr size_t kCyclesRequested = 8;
    size_t cyclesCompleted = 0;
    size_t threadsCreated = 0;
    size_t serviceRequests = 0;
    size_t schedulerHandoffs = 0;
    std::string failure;
    std::string stage = "process-owned-service-ipc";
    try {
        for (size_t cycle = 0; cycle < kCyclesRequested; ++cycle) {
            stage = "cycle-" + std::to_string(cycle + 1);
            if (!runCycle(cycle, threadsCreated, serviceRequests,
                          schedulerHandoffs, failure))
                break;
            ++cyclesCompleted;
        }
    } catch (const std::exception& error) {
        failure = error.what();
    } catch (...) {
        failure = "unknown native exception";
    }

    const bool ok = cyclesCompleted == kCyclesRequested && failure.empty();
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << escapeJson(ok ? "complete" : stage) << "\""
        << ",\"detail\":\"" << escapeJson(failure) << "\""
        << ",\"cyclesCompleted\":" << cyclesCompleted
        << ",\"cyclesRequested\":" << kCyclesRequested
        << ",\"threadsCreated\":" << threadsCreated
        << ",\"serviceRequests\":" << serviceRequests
        << ",\"schedulerHandoffs\":" << schedulerHandoffs
        << ",\"transport\":\"bounded transport-neutral endpoint\""
        << ",\"guestProgram\":\"SVC 0x22 then ExitThread 0x0A\""
        << ",\"hipcTipcImplemented\":false}";
    return env->NewStringUTF(out.str().c_str());
}
