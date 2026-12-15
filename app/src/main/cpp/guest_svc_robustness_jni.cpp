#include "guest_process_executor.h"
#include "guest_process_scheduler.h"
#include "cooperative_sync_domain.h"
#include "mapped_guest_address_space.h"
#include "static_elf64_aarch64_loader.h"

#include <jni.h>
#include <array>
#include <cstdint>
#include <memory>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>

namespace {
void put16(std::vector<uint8_t>& b, size_t o, uint16_t v) {
    b[o] = static_cast<uint8_t>(v);
    b[o + 1] = static_cast<uint8_t>(v >> 8u);
}
void put32(std::vector<uint8_t>& b, size_t o, uint32_t v) {
    for (size_t i = 0; i < 4; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
void put64(std::vector<uint8_t>& b, size_t o, uint64_t v) {
    for (size_t i = 0; i < 8; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
std::vector<uint8_t> makeSvcProgramElf(const std::vector<uint32_t>& instructions) {
    const size_t codeSize = instructions.size() * sizeof(uint32_t);
    std::vector<uint8_t> elf(0x1000 + codeSize, 0);
    elf[0] = 0x7f; elf[1] = 'E'; elf[2] = 'L'; elf[3] = 'F';
    elf[4] = 2; elf[5] = 1; elf[6] = 1;
    put16(elf, 16, 2); put16(elf, 18, 183); put32(elf, 20, 1);
    put64(elf, 24, 0x10000); put64(elf, 32, 64);
    put16(elf, 52, 64); put16(elf, 54, 56); put16(elf, 56, 1);
    put32(elf, 64, 1); put32(elf, 68, 5); put64(elf, 72, 0x1000);
    put64(elf, 80, 0x10000); put64(elf, 88, 0);
    put64(elf, 96, codeSize); put64(elf, 104, 0x1000); put64(elf, 112, 0x1000);
    for (size_t i = 0; i < instructions.size(); ++i)
        put32(elf, 0x1000 + i * sizeof(uint32_t), instructions[i]);
    return elf;
}

uint32_t svcInstruction(uint16_t immediate) {
    return 0xd4000001u | (static_cast<uint32_t>(immediate) << 5u);
}

std::vector<uint8_t> makeSvcElf(uint16_t immediate) {
    return makeSvcProgramElf({0xd2800540u, svcInstruction(immediate)}); // MOVZ X0, #42; SVC
}
class EchoServiceEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t* request, size_t requestSize,
                  std::vector<uint8_t>& reply) override {
        ++calls;
        if (!request || requestSize != 0x1000 ||
            request[0] != 0x11 || request[1] != 0x22)
            return false;
        reply = {0xA1, 0xB2, 0xC3};
        return true;
    }
    size_t calls = 0;
};

}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestServiceIpcIntegration(
    JNIEnv* env, jobject) {
    constexpr size_t kCycles = 8;
    constexpr size_t kThreadsPerCycle = 3;
    constexpr size_t kExpectedThreads = kCycles * kThreadsPerCycle;
    constexpr uint64_t kCodeAddress = 0x10000;
    constexpr uint64_t kDataAddress = 0x20000;

    size_t cyclesCompleted = 0;
    size_t requestsCompleted = 0;
    size_t schedulerHandoffs = 0;
    bool tlsRetiredEveryCycle = false;
    bool threadHandlesRetiredEveryCycle = false;
    bool serviceSessionClosed = false;
    std::string stage = "process-create";
    std::string detail;
    try {
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(
            4u * 1024u * 1024u);
        std::array<uint8_t, 0x1000> code{};
        const uint32_t sendRequest = svcInstruction(0x22);
        const uint32_t exitThread = svcInstruction(0x0A);
        for (size_t i = 0; i < 4; ++i) {
            code[i] = static_cast<uint8_t>(sendRequest >> (i * 8u));
            code[4 + i] = static_cast<uint8_t>(exitThread >> (i * 8u));
        }
        if (!memory->map(kCodeAddress, code.size(),
                peanuts::cpu::GuestMemoryPermission::Read |
                peanuts::cpu::GuestMemoryPermission::Execute, code.data()) ||
            !memory->map(kDataAddress, kExpectedThreads * 0x1000,
                peanuts::cpu::GuestMemoryPermission::Read |
                peanuts::cpu::GuestMemoryPermission::Write))
            throw std::runtime_error("guest code/data mapping failed");

        peanuts::runtime::GuestProcessExecutor process;
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("guest process setup failed");

        auto endpoint = std::make_shared<EchoServiceEndpoint>();
        peanuts::runtime::GuestProcessSyncRuntime::Handle serviceHandle = 0;
        if (process.openServiceSession(endpoint, serviceHandle) !=
                peanuts::runtime::GuestProcessSyncRuntime::ServiceSessionResult::Success ||
            serviceHandle == 0 || process.serviceSessionCount() != 1)
            throw std::runtime_error("process-owned service session open failed");
        const size_t persistentHandleBaseline = process.withSyncRuntime(
            [](peanuts::runtime::GuestProcessSyncRuntime& runtime) {
                return runtime.handleCount();
            });
        if (persistentHandleBaseline == 0)
            throw std::runtime_error("open service session was not represented in the process handle table");

        peanuts::runtime::GuestRoundRobinScheduler<
            peanuts::runtime::GuestProcessExecutor> scheduler(process);

        stage = "multi-thread-create-and-svc-handoff";
        for (size_t cycle = 0; cycle < kCycles; ++cycle) {
            std::array<uint64_t, kThreadsPerCycle> threadIds{};
            std::array<peanuts::runtime::GuestProcessSyncRuntime::Handle,
                       kThreadsPerCycle> threadHandles{};

            for (size_t slot = 0; slot < kThreadsPerCycle; ++slot) {
                const size_t ordinal = cycle * kThreadsPerCycle + slot;
                const uint64_t threadId = static_cast<uint64_t>(ordinal + 1);
                const uint64_t bufferAddress =
                    kDataAddress + static_cast<uint64_t>(ordinal) * 0x1000;
                const std::array<uint8_t, 2> request{{0x11, 0x22}};
                bool requestWritten = false;
                if (!process.withAddressSpace([&](peanuts::cpu::GuestAddressSpace& guestMemory) {
                        requestWritten = guestMemory.write(
                            bufferAddress, request.data(), request.size());
                    }) || !requestWritten)
                    throw std::runtime_error("guest request buffer initialization failed");

                peanuts::cpu::A64ThreadState context{};
                context.pc = kCodeAddress;
                context.sp = 0x700000;
                context.pstate = 0x3C5;
                context.x[0] = bufferAddress;
                context.x[1] = 0x1000;
                context.x[2] = serviceHandle;
                if (!process.addThread(threadId, context) ||
                    !process.guestThreadHandle(threadId, threadHandles[slot]) ||
                    threadHandles[slot] == 0 ||
                    !scheduler.enqueueReadyThread(threadId))
                    throw std::runtime_error("guest thread/TLS/processor-slot creation failed");
                threadIds[slot] = threadId;
            }

            for (size_t slot = 0; slot < kThreadsPerCycle; ++slot) {
                const auto step = scheduler.runNextSliceWithServices(100);
                if (step.disposition !=
                        decltype(scheduler)::Disposition::ServiceHandled ||
                    step.serviceDisposition !=
                        peanuts::cpu::GuestSvcDisposition::Handled ||
                    step.threadId != threadIds[slot] || !step.requeued)
                    throw std::runtime_error("SVC 0x22 was not handled and requeued in FIFO order");

                peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
                if (!process.thread(threadIds[slot], saved) ||
                    saved.state != peanuts::runtime::GuestProcessSession::ThreadState::Ready ||
                    saved.context.x[0] != 0 ||
                    saved.context.pc != kCodeAddress + 4)
                    throw std::runtime_error("SVC 0x22 result/PC was not saved to the guest thread");

                const uint64_t bufferAddress =
                    kDataAddress + (cycle * kThreadsPerCycle + slot) * 0x1000;
                std::array<uint8_t, 3> reply{};
                bool replyRead = false;
                if (!process.withAddressSpace([&](peanuts::cpu::GuestAddressSpace& guestMemory) {
                        replyRead = guestMemory.read(
                            bufferAddress, reply.data(), reply.size());
                    }) || !replyRead ||
                    reply != std::array<uint8_t, 3>{{0xA1, 0xB2, 0xC3}})
                    throw std::runtime_error("IPC reply was not copied back to the guest user buffer");
                ++requestsCompleted;
                ++schedulerHandoffs;
            }

            for (size_t slot = 0; slot < kThreadsPerCycle; ++slot) {
                const auto step = scheduler.runNextSliceWithServices(100);
                if (step.disposition !=
                        decltype(scheduler)::Disposition::ThreadExited ||
                    step.serviceDisposition !=
                        peanuts::cpu::GuestSvcDisposition::ThreadExit ||
                    step.threadId != threadIds[slot] || step.requeued)
                    throw std::runtime_error("ExitThread SVC handoff did not terminate the selected thread");
                ++schedulerHandoffs;
                const bool closed = process.withSyncRuntime(
                    [&](peanuts::runtime::GuestProcessSyncRuntime& runtime) {
                        return runtime.closeHandle(threadHandles[slot]);
                    });
                if (!closed)
                    throw std::runtime_error("terminated guest thread handle did not close");
            }

            if (process.threadCount() != 0 || process.liveThreadCount() != 0 ||
                process.activeAdapterCount() != 0 ||
                process.activeProcessorSlotCount() != 0 ||
                process.threadLocalRegionCount() != 0 ||
                process.pendingSvcDispatchGuardCount() != 0 ||
                scheduler.pendingCount() != 0)
                throw std::runtime_error("thread/JIT/processor/TLS/scheduler resources survived a completed cycle");
            // Persistent process/service handles are allowed; no per-thread
            // handle may remain after the cycle has closed all three threads.
            if (process.withSyncRuntime(
                    [](peanuts::runtime::GuestProcessSyncRuntime& runtime) {
                        return runtime.handleCount();
                    }) != persistentHandleBaseline ||
                process.serviceSessionCount() != 1)
                throw std::runtime_error("thread handles leaked or the service session was lost during a completed cycle");
            tlsRetiredEveryCycle = true;
            threadHandlesRetiredEveryCycle = true;
            ++cyclesCompleted;
        }

        stage = "service-session-close";
        if (endpoint->calls != kExpectedThreads ||
            process.serviceSessionCount() != 1)
            throw std::runtime_error("service endpoint request count/session ownership mismatch");
        if (process.closeServiceSession(serviceHandle) !=
                peanuts::runtime::GuestProcessSyncRuntime::ServiceSessionResult::Success ||
            process.serviceSessionCount() != 0 ||
            process.withSyncRuntime(
                [](peanuts::runtime::GuestProcessSyncRuntime& runtime) {
                    return runtime.handleCount();
                }) + 1 != persistentHandleBaseline)
            throw std::runtime_error("process-owned service session or its final handle failed to close");
        serviceSessionClosed = true;
        if (!scheduler.queueInvariantReportForTesting().ok())
            throw std::runtime_error("scheduler queue invariant failed after service/thread churn");
        if (!process.requestStop() ||
            process.state() != peanuts::runtime::GuestProcessSession::State::Stopped)
            throw std::runtime_error("process did not stop after all guest threads retired");
        process.reset();
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }

    const bool ok = detail.empty() && cyclesCompleted == kCycles &&
        requestsCompleted == kExpectedThreads &&
        schedulerHandoffs == kExpectedThreads * 2 &&
        tlsRetiredEveryCycle && threadHandlesRetiredEveryCycle &&
        serviceSessionClosed;
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"cyclesCompleted\":" << cyclesCompleted
        << ",\"cyclesRequested\":" << kCycles
        << ",\"threadsCreated\":" << (cyclesCompleted * kThreadsPerCycle)
        << ",\"serviceRequests\":" << requestsCompleted
        << ",\"schedulerHandoffs\":" << schedulerHandoffs
        << ",\"tlsRetiredEveryCycle\":" << (tlsRetiredEveryCycle ? "true" : "false")
        << ",\"threadHandlesRetiredEveryCycle\":" << (threadHandlesRetiredEveryCycle ? "true" : "false")
        << ",\"serviceSessionClosed\":" << (serviceSessionClosed ? "true" : "false")
        << ",\"detail\":\"" << detail << "\"}";
    return env->NewStringUTF(out.str().c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestSvcRobustness(
    JNIEnv* env, jobject) {
    constexpr int kExitCycles = 128;
    int exitCyclesCompleted = 0;
    int unknownSvcChecks = 0;
    int duplicateDispatchChecks = 0;
    int processExitChecks = 0;
    int schedulerServiceHandoffs = 0;
    int handledServiceRequeues = 0;
    bool serviceHandledRequeueVerified = false;
    bool processExitQueueCleared = false;
    bool unknownSvcQueueCleared = false;
    bool processExitVerified = false;
    bool immediateBoundsVerified = false;
    bool registerPreservationVerified = false;
    bool ok = false;
    std::string stage = "exit-thread-cycle";
    std::string detail;
    try {
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        const auto elf = makeSvcElf(0x0A);
        peanuts::runtime::StaticElfLoadResult loaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                elf.data(), elf.size(), *memory, loaded, &detail))
            throw std::runtime_error(detail.empty() ? "ExitThread ELF load failed" : detail);

        peanuts::runtime::GuestProcessExecutor process;
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("ExitThread process setup failed");

        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            scheduler(process);
        stage = "scheduler-exit-thread-cycles";
        for (int i = 0; i < kExitCycles; ++i) {
            const uint64_t threadId = static_cast<uint64_t>(i + 1);
            peanuts::cpu::A64ThreadState initial{};
            initial.pc = loaded.entryPoint;
            initial.sp = loaded.stackPointer;
            initial.pstate = 0x3c5;
            if (!process.addThread(threadId, initial))
                throw std::runtime_error("processor slot was not reusable at cycle " + std::to_string(i));
            if (!scheduler.enqueueReadyThread(threadId))
                throw std::runtime_error("scheduler rejected a Ready ExitThread fixture");
            const auto step = scheduler.runNextSliceWithServices(100);
            const auto& exit = step.exit;
            peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
            if (step.disposition != decltype(scheduler)::Disposition::ThreadExited ||
                step.serviceDisposition != peanuts::cpu::GuestSvcDisposition::ThreadExit ||
                step.threadId != threadId || step.requeued ||
                exit.kind != peanuts::cpu::ExitKind::SupervisorCall || exit.svcNumber != 0x0A ||
                process.thread(threadId, saved) || process.threadCount() != 0 ||
                process.liveThreadCount() != 0)
                throw std::runtime_error("scheduler did not complete and reap the ExitThread handoff");
            ++schedulerServiceHandoffs;
            if (process.thread(threadId, saved) ||
                process.threadCount() != 0 || process.liveThreadCount() != 0 ||
                scheduler.pendingCount() != 0 ||
                process.pendingSvcDispatchGuardCount() != 0)
                throw std::runtime_error("ExitThread did not reap the selected thread, queue entry and SVC replay guard");
            ++exitCyclesCompleted;
            if (process.dispatchSvc(threadId, exit).disposition !=
                peanuts::cpu::GuestSvcDisposition::Invalid)
                throw std::runtime_error("duplicate dispatch was not rejected");
            ++duplicateDispatchChecks;
        }
        if (!process.requestStop() ||
            process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped)
            throw std::runtime_error("process did not stop after repeated thread exits");
        process.reset();

        stage = "scheduler-handled-service-requeue";
        auto handledMemory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        const auto handledElf = makeSvcProgramElf({
            0xd2800540u,       // MOVZ X0, #42
            svcInstruction(0x13),
            svcInstruction(0x0A),
        });
        peanuts::runtime::StaticElfLoadResult handledLoaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                handledElf.data(), handledElf.size(), *handledMemory, handledLoaded, &detail))
            throw std::runtime_error(detail.empty() ? "handled-service ELF load failed" : detail);
        peanuts::runtime::GuestProcessExecutor handledProcess;
        if (!handledProcess.create(std::move(handledMemory)) ||
            !handledProcess.beginLoading() || !handledProcess.finishLoading())
            throw std::runtime_error("handled-service process setup failed");
        if (!handledProcess.registerSvcHandler(
                0x13, "Phase 1.04 controlled synchronous register-update fixture",
                [](peanuts::cpu::GuestSvcContext& context) {
                    context.x[0] += 1;
                    return peanuts::cpu::GuestSvcDisposition::Handled;
                }))
            throw std::runtime_error("handled-service fixture registration failed");
        peanuts::cpu::A64ThreadState handledInitial{};
        handledInitial.pc = handledLoaded.entryPoint;
        handledInitial.sp = handledLoaded.stackPointer;
        if (!handledProcess.addThread(31, handledInitial))
            throw std::runtime_error("handled-service thread creation failed");
        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            handledScheduler(handledProcess);
        if (!handledScheduler.enqueueReadyThread(31))
            throw std::runtime_error("scheduler rejected handled-service Ready thread");
        auto handledStep = handledScheduler.runNextSliceWithServices(100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord handledSaved{};
        if (handledStep.disposition != decltype(handledScheduler)::Disposition::ServiceHandled ||
            handledStep.serviceDisposition != peanuts::cpu::GuestSvcDisposition::Handled ||
            handledStep.threadId != 31 || !handledStep.requeued ||
            handledScheduler.pendingCount() != 1 ||
            !handledProcess.thread(31, handledSaved) ||
            handledSaved.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Ready ||
            handledSaved.context.x[0] != 43 ||
            handledSaved.context.pc != handledLoaded.entryPoint + 8 ||
            handledProcess.pendingSvcDispatchGuardCount() != 1)
            throw std::runtime_error("handled SVC did not preserve context, replay guard and Ready requeue");
        ++schedulerServiceHandoffs;
        ++handledServiceRequeues;
        handledStep = handledScheduler.runNextSliceWithServices(100);
        if (handledStep.disposition != decltype(handledScheduler)::Disposition::ThreadExited ||
            handledStep.serviceDisposition != peanuts::cpu::GuestSvcDisposition::ThreadExit ||
            handledStep.threadId != 31 || handledStep.requeued ||
            handledStep.exit.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            handledStep.exit.svcNumber != 0x0A ||
            handledScheduler.pendingCount() != 0 ||
            handledProcess.thread(31, handledSaved) ||
            handledProcess.threadCount() != 0 || handledProcess.liveThreadCount() != 0 ||
            handledProcess.activeAdapterCount() != 0 ||
            handledProcess.activeProcessorSlotCount() != 0 ||
            handledProcess.threadLocalRegionCount() != 0 ||
            handledProcess.pendingSvcDispatchGuardCount() != 0)
            throw std::runtime_error("requeued thread did not retire its terminal SVC replay guard");
        ++schedulerServiceHandoffs;
        if (handledProcess.dispatchSvc(31, handledStep.exit).disposition !=
            peanuts::cpu::GuestSvcDisposition::Invalid)
            throw std::runtime_error("handled fixture accepted duplicate terminal dispatch");
        ++duplicateDispatchChecks;
        serviceHandledRequeueVerified = true;
        handledProcess.reset();

        stage = "verified-process-exit";
        auto processExitMemory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        const auto processExitElf = makeSvcElf(0x07);
        peanuts::runtime::StaticElfLoadResult processExitLoaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                processExitElf.data(), processExitElf.size(), *processExitMemory,
                processExitLoaded, &detail))
            throw std::runtime_error(detail.empty() ? "ExitProcess ELF load failed" : detail);
        peanuts::runtime::GuestProcessExecutor processExitProcess;
        if (!processExitProcess.create(std::move(processExitMemory)) ||
            !processExitProcess.beginLoading() || !processExitProcess.finishLoading())
            throw std::runtime_error("ExitProcess process setup failed");
        peanuts::cpu::A64ThreadState processExitInitial{};
        processExitInitial.pc = processExitLoaded.entryPoint;
        processExitInitial.sp = processExitLoaded.stackPointer;
        if (!processExitProcess.addThread(41, processExitInitial) ||
            !processExitProcess.addThread(42, processExitInitial))
            throw std::runtime_error("ExitProcess fixture threads could not be created");
        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            processExitScheduler(processExitProcess);
        if (!processExitScheduler.enqueueReadyThread(41) ||
            !processExitScheduler.enqueueReadyThread(42))
            throw std::runtime_error("scheduler rejected ExitProcess fixture threads");
        const auto processExitStep = processExitScheduler.runNextSliceWithServices(100);
        const auto& processExitBoundary = processExitStep.exit;
        peanuts::runtime::GuestProcessExecutor::ThreadRecord processExitCurrent{}, processExitSibling{};
        if (processExitStep.disposition != decltype(processExitScheduler)::Disposition::ProcessStopped ||
            processExitStep.serviceDisposition != peanuts::cpu::GuestSvcDisposition::ProcessExit ||
            processExitStep.requeued || processExitScheduler.pendingCount() != 0 ||
            processExitBoundary.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            processExitBoundary.svcNumber != 0x07 ||
            processExitProcess.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped ||
            processExitProcess.liveThreadCount() != 0 ||
            !processExitProcess.thread(41, processExitCurrent) ||
            !processExitProcess.thread(42, processExitSibling) ||
            processExitCurrent.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited ||
            processExitSibling.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited ||
            processExitProcess.activeAdapterCount() != 0 ||
            processExitProcess.activeProcessorSlotCount() != 0 ||
            processExitProcess.pendingSvcDispatchGuardCount() != 0)
            throw std::runtime_error("ExitProcess did not stop all guest threads and release all JIT slots/replay guards");
        ++schedulerServiceHandoffs;
        processExitQueueCleared = processExitScheduler.pendingCount() == 0;
        if (!processExitQueueCleared)
            throw std::runtime_error("ExitProcess left stale scheduler entries");
        if (processExitProcess.dispatchSvc(41, processExitBoundary).disposition !=
            peanuts::cpu::GuestSvcDisposition::Invalid)
            throw std::runtime_error("stopped process accepted a duplicate ExitProcess dispatch");
        ++duplicateDispatchChecks;
        ++processExitChecks;
        processExitVerified = true;
        processExitProcess.reset();

        stage = "unknown-svc-rejection";
        auto unknownMemory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        const auto unknownElf = makeSvcElf(0x1234);
        peanuts::runtime::StaticElfLoadResult unknownLoaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                unknownElf.data(), unknownElf.size(), *unknownMemory, unknownLoaded, &detail))
            throw std::runtime_error(detail.empty() ? "unknown-SVC ELF load failed" : detail);
        peanuts::runtime::GuestProcessExecutor unknownProcess;
        if (!unknownProcess.create(std::move(unknownMemory)) ||
            !unknownProcess.beginLoading() || !unknownProcess.finishLoading())
            throw std::runtime_error("unknown-SVC process setup failed");
        peanuts::cpu::A64ThreadState unknownInitial{};
        unknownInitial.pc = unknownLoaded.entryPoint;
        unknownInitial.sp = unknownLoaded.stackPointer;
        if (!unknownProcess.addThread(1, unknownInitial))
            throw std::runtime_error("unknown-SVC thread creation failed");
        if (!unknownProcess.addThread(2, unknownInitial))
            throw std::runtime_error("unknown-SVC sibling thread creation failed");
        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            unknownScheduler(unknownProcess);
        if (!unknownScheduler.enqueueReadyThread(1) ||
            !unknownScheduler.enqueueReadyThread(2))
            throw std::runtime_error("scheduler rejected unknown-SVC fixture threads");
        const auto unknownStep = unknownScheduler.runNextSliceWithServices(100);
        const auto& unknownExit = unknownStep.exit;
        peanuts::runtime::GuestProcessExecutor::ThreadRecord unknownSaved{};
        if (unknownStep.disposition != decltype(unknownScheduler)::Disposition::ProcessFaulted ||
            unknownStep.serviceDisposition != peanuts::cpu::GuestSvcDisposition::Unsupported ||
            unknownStep.requeued || unknownScheduler.pendingCount() != 0 ||
            unknownExit.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            unknownExit.svcNumber != 0x1234 ||
            !unknownProcess.thread(1, unknownSaved) ||
            unknownSaved.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Faulted ||
            unknownProcess.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Faulted ||
            unknownProcess.activeAdapterCount() != 0 ||
            unknownProcess.activeProcessorSlotCount() != 0 ||
            unknownProcess.pendingSvcDispatchGuardCount() != 0)
            throw std::runtime_error("unknown SVC was not faulted with all queued and execution resources retired");
        ++schedulerServiceHandoffs;
        unknownSvcQueueCleared = unknownScheduler.pendingCount() == 0;
        if (!unknownSvcQueueCleared)
            throw std::runtime_error("unknown SVC left runnable entries in the faulted process queue");
        ++unknownSvcChecks;
        if (unknownProcess.dispatchSvc(1, unknownExit).disposition !=
            peanuts::cpu::GuestSvcDisposition::Invalid)
            throw std::runtime_error("faulted thread accepted duplicate SVC dispatch");
        ++duplicateDispatchChecks;
        unknownProcess.reset();

        stage = "dispatcher-input-contracts";
        peanuts::cpu::GuestSvcDispatcher dispatcher;
        peanuts::cpu::GuestSvcContext context{};
        context.pc = 0x1004; context.sp = 0x8000; context.pstate = 0x3c5;
        for (unsigned i = 0; i < 8; ++i) context.x[i] = 100 + i;
        const auto original = context;
        if (dispatcher.dispatch(0x10000, context).disposition !=
                peanuts::cpu::GuestSvcDisposition::Invalid ||
            dispatcher.dispatch(0xFFFF, context).disposition !=
                peanuts::cpu::GuestSvcDisposition::Unsupported)
            throw std::runtime_error("SVC immediate range handling mismatch");
        immediateBoundsVerified =
            context.pc == original.pc && context.sp == original.sp &&
            context.pstate == original.pstate;
        for (unsigned i = 0; i < 8; ++i)
            immediateBoundsVerified = immediateBoundsVerified && context.x[i] == original.x[i];
        if (!immediateBoundsVerified)
            throw std::runtime_error("invalid/unsupported SVC mutated saved guest context");
        if (!dispatcher.registerVerified(0x13, "controlled register-preservation fixture",
                [](peanuts::cpu::GuestSvcContext& ctx) {
                    ctx.x[0] += ctx.x[1];
                    return peanuts::cpu::GuestSvcDisposition::Handled;
                }))
            throw std::runtime_error("register fixture registration failed");
        const auto handled = dispatcher.dispatch(0x13, context);
        registerPreservationVerified =
            handled.disposition == peanuts::cpu::GuestSvcDisposition::Handled &&
            context.x[0] == 201;
        for (unsigned i = 1; i < 8; ++i)
            registerPreservationVerified = registerPreservationVerified &&
                context.x[i] == original.x[i];
        if (!registerPreservationVerified)
            throw std::runtime_error("x0-x7 handler context preservation mismatch");

        stage = "complete";
        ok = exitCyclesCompleted == kExitCycles && processExitChecks == 1 &&
             processExitVerified && unknownSvcChecks == 1 &&
             duplicateDispatchChecks == kExitCycles + 3 &&
             schedulerServiceHandoffs == kExitCycles + 4 &&
             handledServiceRequeues == 1 && serviceHandledRequeueVerified &&
             processExitQueueCleared && unknownSvcQueueCleared &&
             immediateBoundsVerified && registerPreservationVerified;
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }

    auto escape = [](const std::string& value) {
        std::string out;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { out.push_back('\\'); out.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) out.push_back(static_cast<char>(ch));
        }
        return out;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << escape(stage) << "\""
        << ",\"detail\":\"" << escape(detail) << "\""
        << ",\"exitCyclesRequested\":" << kExitCycles
        << ",\"exitCyclesCompleted\":" << exitCyclesCompleted
        << ",\"unknownSvcChecks\":" << unknownSvcChecks
        << ",\"duplicateDispatchChecks\":" << duplicateDispatchChecks
        << ",\"processExitChecks\":" << processExitChecks
        << ",\"schedulerServiceHandoffs\":" << schedulerServiceHandoffs
        << ",\"handledServiceRequeues\":" << handledServiceRequeues
        << ",\"serviceHandledRequeueVerified\":" << (serviceHandledRequeueVerified ? "true" : "false")
        << ",\"processExitQueueCleared\":" << (processExitQueueCleared ? "true" : "false")
        << ",\"unknownSvcQueueCleared\":" << (unknownSvcQueueCleared ? "true" : "false")
        << ",\"processExitVerified\":" << (processExitVerified ? "true" : "false")
        << ",\"immediateBoundsVerified\":" << (immediateBoundsVerified ? "true" : "false")
        << ",\"registerPreservationVerified\":" << (registerPreservationVerified ? "true" : "false")
        << ",\"horizonSvcCount\":2,\"parallelGuestExecution\":false}";
    return env->NewStringUTF(out.str().c_str());
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestSchedulerBlockWake(
    JNIEnv* env, jobject) {
    bool ok = false;
    bool peerProgressWhileBlocked = false;
    bool conditionWakeVerified = false;
    bool duplicateWakeRejected = false;
    bool contextPreservedAcrossResume = false;
    bool processStopRetiredBlocked = false;
    bool processStopClearedReadyQueue = false;
    int schedulerTransitions = 0;
    int blockedTransitions = 0;
    int successfulWakeups = 0;
    std::string stage = "setup";
    std::string detail;
    try {
        // Thread 101 executes a handled SVC, reaches a controlled blocked-service
        // boundary, then continues at the next instruction after condition wake.
        // Thread 102 executes while 101 is blocked and exits before 101 resumes.
        const auto program = makeSvcProgramElf({
            0xd2800540u,             // MOVZ X0, #42
            svcInstruction(0x13),    // controlled synchronous Handled service
            0xd28009a1u,             // MOVZ X1, #77
            svcInstruction(0x14),    // controlled Blocked service
            0xd2800c62u,             // MOVZ X2, #99
            svcInstruction(0x0A),    // source-verified ExitThread
            0xd28000e3u,             // thread 102: MOVZ X3, #7
            svcInstruction(0x00),    // diagnostic cooperative yield
            0xd2800b04u,             // MOVZ X4, #88
            svcInstruction(0x0A),    // source-verified ExitThread
        });
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        peanuts::runtime::StaticElfLoadResult loaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                program.data(), program.size(), *memory, loaded, &detail))
            throw std::runtime_error(detail.empty() ? "block/wakeup ELF load failed" : detail);

        peanuts::runtime::GuestProcessExecutor process;
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("block/wakeup process setup failed");
        if (!process.registerSvcHandler(
                0x13, "Phase 1.05 controlled synchronous register-update fixture",
                [](peanuts::cpu::GuestSvcContext& context) {
                    context.x[0] += 1;
                    return peanuts::cpu::GuestSvcDisposition::Handled;
                }) ||
            !process.registerSvcHandler(
                0x14, "Phase 1.05 controlled blocked-service lifecycle fixture; not a Horizon ABI",
                [](peanuts::cpu::GuestSvcContext& context) {
                    context.x[5] = 0x5151;
                    return peanuts::cpu::GuestSvcDisposition::Blocked;
                }))
            throw std::runtime_error("controlled service fixture registration failed");

        peanuts::cpu::A64ThreadState first{};
        first.pc = loaded.entryPoint;
        first.sp = loaded.stackPointer;
        first.pstate = 0x3c5;
        first.x[6] = 0xA11CE;
        peanuts::cpu::A64ThreadState second{};
        second.pc = loaded.entryPoint + 24;
        second.sp = loaded.stackPointer - 0x100;
        second.pstate = 0x3c5;
        if (!process.addThread(101, first) || !process.addThread(102, second))
            throw std::runtime_error("guest threads could not be created");

        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            scheduler(process);
        if (!scheduler.enqueueReadyThread(101) || !scheduler.enqueueReadyThread(102))
            throw std::runtime_error("scheduler rejected initial Ready threads");

        stage = "handled-service-before-block";
        auto step = scheduler.runNextSliceWithServices(100);
        if (step.disposition != decltype(scheduler)::Disposition::ServiceHandled ||
            step.serviceDisposition != peanuts::cpu::GuestSvcDisposition::Handled ||
            step.threadId != 101 || !step.requeued || scheduler.pendingCount() != 2)
            throw std::runtime_error("handled service did not requeue thread 101");

        stage = "peer-progress-before-block";
        step = scheduler.runNextSliceWithServices(100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord peer{};
        if (step.disposition != decltype(scheduler)::Disposition::CooperativeYield ||
            step.threadId != 102 || !step.requeued ||
            !process.thread(102, peer) || peer.context.x[3] != 7)
            throw std::runtime_error("peer did not make progress before the block boundary");
        ++schedulerTransitions;

        stage = "block-selected-thread";
        step = scheduler.runNextSliceWithServices(100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord blocked{};
        if (step.disposition != decltype(scheduler)::Disposition::ThreadBlocked ||
            step.serviceDisposition != peanuts::cpu::GuestSvcDisposition::Blocked ||
            step.threadId != 101 || step.requeued || scheduler.contains(101) ||
            scheduler.pendingCount() != 1 ||
            !process.thread(101, blocked) ||
            blocked.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Blocked ||
            blocked.context.pc != loaded.entryPoint + 16 ||
            blocked.context.x[0] != 43 || blocked.context.x[1] != 77 ||
            blocked.context.x[5] != 0x5151 || blocked.context.x[6] != 0xA11CE)
            throw std::runtime_error("blocked service did not park the caller with its saved context");
        ++blockedTransitions;
        ++schedulerTransitions;

        // This uses the existing deterministic CooperativeSyncDomain as a
        // condition-event source; it does not claim Horizon WaitSynchronization.
        stage = "condition-wait-and-signal";
        peanuts::runtime::CooperativeSyncDomain condition;
        if (condition.lockMutex(501, 101) !=
                peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired ||
            !condition.waitCondition(502, 501, 101) ||
            !condition.isBlocked(101))
            throw std::runtime_error("controlled condition waiter setup failed");

        stage = "peer-runs-while-blocked";
        step = scheduler.runNextSliceWithServices(100);
        if (step.disposition != decltype(scheduler)::Disposition::ThreadExited ||
            step.threadId != 102 || step.requeued ||
            step.exit.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            step.exit.svcNumber != 0x0A ||
            process.thread(102, peer) ||
            process.threadCount() != 1 || process.liveThreadCount() != 1 ||
            !process.thread(101, blocked) ||
            blocked.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Blocked ||
            process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Ready)
            throw std::runtime_error("runnable peer did not finish while thread 101 remained blocked");
        peerProgressWhileBlocked = true;
        ++schedulerTransitions;
        if (scheduler.runNextSliceWithServices(100).disposition !=
            decltype(scheduler)::Disposition::Idle)
            throw std::runtime_error("blocked-only process unexpectedly selected guest work");

        stage = "condition-wakeup";
        const auto wake = condition.signalCondition(502);
        if (!wake.ok || wake.threadId != 101 || condition.isBlocked(101))
            throw std::runtime_error("condition did not identify the blocked thread for wakeup");
        conditionWakeVerified = true;
        if (!condition.unlockMutex(501, 101).ok)
            throw std::runtime_error("condition waiter could not release its reacquired mutex");
        if (!scheduler.wakeBlockedThread(wake.threadId) ||
            !scheduler.contains(101) || scheduler.pendingCount() != 1)
            throw std::runtime_error("scheduler did not re-admit the condition-woken thread");
        ++successfulWakeups;
        duplicateWakeRejected = !scheduler.wakeBlockedThread(wake.threadId);
        if (!duplicateWakeRejected)
            throw std::runtime_error("duplicate wakeup inserted a second ready entry");
        if (condition.signalCondition(502).ok)
            throw std::runtime_error("empty condition queue signaled the thread twice");

        stage = "resume-context";
        peanuts::runtime::GuestProcessExecutor::ThreadRecord resumed{};
        if (!process.thread(101, resumed) ||
            resumed.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Ready ||
            resumed.context.pc != loaded.entryPoint + 16 ||
            resumed.context.x[0] != 43 || resumed.context.x[1] != 77 ||
            resumed.context.x[5] != 0x5151 || resumed.context.x[6] != 0xA11CE)
            throw std::runtime_error("wakeup did not preserve the saved post-SVC context");
        step = scheduler.runNextSliceWithServices(100);
        if (step.disposition != decltype(scheduler)::Disposition::ThreadExited ||
            step.threadId != 101 || step.requeued ||
            step.exit.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            step.exit.svcNumber != 0x0A ||
            process.thread(101, resumed) ||
            process.threadCount() != 0 || process.liveThreadCount() != 0 ||
            scheduler.pendingCount() != 0 ||
            process.activeAdapterCount() != 0 ||
            process.activeProcessorSlotCount() != 0 ||
            process.threadLocalRegionCount() != 0 ||
            process.pendingSvcDispatchGuardCount() != 0)
            throw std::runtime_error("resumed guest thread did not continue at the saved PC and exit cleanly");
        contextPreservedAcrossResume = true;
        ++schedulerTransitions;
        if (!process.requestStop() ||
            process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped)
            throw std::runtime_error("completed process did not stop cleanly");
        process.reset();

        // A separate process exits while one thread is Blocked and another is
        // still Ready. ExitProcess must retire both and reject any later wake.
        stage = "process-exit-while-blocked";
        const auto stopProgram = makeSvcProgramElf({
            svcInstruction(0x14),    // thread 201 blocks
            svcInstruction(0x07),    // thread 202 exits process
            0xd2800020u,             // thread 203: MOVZ X0, #1
            svcInstruction(0x0A),    // thread 203 would exit if selected
        });
        auto stopMemory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        peanuts::runtime::StaticElfLoadResult stopLoaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                stopProgram.data(), stopProgram.size(), *stopMemory, stopLoaded, &detail))
            throw std::runtime_error(detail.empty() ? "blocked-stop ELF load failed" : detail);
        peanuts::runtime::GuestProcessExecutor stopProcess;
        if (!stopProcess.create(std::move(stopMemory)) ||
            !stopProcess.beginLoading() || !stopProcess.finishLoading() ||
            !stopProcess.registerSvcHandler(
                0x14, "Phase 1.05 controlled blocked-service lifecycle fixture; not a Horizon ABI",
                [](peanuts::cpu::GuestSvcContext&) {
                    return peanuts::cpu::GuestSvcDisposition::Blocked;
                }))
            throw std::runtime_error("blocked-stop process setup failed");
        peanuts::cpu::A64ThreadState stopFirst{};
        stopFirst.pc = stopLoaded.entryPoint;
        stopFirst.sp = stopLoaded.stackPointer;
        peanuts::cpu::A64ThreadState stopSecond{};
        stopSecond.pc = stopLoaded.entryPoint + 4;
        stopSecond.sp = stopLoaded.stackPointer - 0x100;
        peanuts::cpu::A64ThreadState stopThird{};
        stopThird.pc = stopLoaded.entryPoint + 8;
        stopThird.sp = stopLoaded.stackPointer - 0x200;
        if (!stopProcess.addThread(201, stopFirst) ||
            !stopProcess.addThread(202, stopSecond) ||
            !stopProcess.addThread(203, stopThird))
            throw std::runtime_error("blocked-stop guest threads could not be created");
        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            stopScheduler(stopProcess);
        if (!stopScheduler.enqueueReadyThread(201) ||
            !stopScheduler.enqueueReadyThread(202) ||
            !stopScheduler.enqueueReadyThread(203))
            throw std::runtime_error("blocked-stop scheduler admission failed");
        step = stopScheduler.runNextSliceWithServices(100);
        if (step.disposition != decltype(stopScheduler)::Disposition::ThreadBlocked ||
            step.threadId != 201 || stopScheduler.pendingCount() != 2)
            throw std::runtime_error("thread 201 did not block before process termination");
        ++blockedTransitions;
        step = stopScheduler.runNextSliceWithServices(100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord stopBlocked{}, stopCaller{}, stopReady{};
        if (step.disposition != decltype(stopScheduler)::Disposition::ProcessStopped ||
            step.serviceDisposition != peanuts::cpu::GuestSvcDisposition::ProcessExit ||
            stopScheduler.pendingCount() != 0 ||
            stopProcess.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped ||
            !stopProcess.thread(201, stopBlocked) ||
            !stopProcess.thread(202, stopCaller) ||
            !stopProcess.thread(203, stopReady) ||
            stopBlocked.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited ||
            stopCaller.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited ||
            stopReady.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited ||
            stopProcess.activeAdapterCount() != 0 ||
            stopProcess.activeProcessorSlotCount() != 0 ||
            stopProcess.pendingSvcDispatchGuardCount() != 0)
            throw std::runtime_error("ExitProcess did not retire blocked/Ready threads and execution resources");
        processStopRetiredBlocked = true;
        processStopClearedReadyQueue = stopScheduler.pendingCount() == 0;
        if (!processStopClearedReadyQueue ||
            stopScheduler.wakeBlockedThread(201) ||
            stopScheduler.wakeBlockedThread(203))
            throw std::runtime_error("stopped process accepted a wake or retained queue entries");
        ++schedulerTransitions;
        stopProcess.reset();

        stage = "complete";
        ok = peerProgressWhileBlocked && conditionWakeVerified &&
             duplicateWakeRejected && contextPreservedAcrossResume &&
             processStopRetiredBlocked && processStopClearedReadyQueue &&
             blockedTransitions == 2 && successfulWakeups == 1 &&
             schedulerTransitions == 5;
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }

    auto escape = [](const std::string& value) {
        std::string out;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { out.push_back('\\'); out.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) out.push_back(static_cast<char>(ch));
        }
        return out;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << escape(stage) << "\""
        << ",\"detail\":\"" << escape(detail) << "\""
        << ",\"schedulerTransitions\":" << schedulerTransitions
        << ",\"blockedTransitions\":" << blockedTransitions
        << ",\"successfulWakeups\":" << successfulWakeups
        << ",\"peerProgressWhileBlocked\":" << (peerProgressWhileBlocked ? "true" : "false")
        << ",\"conditionWakeVerified\":" << (conditionWakeVerified ? "true" : "false")
        << ",\"duplicateWakeRejected\":" << (duplicateWakeRejected ? "true" : "false")
        << ",\"contextPreservedAcrossResume\":" << (contextPreservedAcrossResume ? "true" : "false")
        << ",\"processStopRetiredBlocked\":" << (processStopRetiredBlocked ? "true" : "false")
        << ",\"processStopClearedReadyQueue\":" << (processStopClearedReadyQueue ? "true" : "false")
        << ",\"executionModel\":\"single-host-thread cooperative diagnostic\""
        << ",\"horizonWaitSynchronization\":false}";
    return env->NewStringUTF(out.str().c_str());
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestSchedulerSyncHandoff(
    JNIEnv* env, jobject) {
    bool ok = false;
    bool fifoMutexHandoffVerified = false;
    bool conditionSignalDeferredForReacquire = false;
    bool conditionMutexReacquireWakeVerified = false;
    bool ownerExitTransferredMutex = false;
    bool wakeQueueExactlyOnce = false;
    bool allSyncStateRetired = false;
    int schedulerSyncTransitions = 0;
    std::string stage = "setup";
    std::string detail;
    try {
        const auto program = makeSvcProgramElf({
            0xd28000e1u,             // thread waiters: MOVZ X1, #7
            svcInstruction(0x14),    // controlled Blocked service
            0xd2800c62u,             // resumed waiters: MOVZ X2, #99
            svcInstruction(0x0A),    // source-verified ExitThread
            0xd28000a3u,             // mutex owner: MOVZ X3, #5
            svcInstruction(0x00),    // cooperative yield
            svcInstruction(0x0A),    // owner exits; scheduler retires its locks
        });
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        peanuts::runtime::StaticElfLoadResult loaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                program.data(), program.size(), *memory, loaded, &detail))
            throw std::runtime_error(detail.empty() ? "sync-handoff ELF load failed" : detail);

        peanuts::runtime::GuestProcessExecutor process;
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("sync-handoff process setup failed");
        if (!process.registerSvcHandler(
                0x14, "Phase 1.06 controlled blocking fixture; not a Horizon SVC ABI",
                [](peanuts::cpu::GuestSvcContext& context) {
                    context.x[5] = 0x5151;
                    return peanuts::cpu::GuestSvcDisposition::Blocked;
                }))
            throw std::runtime_error("blocked-service registration failed");

        peanuts::cpu::A64ThreadState owner{};
        owner.pc = loaded.entryPoint + 16;
        owner.sp = loaded.stackPointer;
        owner.pstate = 0x3c5;
        peanuts::cpu::A64ThreadState mutexWaiter{};
        mutexWaiter.pc = loaded.entryPoint;
        mutexWaiter.sp = loaded.stackPointer - 0x100;
        mutexWaiter.pstate = 0x3c5;
        peanuts::cpu::A64ThreadState conditionWaiter{};
        conditionWaiter.pc = loaded.entryPoint;
        conditionWaiter.sp = loaded.stackPointer - 0x200;
        conditionWaiter.pstate = 0x3c5;
        if (!process.addThread(801, owner) ||
            !process.addThread(802, mutexWaiter) ||
            !process.addThread(803, conditionWaiter))
            throw std::runtime_error("sync-handoff guest threads could not be created");

        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            scheduler(process);
        peanuts::runtime::CooperativeSyncDomain sync;
        if (!scheduler.enqueueReadyThread(801) ||
            !scheduler.enqueueReadyThread(802) ||
            !scheduler.enqueueReadyThread(803))
            throw std::runtime_error("scheduler rejected sync-handoff threads");
        if (sync.lockMutex(900, 801) !=
            peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired)
            throw std::runtime_error("owner could not acquire the FIFO mutex");

        stage = "owner-yields";
        auto step = scheduler.runNextSliceWithServices(100, &sync);
        if (step.disposition != decltype(scheduler)::Disposition::CooperativeYield ||
            step.threadId != 801 || !step.requeued)
            throw std::runtime_error("mutex owner did not reach a cooperative handoff boundary");
        ++schedulerSyncTransitions;

        stage = "mutex-waiter-blocks";
        step = scheduler.runNextSliceWithServices(100, &sync);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord firstWaiter{};
        if (step.disposition != decltype(scheduler)::Disposition::ThreadBlocked ||
            step.threadId != 802 ||
            !process.thread(802, firstWaiter) ||
            firstWaiter.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Blocked ||
            firstWaiter.context.pc != loaded.entryPoint + 8 ||
            firstWaiter.context.x[1] != 7 ||
            firstWaiter.context.x[5] != 0x5151 ||
            sync.lockMutex(900, 802) !=
                peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked)
            throw std::runtime_error("FIFO mutex waiter did not block in both scheduler and sync domain");
        ++schedulerSyncTransitions;

        stage = "condition-waiter-blocks";
        step = scheduler.runNextSliceWithServices(100, &sync);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord conditionSaved{};
        if (step.disposition != decltype(scheduler)::Disposition::ThreadBlocked ||
            step.threadId != 803 ||
            !process.thread(803, conditionSaved) ||
            conditionSaved.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Blocked ||
            sync.lockMutex(901, 803) !=
                peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired ||
            !scheduler.waitConditionAndWake(sync, 902, 901, 803) ||
            !sync.isBlocked(803))
            throw std::runtime_error("condition waiter did not block and release its mutex");
        ++schedulerSyncTransitions;

        stage = "condition-signal-awaits-mutex";
        if (sync.lockMutex(901, 804) !=
            peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired)
            throw std::runtime_error("condition reacquisition contention setup failed");
        if (!scheduler.signalConditionAndWake(sync, 902) ||
            !sync.isBlocked(803) || scheduler.contains(803))
            throw std::runtime_error("condition signal made waiter runnable before mutex reacquisition");
        conditionSignalDeferredForReacquire = true;

        stage = "condition-mutex-reacquire";
        if (!scheduler.unlockMutexAndWake(sync, 901, 804) ||
            sync.isBlocked(803) || !scheduler.contains(803))
            throw std::runtime_error("condition waiter was not admitted after mutex reacquisition");
        conditionMutexReacquireWakeVerified = true;
        ++schedulerSyncTransitions;
        if (scheduler.signalConditionAndWake(sync, 902))
            throw std::runtime_error("empty condition queue produced a duplicate wake");
        if (scheduler.pendingCount() != 2)
            throw std::runtime_error("condition wake inserted more than one scheduler entry");

        stage = "mutex-owner-exit-handoff";
        step = scheduler.runNextSliceWithServices(100, &sync);
        if (step.disposition != decltype(scheduler)::Disposition::ThreadExited ||
            step.threadId != 801 ||
            sync.mutexOwner(900) != 802 ||
            sync.isBlocked(802) ||
            !scheduler.contains(802) ||
            !process.thread(802, firstWaiter) ||
            firstWaiter.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Ready)
            throw std::runtime_error("owner termination did not transfer its FIFO mutex and re-admit waiter 802");
        ownerExitTransferredMutex = true;
        fifoMutexHandoffVerified = true;
        ++schedulerSyncTransitions;

        stage = "condition-waiter-exit";
        step = scheduler.runNextSliceWithServices(100, &sync);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord conditionFinal{};
        if (step.disposition != decltype(scheduler)::Disposition::ThreadExited ||
            step.threadId != 803 ||
            step.exit.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            step.exit.svcNumber != 0x0A ||
            process.thread(803, conditionFinal) ||
            process.threadCount() != 1 || process.liveThreadCount() != 1 ||
            sync.mutexOwner(901) != 0 || sync.conditionWaiterCount(902) != 0)
            throw std::runtime_error("condition waiter did not resume and retire its lock");
        ++schedulerSyncTransitions;

        stage = "mutex-waiter-exit";
        step = scheduler.runNextSliceWithServices(100, &sync);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord mutexFinal{};
        if (step.disposition != decltype(scheduler)::Disposition::ThreadExited ||
            step.threadId != 802 ||
            step.exit.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            step.exit.svcNumber != 0x0A ||
            process.thread(802, mutexFinal) ||
            process.threadCount() != 0 || process.liveThreadCount() != 0 ||
            sync.mutexOwner(900) != 0 || scheduler.pendingCount() != 0)
            throw std::runtime_error("mutex waiter did not resume once and retire its ownership");
        ++schedulerSyncTransitions;
        wakeQueueExactlyOnce = scheduler.pendingCount() == 0 &&
                               !scheduler.contains(802) && !scheduler.contains(803);
        if (!wakeQueueExactlyOnce)
            throw std::runtime_error("ready queue retained duplicate sync wake entries");

        allSyncStateRetired = !sync.isBlocked(801) && !sync.isBlocked(802) &&
                              !sync.isBlocked(803) && sync.mutexOwner(900) == 0 &&
                              sync.mutexOwner(901) == 0 &&
                              sync.mutexWaiterCount(900) == 0 &&
                              sync.mutexWaiterCount(901) == 0 &&
                              sync.conditionWaiterCount(902) == 0;
        if (!allSyncStateRetired)
            throw std::runtime_error("thread termination left stale synchronization ownership or wait state");
        if (!process.requestStop() ||
            process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped)
            throw std::runtime_error("sync-handoff process did not stop cleanly");
        process.reset();

        stage = "complete";
        ok = fifoMutexHandoffVerified && conditionSignalDeferredForReacquire &&
             conditionMutexReacquireWakeVerified && ownerExitTransferredMutex &&
             wakeQueueExactlyOnce && allSyncStateRetired &&
             schedulerSyncTransitions == 7;
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }
    auto escape = [](const std::string& value) {
        std::string out;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { out.push_back('\\'); out.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) out.push_back(static_cast<char>(ch));
        }
        return out;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << escape(stage) << "\""
        << ",\"detail\":\"" << escape(detail) << "\""
        << ",\"schedulerSyncTransitions\":" << schedulerSyncTransitions
        << ",\"fifoMutexHandoffVerified\":" << (fifoMutexHandoffVerified ? "true" : "false")
        << ",\"conditionSignalDeferredForReacquire\":" << (conditionSignalDeferredForReacquire ? "true" : "false")
        << ",\"conditionMutexReacquireWakeVerified\":" << (conditionMutexReacquireWakeVerified ? "true" : "false")
        << ",\"ownerExitTransferredMutex\":" << (ownerExitTransferredMutex ? "true" : "false")
        << ",\"wakeQueueExactlyOnce\":" << (wakeQueueExactlyOnce ? "true" : "false")
        << ",\"allSyncStateRetired\":" << (allSyncStateRetired ? "true" : "false")
        << ",\"executionModel\":\"single-host-thread cooperative diagnostic\""
        << ",\"horizonWaitSynchronization\":false}";
    return env->NewStringUTF(out.str().c_str());
}
