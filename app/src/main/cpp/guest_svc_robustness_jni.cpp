#include "guest_process_executor.h"
#include "guest_process_scheduler.h"
#include "mapped_guest_address_space.h"
#include "static_elf64_aarch64_loader.h"

#include <jni.h>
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
                !process.thread(threadId, saved) || saved.context.x[0] != 42 ||
                saved.context.pc != loaded.entryPoint + 8)
                throw std::runtime_error("scheduler did not complete the ExitThread handoff");
            ++schedulerServiceHandoffs;
            if (!process.thread(threadId, saved) ||
                saved.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited ||
                process.liveThreadCount() != 0 || scheduler.pendingCount() != 0 ||
                process.pendingSvcDispatchGuardCount() != 0)
                throw std::runtime_error("ExitThread did not retire the selected thread, queue entry and SVC replay guard");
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
            handledScheduler.pendingCount() != 0 ||
            !handledProcess.thread(31, handledSaved) ||
            handledSaved.state != peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited ||
            handledSaved.context.x[0] != 43 ||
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
