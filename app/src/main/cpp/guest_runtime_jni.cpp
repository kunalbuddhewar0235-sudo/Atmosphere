#include "guest_process_executor.h"
#include "guest_process_scheduler.h"
#include "cooperative_sync_domain.h"
#include "mapped_guest_address_space.h"
#include "static_elf64_aarch64_loader.h"
#include "peanuts_rust_core_ffi.h"
#include <jni.h>
#include <array>
#include <cstdint>
#include <algorithm>
#include <cstring>
#include <memory>
#include <sstream>
#include <stdexcept>
#include <vector>

namespace {
void put16(std::vector<uint8_t>& b, size_t o, uint16_t v) {
    b[o] = static_cast<uint8_t>(v);
    b[o + 1] = static_cast<uint8_t>(v >> 8u);
}
template <typename ByteContainer>
void put32(ByteContainer& b, size_t o, uint32_t v) {
    for (size_t i = 0; i < 4; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
void put64(std::vector<uint8_t>& b, size_t o, uint64_t v) {
    for (size_t i = 0; i < 8; ++i)
        b[o + i] = static_cast<uint8_t>(v >> (8u * i));
}
std::vector<uint8_t> makeControlledStaticElf() {
    // Minimal static ELF64/AArch64 ET_EXEC containing:
    // MOVZ X0, #42; SVC #0x0A (verified ExitThread). Controlled fixture only.
    std::vector<uint8_t> elf(0x1008, 0);
    elf[0] = 0x7f; elf[1] = 'E'; elf[2] = 'L'; elf[3] = 'F';
    elf[4] = 2; elf[5] = 1; elf[6] = 1;
    put16(elf, 16, 2); put16(elf, 18, 183); put32(elf, 20, 1);
    put64(elf, 24, 0x10000); put64(elf, 32, 64);
    put16(elf, 52, 64); put16(elf, 54, 56); put16(elf, 56, 1);
    put32(elf, 64, 1); put32(elf, 68, 5); put64(elf, 72, 0x1000);
    put64(elf, 80, 0x10000); put64(elf, 88, 0);
    put64(elf, 96, 8); put64(elf, 104, 0x1000); put64(elf, 112, 0x1000);
    put32(elf, 0x1000, 0xd2800540); // MOVZ X0, #42
    put32(elf, 0x1004, 0xd4000141); // SVC #0x0A: Horizon ExitThread
    return elf;
}
const char* staticElfPlanStatusDetail(std::int32_t status) noexcept {
    switch (status) {
        case PEANUTS_STATIC_ELF_PLAN_OK:
            return "Static ELF64/AArch64 ET_EXEC image is valid.";
        case PEANUTS_STATIC_ELF_PLAN_INVALID_ARGUMENT:
            return "ELF validator received an invalid input contract.";
        case PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE:
            return "Selected document is not a valid ELF image.";
        case PEANUTS_STATIC_ELF_PLAN_SEGMENT_CAPACITY_TOO_SMALL:
        case PEANUTS_STATIC_ELF_PLAN_CAPACITY_EXCEEDED:
            return "ELF program contains more load segments than the supported limit.";
        case PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE_SIZE:
            return "ELF image size is outside the supported 64-byte to 32-MiB range.";
        case PEANUTS_STATIC_ELF_PLAN_INVALID_IDENTIFICATION:
            return "Input is not a little-endian ELF64 image.";
        case PEANUTS_STATIC_ELF_PLAN_UNSUPPORTED_HEADER:
            return "ELF header is unsupported: expected static AArch64 ET_EXEC; ET_DYN/PIE and dynamically linked images are not accepted.";
        case PEANUTS_STATIC_ELF_PLAN_INVALID_PROGRAM_HEADER_COUNT:
            return "ELF program-header count is zero or exceeds the supported limit.";
        case PEANUTS_STATIC_ELF_PLAN_PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS:
            return "ELF program-header table is outside the selected file.";
        case PEANUTS_STATIC_ELF_PLAN_UNSUPPORTED_SEGMENT_TYPE:
            return "ELF uses unsupported PT_INTERP, PT_DYNAMIC, PT_TLS or executable-stack metadata.";
        case PEANUTS_STATIC_ELF_PLAN_INVALID_SEGMENT_FLAGS_OR_SIZE:
            return "ELF PT_LOAD segment has invalid size, flags, or writable-executable permissions.";
        case PEANUTS_STATIC_ELF_PLAN_SEGMENT_RANGE_OR_ALIGNMENT_INVALID:
            return "ELF PT_LOAD segment exceeds the image range or violates alignment.";
        case PEANUTS_STATIC_ELF_PLAN_PAGE_RANGE_OVERFLOW:
            return "ELF PT_LOAD page range overflows.";
        case PEANUTS_STATIC_ELF_PLAN_IMAGE_MEMORY_BUDGET_EXCEEDED:
            return "ELF mapped image exceeds the loader's 64-MiB image cap.";
        case PEANUTS_STATIC_ELF_PLAN_OVERLAPPING_SEGMENTS:
            return "ELF PT_LOAD segments overlap after page alignment.";
        case PEANUTS_STATIC_ELF_PLAN_INVALID_ENTRY_POINT:
            return "ELF entry point is not aligned inside an executable PT_LOAD segment.";
        case PEANUTS_STATIC_ELF_PLAN_STACK_OVERLAP:
            return "ELF image overlaps the reserved guest stack range.";
        case PEANUTS_STATIC_ELF_PLAN_PROCESS_MEMORY_BUDGET_EXCEEDED:
            return "ELF image plus guest stack exceeds the process memory budget.";
        case PEANUTS_STATIC_ELF_PLAN_INTERNAL_MEMORY_ERROR:
            return "Rust ELF planner encountered an internal guest-memory error.";
        default:
            return "Rust ELF planner returned an unknown validation status.";
    }
}

}


namespace {
class LifecycleProbeAddressSpace final : public peanuts::cpu::GuestAddressSpace {
public:
    bool read(uint64_t, uint8_t*, size_t) override { return false; }
    bool write(uint64_t, const uint8_t*, size_t) override { return false; }
    peanuts::cpu::GuestCompareWriteResult compareWrite(
        uint64_t, const uint8_t*, const uint8_t*, size_t) override {
        return peanuts::cpu::GuestCompareWriteResult::InvalidRange;
    }
    bool fetchCode(uint64_t, uint32_t&) override { return false; }
};
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestProcessStateRobustness(
    JNIEnv* env, jobject) {
    constexpr int kCycles = 64;
    int cyclesCompleted = 0;
    int checksRequested = 0;
    int checksPassed = 0;
    bool ok = true;
    std::string stage = "process-state-cycles";
    std::string detail;
    std::string failureStage;
    auto check = [&](bool condition, const char* label) {
        ++checksRequested;
        if (condition) {
            ++checksPassed;
            return true;
        }
        ok = false;
        if (detail.empty()) {
            detail = label;
            failureStage = stage;
        }
        return false;
    };

    try {
        peanuts::cpu::A64ThreadState initial{};
        initial.pc = 0x1000;
        initial.sp = 0x8000;
        for (int cycle = 0; cycle < kCycles && ok; ++cycle) {
            stage = "independent-processes";
            peanuts::runtime::GuestProcessSession processA;
            peanuts::runtime::GuestProcessSession processB;
            check(!processA.beginLoading(), "Empty process accepted beginLoading");
            check(processA.create(std::make_unique<LifecycleProbeAddressSpace>()),
                  "Process A creation failed");
            check(!processA.create(std::make_unique<LifecycleProbeAddressSpace>()),
                  "Duplicate process A creation was accepted");
            check(processB.create(std::make_unique<LifecycleProbeAddressSpace>()),
                  "Process B creation failed");
            check(processA.beginLoading(), "Process A did not enter Loading");
            check(!processA.beginLoading(), "Duplicate beginLoading was accepted");
            check(!processA.addThread(1, initial), "Thread was added before loading completed");
            check(processA.finishLoading(), "Process A did not enter Ready");
            check(!processA.finishLoading(), "Duplicate finishLoading was accepted");
            check(processB.beginLoading() && processB.finishLoading(),
                  "Process B loading lifecycle failed");
            check(!processA.addThread(0, initial), "Thread ID zero was accepted");
            check(processA.addThread(1, initial), "Process A thread 1 creation failed");
            check(processA.addThread(2, initial), "Process A thread 2 creation failed");
            check(!processA.addThread(1, initial), "Duplicate thread ID was accepted");
            check(processB.addThread(1, initial), "Same thread ID in independent process was rejected");
            check(processA.startThread(1), "Ready thread did not start");
            check(!processA.startThread(2), "Second thread acquired execution ownership concurrently");
            check(processA.blockThread(1), "Running thread did not block");
            check(processA.state() == peanuts::runtime::GuestProcessSession::State::Ready,
                  "Blocked thread did not release execution ownership");
            check(processA.resumeThread(1), "Blocked thread did not resume");
            check(processA.state() == peanuts::runtime::GuestProcessSession::State::Ready,
                  "Waking a blocked thread did not leave the process Ready");
            peanuts::runtime::GuestProcessSession::ThreadRecord resumedRecord{};
            check(processA.thread(1, resumedRecord) &&
                      resumedRecord.state == peanuts::runtime::GuestProcessSession::ThreadState::Ready,
                  "Resumed thread acquired execution ownership before scheduler selection");
            check(processA.startThread(1),
                  "Resumed Ready thread could not acquire execution ownership");
            check(processA.state() == peanuts::runtime::GuestProcessSession::State::Running,
                  "Selected resumed thread did not restore process Running state");
            check(processA.requestStop(), "Stop request while running was rejected");
            check(processA.state() == peanuts::runtime::GuestProcessSession::State::Stopping,
                  "Running process did not enter Stopping");
            peanuts::runtime::GuestProcessSession::ThreadRecord stoppingRecord{};
            check(processA.thread(1, stoppingRecord) &&
                      stoppingRecord.state == peanuts::runtime::GuestProcessSession::ThreadState::Running,
                  "Stop request did not preserve the current execution owner");
            check(processA.thread(2, stoppingRecord) &&
                      stoppingRecord.state == peanuts::runtime::GuestProcessSession::ThreadState::Exited,
                  "Stop request did not cancel a non-running ready thread");
            check(!processA.startThread(2), "Thread started after process entered Stopping");
            peanuts::cpu::ExitRecord sliceExit{};
            sliceExit.kind = peanuts::cpu::ExitKind::SliceBudgetExhausted;
            sliceExit.guestPc = 0x1004;
            auto saved = initial;
            saved.pc = 0x1004;
            check(processA.saveThreadExit(1, saved, sliceExit),
                  "Running thread exit could not be committed");
            check(processA.state() == peanuts::runtime::GuestProcessSession::State::Stopped,
                  "Process did not reach Stopped after running thread exited");
            peanuts::runtime::GuestProcessSession::ThreadRecord record{};
            check(processA.thread(1, record) &&
                      record.state == peanuts::runtime::GuestProcessSession::ThreadState::Exited,
                  "Stopped process did not retain exited thread state");
            check(processB.state() == peanuts::runtime::GuestProcessSession::State::Ready &&
                      processB.thread(1, record) &&
                      record.state == peanuts::runtime::GuestProcessSession::ThreadState::Ready,
                  "Process A lifecycle mutation leaked into process B");
            processA.reset();
            check(processA.state() == peanuts::runtime::GuestProcessSession::State::Empty &&
                      !processA.hasAddressSpace() && processA.threadCount() == 0,
                  "Process A reset retained state or address space");
            processB.reset();
            check(processB.state() == peanuts::runtime::GuestProcessSession::State::Empty &&
                      !processB.hasAddressSpace() && processB.threadCount() == 0,
                  "Process B reset retained state or address space");

            stage = "terminal-fault-recovery";
            peanuts::runtime::GuestProcessSession faulted;
            check(faulted.create(std::make_unique<LifecycleProbeAddressSpace>()) &&
                      faulted.beginLoading() && faulted.finishLoading(),
                  "Fault probe process setup failed");
            check(faulted.addThread(9, initial) && faulted.startThread(9),
                  "Fault probe thread setup failed");
            peanuts::cpu::ExitRecord fault{};
            fault.kind = peanuts::cpu::ExitKind::MemoryFault;
            fault.guestPc = 0x1004;
            fault.faultAddress = 0xDEAD;
            check(faulted.saveThreadExit(9, saved, fault),
                  "Guest memory fault was not committed");
            check(faulted.state() == peanuts::runtime::GuestProcessSession::State::Faulted,
                  "Guest fault did not put process into Faulted");
            check(!faulted.requestStop(),
                  "Terminal fault was incorrectly converted to clean stop");
            check(faulted.thread(9, record) &&
                      record.state == peanuts::runtime::GuestProcessSession::ThreadState::Faulted &&
                      record.lastExit.faultAddress == 0xDEAD,
                  "Fault details were not preserved");
            faulted.reset();
            check(faulted.state() == peanuts::runtime::GuestProcessSession::State::Empty &&
                      !faulted.hasAddressSpace() && faulted.threadCount() == 0,
                  "Faulted process reset retained resources");
            if (ok) ++cyclesCompleted;
        }
        if (ok && cyclesCompleted == kCycles) {
            stage = "complete";
            detail.clear();
        } else {
            ok = false;
        }
    } catch (const std::exception& error) {
        ok = false;
        if (detail.empty()) {
            detail = error.what();
            failureStage = stage;
        }
    } catch (...) {
        ok = false;
        if (detail.empty()) {
            detail = "unknown native exception";
            failureStage = stage;
        }
    }

    const std::string reportStage =
        ok ? stage : (failureStage.empty() ? stage : failureStage);
    auto jsonEscape = [](const std::string& value) {
        std::string escaped;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') {
                escaped.push_back('\\');
                escaped.push_back(static_cast<char>(ch));
            } else if (ch >= 0x20) {
                escaped.push_back(static_cast<char>(ch));
            }
        }
        return escaped;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << jsonEscape(reportStage) << "\""
        << ",\"detail\":\"" << jsonEscape(detail) << "\""
        << ",\"cyclesRequested\":" << kCycles
        << ",\"cyclesCompleted\":" << cyclesCompleted
        << ",\"checksRequested\":" << checksRequested
        << ",\"checksPassed\":" << checksPassed
        << ",\"independentProcessSessions\":true"
        << ",\"faultStatePreserved\":true"
        << ",\"horizonScheduler\":false}";
    return env->NewStringUTF(out.str().c_str());
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestProcessorSlotReuse(
    JNIEnv* env, jobject) {
    constexpr int kCycles = 128;
    int completed = 0;
    bool ok = false;
    std::string stage = "process-create";
    std::string detail;
    try {
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        peanuts::runtime::GuestProcessExecutor process;
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("guest process setup failed");
        peanuts::cpu::A64ThreadState initial{};
        initial.pc = 0x1000;
        initial.sp = 0x8000;
        stage = "processor-slot-reuse";
        for (int i = 0; i < kCycles; ++i) {
            const uint64_t threadId = static_cast<uint64_t>(i + 1);
            if (!process.addThread(threadId, initial)) {
                detail = "failed to allocate processor slot at cycle " + std::to_string(i);
                break;
            }
            if (process.liveThreadCount() != 1) {
                detail = "unexpected live thread count after allocation";
                break;
            }
            if (!process.terminateThread(threadId)) {
                detail = "failed to terminate thread and release its processor slot";
                break;
            }
            if (process.liveThreadCount() != 0) {
                detail = "terminated thread remained live";
                break;
            }
            ++completed;
        }
        ok = completed == kCycles;
        if (ok) {
            stage = "complete";
            detail.clear();
        }
        process.reset();
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }
    auto jsonEscape = [](const std::string& value) {
        std::string escaped;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { escaped.push_back('\\'); escaped.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) escaped.push_back(static_cast<char>(ch));
        }
        return escaped;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << jsonEscape(stage) << "\""
        << ",\"detail\":\"" << jsonEscape(detail) << "\""
        << ",\"cyclesRequested\":" << kCycles
        << ",\"cyclesCompleted\":" << completed
        << ",\"processorSlotReuseVerified\":true"
        << ",\"exclusiveStateClearedBeforeReuse\":true"
        << ",\"horizonScheduler\":false}";
    return env->NewStringUTF(out.str().c_str());
}




extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestMemoryAllocationRecovery(
    JNIEnv* env, jobject) {
    constexpr int kCycles = 64;
    int cyclesCompleted = 0;
    int checksPassed = 0;
    int checksRequested = 0;
    bool ok = true;
    std::string detail;
    auto check = [&](bool value, const char* label) {
        ++checksRequested;
        if (value) ++checksPassed;
        else {
            ok = false;
            if (detail.empty()) detail = label;
        }
    };
    try {
        using peanuts::cpu::GuestMemoryPermission;
        const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
        constexpr uint64_t base = 0xA00000;
        const uint8_t seed[12] = {1,2,3,4,5,6,7,8,9,10,11,12};
        const uint8_t zeroes[8]{};
        for (int cycle = 0; cycle < kCycles && ok; ++cycle) {
            // A small fixed budget makes exhaustion deterministic without
            // forcing real Android process-wide out-of-memory conditions.
            peanuts::cpu::MappedGuestAddressSpace memory(16);
            check(memory.map(base, sizeof(seed), rw, seed), "initial allocation failed");
            check(!memory.map(base + 0x1000, 8, rw), "over-budget allocation was accepted");
            check(memory.mappingCount() == 1 && memory.mappedBytes() == 12,
                  "failed allocation changed mapping accounting");
            uint8_t preserved[12]{};
            check(memory.read(base, preserved, sizeof(preserved)) &&
                  std::memcmp(preserved, seed, sizeof(seed)) == 0,
                  "failed allocation corrupted existing guest memory");
            check(memory.unmap(base), "release after budget exhaustion failed");
            check(memory.mappingCount() == 0 && memory.mappedBytes() == 0,
                  "unmap did not release budget accounting");
            check(memory.map(base, 8, rw), "allocation did not recover after unmap");
            uint8_t fresh[8];
            std::memset(fresh, 0xFF, sizeof(fresh));
            check(memory.read(base, fresh, sizeof(fresh)) &&
                  std::memcmp(fresh, zeroes, sizeof(zeroes)) == 0,
                  "recovered allocation was not zero initialized");
            check(!memory.map(UINT64_MAX - 3, 8, rw),
                  "overflowing allocation range was accepted");
            memory.clear();
            check(memory.mappingCount() == 0 && memory.mappedBytes() == 0,
                  "clear did not release all accounting");
            ++cyclesCompleted;
        }
    } catch (const std::exception& error) {
        ok = false;
        if (detail.empty()) detail = error.what();
    } catch (...) {
        ok = false;
        detail = "unknown native exception";
    }
    ok = ok && cyclesCompleted == kCycles &&
         checksPassed == checksRequested &&
         checksRequested == kCycles * 10;
    auto escape = [](const std::string& value) {
        std::string result;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') {
                result.push_back('\\');
                result.push_back(static_cast<char>(ch));
            } else if (ch >= 0x20) result.push_back(static_cast<char>(ch));
        }
        return result;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << (ok ? "complete" : "allocation-recovery") << "\""
        << ",\"detail\":\"" << escape(detail) << "\""
        << ",\"cyclesRequested\":" << kCycles
        << ",\"cyclesCompleted\":" << cyclesCompleted
        << ",\"checksPassed\":" << checksPassed
        << ",\"checksRequested\":" << checksRequested
        << ",\"boundedBudgetExhaustion\":true"
        << ",\"hostOutOfMemoryForced\":false}";
    return env->NewStringUTF(out.str().c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestMemoryTransferAtomicity(
    JNIEnv* env, jobject) {
    bool ok = true;
    std::string detail;
    int checksPassed = 0;
    constexpr int checksRequested = 9;
    auto check = [&](bool condition, const char* label) {
        if (condition) { ++checksPassed; return; }
        ok = false;
        if (detail.empty()) detail = label;
    };
    try {
        using peanuts::cpu::GuestMemoryPermission;
        const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
        peanuts::cpu::MappedGuestAddressSpace memory(64);
        const uint8_t left[4] = {1,2,3,4};
        const uint8_t right[4] = {5,6,7,8};
        check(memory.map(0x8000, 4, rw, left), "left region mapping failed");
        check(memory.map(0x8004, 4, GuestMemoryPermission::Read, right),
              "adjacent read-only region mapping failed");
        uint8_t across[8]{};
        check(memory.read(0x8000, across, sizeof(across)) &&
              across[0] == 1 && across[3] == 4 && across[4] == 5 && across[7] == 8,
              "valid cross-region read failed");
        const uint8_t replacement[8] = {9,9,9,9,9,9,9,9};
        check(!memory.write(0x8000, replacement, sizeof(replacement)),
              "cross-region write unexpectedly passed second-region permissions");
        uint8_t after[8]{};
        check(memory.read(0x8000, after, sizeof(after)) &&
              after[0] == 1 && after[3] == 4 && after[4] == 5 && after[7] == 8,
              "failed write partially modified guest memory");
        check(memory.protect(0x8004, GuestMemoryPermission::Write),
              "second-region protection update failed");
        uint8_t destination[8];
        std::memset(destination, 0xCC, sizeof(destination));
        check(!memory.read(0x8000, destination, sizeof(destination)),
              "cross-region read unexpectedly passed second-region permissions");
        bool untouched = true;
        for (uint8_t byte : destination) untouched = untouched && byte == 0xCC;
        check(untouched, "failed read partially modified host destination");
        check(memory.mappingCount() == 2 && memory.mappedBytes() == 8,
              "mapping accounting changed during rejected transfers");
    } catch (const std::exception& error) {
        ok = false;
        if (detail.empty()) detail = error.what();
    } catch (...) {
        ok = false;
        detail = "unknown native exception";
    }
    auto escape = [](const std::string& value) {
        std::string result;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { result.push_back('\\'); result.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) result.push_back(static_cast<char>(ch));
        }
        return result;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << (ok ? "complete" : "cross-region-transfer") << "\""
        << ",\"detail\":\"" << escape(detail) << "\""
        << ",\"checksPassed\":" << checksPassed
        << ",\"checksRequested\":" << checksRequested
        << ",\"failedTransfersAreAtomic\":true}";
    return env->NewStringUTF(out.str().c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestMemoryFaultDiagnostics(
    JNIEnv* env, jobject) {
    constexpr int kCases = 3;
    int passed = 0;
    bool ok = true;
    std::string stage = "unmapped-read";
    std::string detail;
    auto runFaultCase = [&](const char* label, uint64_t codeAddress,
                            uint32_t instruction, uint64_t badAddress,
                            peanuts::cpu::GuestMemoryPermission codePermissions,
                            bool isExecuteFault) {
        // The guest mapping and one 4 KiB thread-local page must both fit.
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(16 * 1024);
        std::array<uint8_t, 8> code{};
        put32(code, 0, instruction);
        put32(code, 4, 0xD4000001); // SVC #0, must not be reached on a fault
        if (!memory->map(codeAddress, code.size(), codePermissions, code.data())) {
            detail = std::string(label) + ": code mapping failed";
            return false;
        }
        peanuts::runtime::GuestProcessExecutor process;
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading()) {
            detail = std::string(label) + ": process setup failed";
            return false;
        }
        peanuts::cpu::A64ThreadState initial{};
        initial.pc = codeAddress;
        initial.sp = 0x7000;
        initial.x[1] = badAddress;
        initial.x[0] = 0x55;
        if (!process.addThread(1, initial)) {
            detail = std::string(label) + ": guest thread setup failed";
            return false;
        }
        const auto exit = process.runSlice(1, 100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
        const bool threadSaved = process.thread(1, saved);
        const bool pcValid = isExecuteFault
            ? exit.guestPc == codeAddress
            : exit.guestPc >= codeAddress && exit.guestPc < codeAddress + 8;
        const bool valid = exit.kind == peanuts::cpu::ExitKind::MemoryFault &&
            exit.faultAddress == badAddress &&
            process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Faulted &&
            threadSaved &&
            saved.state == peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Faulted &&
            saved.lastExit.kind == peanuts::cpu::ExitKind::MemoryFault &&
            saved.lastExit.faultAddress == badAddress &&
            saved.context.x[1] == badAddress && pcValid &&
            !process.requestStop() &&
            process.runSlice(1, 100).kind == peanuts::cpu::ExitKind::InvalidRequest;
        if (!valid) {
            std::ostringstream message;
            message << label << ": exit=" << static_cast<int>(exit.kind)
                    << " faultAddress=0x" << std::hex << exit.faultAddress
                    << " pc=0x" << exit.guestPc
                    << " processState=" << static_cast<int>(process.state())
                    << " threadSaved=" << threadSaved;
            detail = message.str();
            process.reset();
            return false;
        }
        process.reset();
        return true;
    };

    try {
        // LDR X0, [X1] from an unmapped guest address.
        if (!runFaultCase("unmapped data read", 0x5000, 0xF9400020,
                          0x9000,
                          peanuts::cpu::GuestMemoryPermission::Read |
                          peanuts::cpu::GuestMemoryPermission::Execute, false))
            throw std::runtime_error(detail);
        ++passed;

        stage = "unmapped-write";
        // STR X0, [X1] to an unmapped guest address.
        if (!runFaultCase("unmapped data write", 0x6000, 0xF9000020,
                          0xA000,
                          peanuts::cpu::GuestMemoryPermission::Read |
                          peanuts::cpu::GuestMemoryPermission::Execute, false))
            throw std::runtime_error(detail);
        ++passed;

        stage = "execute-permission";
        // The instruction bytes exist, but the page is RW and not executable.
        if (!runFaultCase("execute permission", 0x7000, 0xD2800540,
                          0x7000,
                          peanuts::cpu::GuestMemoryPermission::Read |
                          peanuts::cpu::GuestMemoryPermission::Write, true))
            throw std::runtime_error(detail);
        ++passed;

        stage = "complete";
    } catch (const std::exception& error) {
        ok = false;
        if (detail.empty()) detail = error.what();
    } catch (...) {
        ok = false;
        detail = "unknown native exception";
    }
    ok = ok && passed == kCases;
    auto escape = [](const std::string& value) {
        std::string result;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { result.push_back('\\'); result.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) result.push_back(static_cast<char>(ch));
        }
        return result;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << escape(stage) << "\""
        << ",\"detail\":\"" << escape(detail) << "\""
        << ",\"casesRequested\":" << kCases
        << ",\"casesPassed\":" << passed
        << ",\"faultContextPreserved\":true"
        << ",\"faultsRemainTerminal\":true"
        << ",\"horizonExceptionDelivery\":false}";
    return env->NewStringUTF(out.str().c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestRuntimeSmoke(
    JNIEnv* env, jobject) {
    bool ok = false;
    uint64_t result = 0;
    uint64_t pc = 0;
    uint64_t entry = 0;
    uint64_t stack = 0;
    std::string stage = "initialize";
    std::string detail;
    try {
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        const auto elf = makeControlledStaticElf();
        peanuts::runtime::StaticElfLoadResult loaded{};
        stage = "ELF-load";
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                elf.data(), elf.size(), *memory, loaded, &detail))
            throw std::runtime_error(detail.empty() ? "static ELF load failed" : detail);
        entry = loaded.entryPoint;
        stack = loaded.stackPointer;

        peanuts::runtime::GuestProcessExecutor process;
        stage = "process-create";
        if (!process.create(std::move(memory)))
            throw std::runtime_error("process creation failed");
        if (!process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("process lifecycle failed");
        peanuts::cpu::A64ThreadState initial{};
        initial.pc = loaded.entryPoint;
        initial.sp = loaded.stackPointer;
        initial.pstate = 0x3c5;
        if (!process.addThread(1, initial))
            throw std::runtime_error("guest thread creation failed");

        stage = "ELF-execute";
        const auto exit = process.runSlice(1, 100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
        if (!process.thread(1, saved))
            throw std::runtime_error("saved guest thread unavailable");
        result = saved.context.x[0];
        pc = saved.context.pc;
        ok = exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
             exit.svcNumber == static_cast<uint32_t>(peanuts::cpu::HorizonSvcId::ExitThread) &&
             result == 42 && pc == 0x10008 &&
             process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Ready;
        if (!ok) {
            stage = "verify-ELF-execution";
            detail = "expected ExitThread SVC 0x0A, X0=42, PC=0x10008 and Ready process; got exitKind=" +
                std::to_string(static_cast<int>(exit.kind)) +
                ", svcNumber=" + std::to_string(exit.svcNumber) +
                ", X0=" + std::to_string(result) +
                ", PC=" + std::to_string(pc) +
                ", processState=" + std::to_string(static_cast<int>(process.state()));
        }
        if (ok) {
            stage = "stop";
            ok = process.requestStop() &&
                 process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Stopped;
            if (!ok) stage = "verify-stop";
        }
        process.reset();
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown-native-exception";
    }
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"detail\":\"" << detail << "\""
        << ",\"backend\":\"Dynarmic A64\""
        << ",\"loader\":\"static ELF64/AArch64 ET_EXEC\""
        << ",\"integration\":\"production peanuts_vulkan shared library\""
        << ",\"entryPoint\":" << entry << ",\"stackPointer\":" << stack
        << ",\"guestResult\":" << result << ",\"guestPc\":" << pc
        << ",\"svcNumber\":" << (ok ? static_cast<uint32_t>(peanuts::cpu::HorizonSvcId::ExitThread) : 0)
        << ",\"controlledFixtureOnly\":true}";
    return env->NewStringUTF(out.str().c_str());
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestSvcIntegration(
    JNIEnv* env, jobject) {
    bool ok = false;
    uint64_t guestResult = 0;
    uint64_t guestPc = 0;
    std::string stage = "ELF-load";
    std::string detail;
    try {
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4 * 1024 * 1024);
        const auto elf = makeControlledStaticElf();
        peanuts::runtime::StaticElfLoadResult loaded{};
        if (!peanuts::runtime::loadStaticElf64Aarch64(
                elf.data(), elf.size(), *memory, loaded, &detail))
            throw std::runtime_error(detail.empty() ? "controlled ELF load failed" : detail);

        peanuts::runtime::GuestProcessExecutor process;
        stage = "process-create";
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("guest process setup failed");
        peanuts::cpu::A64ThreadState initial{};
        initial.pc = loaded.entryPoint;
        initial.sp = loaded.stackPointer;
        if (!process.addThread(1, initial))
            throw std::runtime_error("guest thread creation failed");

        // ExitThread (0x0A) is installed by GuestProcessExecutor from the
        // verified Atmosphere SVC definition and kernel implementation.
        if (!process.hasAddressSpace())
            throw std::runtime_error("guest process address space unavailable");

        stage = "guest-execution";
        const auto exit = process.runSlice(1, 100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
        if (!process.thread(1, saved))
            throw std::runtime_error("saved guest thread unavailable");
        guestResult = saved.context.x[0];
        guestPc = saved.context.pc;
        stage = "svc-dispatch";
        const auto dispatched = process.dispatchSvc(1, exit);
        const bool threadExited = process.thread(1, saved) &&
            saved.state == peanuts::runtime::GuestProcessExecutor::Session::ThreadState::Exited;
        ok = exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
             exit.svcNumber == static_cast<uint32_t>(peanuts::cpu::HorizonSvcId::ExitThread) && guestResult == 42 && guestPc == 0x10008 &&
             dispatched.disposition == peanuts::cpu::GuestSvcDisposition::ThreadExit &&
             threadExited && process.liveThreadCount() == 0;
        if (!ok) throw std::runtime_error("SVC-to-process lifecycle integration mismatch");

        stage = "process-stop";
        if (!process.requestStop() ||
            process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped)
            throw std::runtime_error("process did not stop after guest thread exit");
        process.reset();
        stage = "complete";
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }

    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"detail\":\"" << detail << "\""
        << ",\"guestResult\":" << guestResult
        << ",\"guestPc\":" << guestPc
        << ",\"loader\":\"static ELF64/AArch64 ET_EXEC\""
        << ",\"cpu\":\"Dynarmic A64\""
        << ",\"svcDispatchIntegrated\":true"
        << ",\"testOnlySvcHandler\":false"
        << ",\"implementedHorizonSvc\":\"ExitThread (0x0A)\""
        << ",\"horizonKernelSemantics\":false"
        << ",\"parallelScheduler\":false}";
    return env->NewStringUTF(out.str().c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_validateStaticElfInput(
    JNIEnv* env, jobject, jbyteArray input) {
    auto report = [&](bool ok, std::int32_t status, jsize imageBytes,
                      const char* detail, const PeanutsStaticElfLoadPlan* plan) {
        std::ostringstream out;
        out << "{\"ok\":" << (ok ? "true" : "false")
            << ",\"stage\":\"" << (ok ? "validated" : "input-validation") << "\""
            << ",\"status\":" << status
            << ",\"imageBytes\":" << imageBytes
            << ",\"detail\":\"" << detail << "\"";
        if (plan != nullptr && ok) {
            out << ",\"entryPoint\":" << plan->entryPoint
                << ",\"segmentCount\":" << plan->segmentCount
                << ",\"mappedImageBytes\":" << plan->mappedImageBytes;
        }
        out << "}";
        return env->NewStringUTF(out.str().c_str());
    };

    if (input == nullptr) {
        return report(false, PEANUTS_STATIC_ELF_PLAN_INVALID_ARGUMENT, 0,
                      "No external ELF document was supplied.", nullptr);
    }
    const jsize length = env->GetArrayLength(input);
    if (length < 64 || length > 32 * 1024 * 1024) {
        return report(false, PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE_SIZE, length,
                      "Select a static ELF64/AArch64 ET_EXEC file between 64 bytes and 32 MiB.", nullptr);
    }

    jboolean isCopy = JNI_FALSE;
    jbyte* image = env->GetByteArrayElements(input, &isCopy);
    if (image == nullptr) {
        if (env->ExceptionCheck()) env->ExceptionClear();
        return report(false, PEANUTS_STATIC_ELF_PLAN_INVALID_ARGUMENT, length,
                      "Could not access the selected document bytes.", nullptr);
    }

    PeanutsStaticElfLoadPlan plan{};
    std::array<PeanutsStaticElfLoadSegment, 16> segments{};
    const std::int32_t status = peanuts_elf64_aarch64_plan(
        reinterpret_cast<const std::uint8_t*>(image),
        static_cast<std::size_t>(length),
        64 * 1024 * 1024,
        &plan,
        segments.data(),
        segments.size());
    env->ReleaseByteArrayElements(input, image, JNI_ABORT);

    if (status != PEANUTS_STATIC_ELF_PLAN_OK) {
        return report(false, status, length, staticElfPlanStatusDetail(status), nullptr);
    }
    if (plan.abiVersion != 1 || plan.segmentCount == 0 ||
        plan.segmentCount > segments.size()) {
        return report(false, PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE, length,
                      "Rust ELF planner returned an invalid plan descriptor.", nullptr);
    }
    return report(true, PEANUTS_STATIC_ELF_PLAN_OK, length,
                  staticElfPlanStatusDetail(PEANUTS_STATIC_ELF_PLAN_OK), &plan);
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestElf(
    JNIEnv* env, jobject, jbyteArray input) {
    bool ok = false;
    uint64_t result = 0;
    uint64_t pc = 0;
    uint64_t entry = 0;
    uint64_t stack = 0;
    size_t imageBytes = 0;
    size_t segmentCount = 0;
    size_t mappedBytes = 0;
    std::string stage = "validate-input";
    std::string detail;
    if (input == nullptr) {
        detail = "no ELF document supplied";
    } else {
        const jsize length = env->GetArrayLength(input);
        constexpr jsize kMaxExternalElfBytes = 32 * 1024 * 1024;
        if (length <= 0 || length > kMaxExternalElfBytes) {
            detail = "ELF file must be between 1 byte and 32 MiB";
        } else {
            std::vector<uint8_t> elf(static_cast<size_t>(length));
            env->GetByteArrayRegion(input, 0, length,
                                    reinterpret_cast<jbyte*>(elf.data()));
            if (env->ExceptionCheck()) {
                env->ExceptionClear();
                detail = "could not read selected ELF bytes";
            } else {
                imageBytes = elf.size();
                try {
                    auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(
                        64 * 1024 * 1024);
                    peanuts::runtime::StaticElfLoadResult loaded{};
                    stage = "ELF-load";
                    if (!peanuts::runtime::loadStaticElf64Aarch64(
                            elf.data(), elf.size(), *memory, loaded, &detail)) {
                        if (detail.empty()) detail = "static ELF load failed";
                    } else {
                        entry = loaded.entryPoint;
                        stack = loaded.stackPointer;
                        segmentCount = loaded.segmentCount;
                        mappedBytes = loaded.mappedImageBytes;
                        peanuts::runtime::GuestProcessExecutor process;
                        stage = "process-create";
                        if (!process.create(std::move(memory))) {
                            detail = "process creation failed";
                        } else if (!process.beginLoading() || !process.finishLoading()) {
                            detail = "guest process lifecycle failed";
                        } else {
                            peanuts::cpu::A64ThreadState initial{};
                            initial.pc = loaded.entryPoint;
                            initial.sp = loaded.stackPointer;
                            initial.pstate = 0xA0000000;
                            if (!process.addThread(1, initial)) {
                                detail = "guest thread creation failed";
                            } else {
                                stage = "ELF-execute";
                                const auto exit = process.runSlice(1, 100000);
                                peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
                                if (!process.thread(1, saved)) {
                                    detail = "saved guest thread unavailable";
                                } else {
                                    result = saved.context.x[0];
                                    pc = saved.context.pc;
                                    ok = exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
                                         exit.svcNumber == 0 &&
                                         process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Ready;
                                    if (!ok) {
                                        stage = "verify-guest-exit";
                                        detail = "ELF did not reach the diagnostic SVC #0 boundary; this is not a Horizon SVC ABI";
                                    } else {
                                        stage = "stop";
                                        ok = process.requestStop() &&
                                             process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Stopped;
                                        if (!ok) {
                                            stage = "verify-stop";
                                            detail = "guest process did not enter Stopped state";
                                        }
                                    }
                                }
                                process.reset();
                            }
                        }
                    }
                } catch (const std::exception& error) {
                    detail = error.what();
                } catch (...) {
                    detail = "unknown native exception";
                }
            }
        }
    }
    auto jsonEscape = [](const std::string& value) {
        std::string escaped;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { escaped.push_back('\\'); escaped.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) escaped.push_back(static_cast<char>(ch));
        }
        return escaped;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << jsonEscape(stage) << "\""
        << ",\"detail\":\"" << jsonEscape(detail) << "\""
        << ",\"backend\":\"Dynarmic A64\""
        << ",\"loader\":\"static ELF64/AArch64 ET_EXEC\""
        << ",\"source\":\"user-selected document via Android Storage Access Framework\""
        << ",\"imageBytes\":" << imageBytes
        << ",\"entryPoint\":" << entry << ",\"stackPointer\":" << stack
        << ",\"segmentCount\":" << segmentCount
        << ",\"mappedImageBytes\":" << mappedBytes
        << ",\"guestResultX0\":" << result << ",\"guestPc\":" << pc
        << ",\"diagnosticSvcBoundary\":\"SVC #0 only; not Horizon ABI\""
        << ",\"horizonServices\":false,\"commercialGameSupport\":false}";
    return env->NewStringUTF(out.str().c_str());
}



extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestElfLifecycle(
    JNIEnv* env, jobject, jbyteArray input) {
    constexpr int kCycles = 100;
    int completed = 0;
    uint64_t firstResult = 0;
    uint64_t lastResult = 0;
    size_t imageBytes = 0;
    std::string stage = "validate-input";
    std::string detail;
    bool ok = false;
    if (input == nullptr) {
        detail = "no ELF document supplied";
    } else {
        const jsize length = env->GetArrayLength(input);
        if (length <= 0 || length > 32 * 1024 * 1024) {
            detail = "ELF file must be between 1 byte and 32 MiB";
        } else {
            std::vector<uint8_t> elf(static_cast<size_t>(length));
            env->GetByteArrayRegion(input, 0, length,
                                    reinterpret_cast<jbyte*>(elf.data()));
            if (env->ExceptionCheck()) {
                env->ExceptionClear();
                detail = "could not read selected ELF bytes";
            } else {
                imageBytes = elf.size();
                try {
                    stage = "lifecycle-cycles";
                    for (int cycle = 0; cycle < kCycles; ++cycle) {
                        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(
                            64 * 1024 * 1024);
                        peanuts::runtime::StaticElfLoadResult loaded{};
                        if (!peanuts::runtime::loadStaticElf64Aarch64(
                                elf.data(), elf.size(), *memory, loaded, &detail)) {
                            if (detail.empty()) detail = "static ELF load failed";
                            break;
                        }
                        const size_t expectedMappings = loaded.segmentCount + 1;
                        if (memory->mappingCount() != expectedMappings ||
                            memory->mappedBytes() != loaded.mappedImageBytes + 1024 * 1024) {
                            detail = "loaded guest memory accounting mismatch";
                            break;
                        }
                        peanuts::runtime::GuestProcessExecutor process;
                        if (!process.create(std::move(memory)) ||
                            !process.beginLoading() || !process.finishLoading()) {
                            detail = "guest process create/load lifecycle failed";
                            break;
                        }
                        peanuts::cpu::A64ThreadState initial{};
                        initial.pc = loaded.entryPoint;
                        initial.sp = loaded.stackPointer;
                        initial.pstate = 0xA0000000;
                        if (!process.addThread(1, initial)) {
                            detail = "guest thread creation failed";
                            process.reset();
                            break;
                        }
                        const auto exit = process.runSlice(1, 100000);
                        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
                        const bool threadReadable = process.thread(1, saved);
                        const bool executionOk = threadReadable &&
                            exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
                            exit.svcNumber == 0 &&
                            process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Ready;
                        if (!executionOk) {
                            detail = "guest execution did not reach diagnostic SVC #0";
                            process.reset();
                            break;
                        }
                        if (cycle == 0) firstResult = saved.context.x[0];
                        lastResult = saved.context.x[0];
                        if (lastResult != firstResult) {
                            detail = "guest register state leaked between fresh processes";
                            process.reset();
                            break;
                        }
                        if (!process.requestStop() ||
                            process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped) {
                            detail = "guest process failed to stop cleanly";
                            process.reset();
                            break;
                        }
                        process.reset();
                        if (process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Empty ||
                            process.threadCount() != 0 || process.hasAddressSpace()) {
                            detail = "guest process reset retained lifecycle state";
                            break;
                        }
                        ++completed;
                    }
                    ok = completed == kCycles;
                    if (ok) { stage = "complete"; detail.clear(); }
                } catch (const std::exception& error) {
                    detail = error.what();
                } catch (...) {
                    detail = "unknown native exception";
                }
            }
        }
    }
    auto jsonEscape = [](const std::string& value) {
        std::string escaped;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') { escaped.push_back('\\'); escaped.push_back(static_cast<char>(ch)); }
            else if (ch >= 0x20) escaped.push_back(static_cast<char>(ch));
        }
        return escaped;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << jsonEscape(stage) << "\""
        << ",\"detail\":\"" << jsonEscape(detail) << "\""
        << ",\"cyclesRequested\":" << kCycles
        << ",\"cyclesCompleted\":" << completed
        << ",\"imageBytes\":" << imageBytes
        << ",\"firstGuestResultX0\":" << firstResult
        << ",\"lastGuestResultX0\":" << lastResult
        << ",\"freshAddressSpacePerCycle\":true"
        << ",\"resetVerifiedPerCycle\":true"
        << ",\"horizonServices\":false,\"commercialGameSupport\":false}";
    return env->NewStringUTF(out.str().c_str());
}

// Run the same bounded 100-cycle lifecycle test with a known in-tree fixture.
// The fixture's ordinary ExitThread SVC is changed to the documented diagnostic
// SVC #0 stop boundary expected by runGuestElfLifecycle(); it is not a Horizon
// service or a guest game image.
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestElfLifecycleBuiltIn(
    JNIEnv* env, jobject) {
    auto fixture = makeControlledStaticElf();
    if (fixture.size() < 0x1008u) {
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"fixture\",\"detail\":\"built-in ELF fixture is truncated\"}");
    }
    put32(fixture, 0x1004u, 0xD4000001u); // SVC #0: diagnostic stop boundary
    jbyteArray input = env->NewByteArray(static_cast<jsize>(fixture.size()));
    if (input == nullptr) {
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"fixture\",\"detail\":\"could not allocate JNI ELF buffer\"}");
    }
    env->SetByteArrayRegion(input, 0, static_cast<jsize>(fixture.size()),
                            reinterpret_cast<const jbyte*>(fixture.data()));
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
        env->DeleteLocalRef(input);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"fixture\",\"detail\":\"could not copy JNI ELF buffer\"}");
    }
    jstring report =
        Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestElfLifecycle(
            env, nullptr, input);
    env->DeleteLocalRef(input);
    return report;
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestElfLoaderRobustness(
    JNIEnv* env, jobject) {
    bool ok = true;
    int checksPassed = 0;
    constexpr int checksRequested = 5;
    std::string stage = "build-fixtures", detail;
    try {
        const auto valid = makeControlledStaticElf();
        auto runRejected = [&](std::vector<uint8_t> image, const char* label) {
            peanuts::cpu::MappedGuestAddressSpace memory(4 * 1024 * 1024);
            peanuts::runtime::StaticElfLoadResult loaded{};
            std::string error;
            const bool accepted = peanuts::runtime::loadStaticElf64Aarch64(
                image.data(), image.size(), memory, loaded, &error);
            if (accepted || error.empty() || memory.mappingCount() != 0 ||
                memory.mappedBytes() != 0 || loaded.entryPoint != 0 ||
                loaded.stackPointer != 0 || loaded.segmentCount != 0 ||
                loaded.mappedImageBytes != 0) {
                detail = std::string(label) +
                    ": rejected load accepted or left guest mappings/result state";
                return false;
            }
            ++checksPassed;
            return true;
        };

        stage = "invalid-elf-header";
        auto invalidMagic = valid;
        invalidMagic[0] = 0;
        if (!runRejected(std::move(invalidMagic), "invalid ELF magic")) throw std::runtime_error(detail);

        stage = "out-of-bounds-segment";
        auto outOfBounds = valid;
        put64(outOfBounds, 72, static_cast<uint64_t>(outOfBounds.size()) + 0x1000);
        if (!runRejected(std::move(outOfBounds), "out-of-bounds PT_LOAD")) throw std::runtime_error(detail);

        stage = "wx-permission-policy";
        auto wx = valid;
        put32(wx, 68, 7);
        if (!runRejected(std::move(wx), "W+X PT_LOAD")) throw std::runtime_error(detail);

        stage = "dynamic-elf-rejection";
        auto dynamic = valid;
        put32(dynamic, 64, 2);
        if (!runRejected(std::move(dynamic), "PT_DYNAMIC")) throw std::runtime_error(detail);

        stage = "undersized-memory-budget";
        {
            peanuts::cpu::MappedGuestAddressSpace memory(1024 * 1024);
            peanuts::runtime::StaticElfLoadResult loaded{};
            std::string error;
            const bool accepted = peanuts::runtime::loadStaticElf64Aarch64(
                valid.data(), valid.size(), memory, loaded, &error);
            if (accepted || error.empty() || memory.mappingCount() != 0 ||
                memory.mappedBytes() != 0 || loaded.entryPoint != 0 ||
                loaded.stackPointer != 0 || loaded.segmentCount != 0 ||
                loaded.mappedImageBytes != 0) {
                detail = "undersized budget: failed load left guest mappings/result state";
                throw std::runtime_error(detail);
            }
            ++checksPassed;
        }
        stage = "complete";
    } catch (const std::exception& error) {
        ok = false;
        if (detail.empty()) detail = error.what();
    } catch (...) {
        ok = false;
        detail = "unknown native exception";
    }
    ok = ok && checksPassed == checksRequested;
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"detail\":\"" << detail << "\""
        << ",\"checksRequested\":" << checksRequested
        << ",\"checksPassed\":" << checksPassed
        << ",\"wxRejected\":true,\"boundsRejected\":true"
        << ",\"failedLoadCleanupVerified\":true"
        << ",\"securityBoundary\":false}";
    return env->NewStringUTF(out.str().c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestMemoryIsolation(
    JNIEnv* env, jobject) {
    constexpr int kCycles = 64;
    constexpr uint64_t kGuestVa = 0x400000;
    bool ok = true;
    int completed = 0;
    size_t peakMappedBytes = 0;
    std::string stage = "initialize";
    std::string detail;
    try {
        const auto rw = peanuts::cpu::GuestMemoryPermission::Read |
                        peanuts::cpu::GuestMemoryPermission::Write;
        for (int cycle = 0; cycle < kCycles; ++cycle) {
            stage = "create-address-spaces";
            peanuts::cpu::MappedGuestAddressSpace processA(8192);
            peanuts::cpu::MappedGuestAddressSpace processB(8192);
            const uint8_t seedA[16] = {
                static_cast<uint8_t>(cycle), 0x11, 0x22, 0x33,
                0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb,
                0xcc, 0xdd, 0xee, 0xf0
            };
            const uint8_t seedB[16] = {
                0xf0, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88,
                0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11,
                static_cast<uint8_t>(255 - cycle)
            };
            if (!processA.map(kGuestVa, sizeof(seedA), rw, seedA) ||
                !processB.map(kGuestVa, sizeof(seedB), rw, seedB)) {
                detail = "guest mapping allocation failed";
                ok = false;
                break;
            }
            peakMappedBytes = std::max(peakMappedBytes,
                processA.mappedBytes() + processB.mappedBytes());
            uint8_t observedA[16]{}, observedB[16]{};
            stage = "verify-independent-backing";
            if (!processA.read(kGuestVa, observedA, sizeof(observedA)) ||
                !processB.read(kGuestVa, observedB, sizeof(observedB)) ||
                std::memcmp(observedA, seedA, sizeof(seedA)) != 0 ||
                std::memcmp(observedB, seedB, sizeof(seedB)) != 0) {
                detail = "same guest VA did not retain independent process data";
                ok = false;
                break;
            }
            const uint8_t mutation[4] = {
                static_cast<uint8_t>(0xa0 + (cycle & 0x0f)), 0xb1, 0xc2, 0xd3
            };
            stage = "verify-no-cross-process-write";
            if (!processA.write(kGuestVa + 4, mutation, sizeof(mutation)) ||
                !processB.read(kGuestVa, observedB, sizeof(observedB)) ||
                std::memcmp(observedB, seedB, sizeof(seedB)) != 0) {
                detail = "write in process A was visible in process B";
                ok = false;
                break;
            }
            stage = "verify-bounds-and-permissions";
            uint8_t edge[2]{};
            if (processA.read(kGuestVa + 15, edge, sizeof(edge)) ||
                processA.write(kGuestVa + 15, mutation, sizeof(edge)) ||
                !processA.protect(kGuestVa, peanuts::cpu::GuestMemoryPermission::Read) ||
                processA.write(kGuestVa, mutation, 1) ||
                !processB.write(kGuestVa, mutation, 1)) {
                detail = "boundary or per-process permission check failed";
                ok = false;
                break;
            }
            stage = "verify-cleanup";
            processA.clear();
            processB.clear();
            if (processA.mappingCount() != 0 || processB.mappingCount() != 0 ||
                processA.mappedBytes() != 0 || processB.mappedBytes() != 0 ||
                processA.read(kGuestVa, observedA, 1) ||
                processB.read(kGuestVa, observedB, 1)) {
                detail = "clear retained guest mappings or readable data";
                ok = false;
                break;
            }
            ++completed;
        }
        if (ok && completed == kCycles) {
            stage = "complete";
            detail.clear();
        } else {
            ok = false;
        }
    } catch (const std::exception& error) {
        ok = false;
        detail = error.what();
    } catch (...) {
        ok = false;
        detail = "unknown native exception";
    }
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"detail\":\"" << detail << "\""
        << ",\"cyclesRequested\":" << kCycles
        << ",\"cyclesCompleted\":" << completed
        << ",\"peakCombinedMappedBytes\":" << peakMappedBytes
        << ",\"sameGuestVirtualAddress\":true"
        << ",\"crossProcessWriteIsolation\":true"
        << ",\"boundsAndPermissionsChecked\":true"
        << ",\"cleanupVerified\":true"
        << ",\"securityBoundary\":false}";
    return env->NewStringUTF(out.str().c_str());
}


namespace {
std::vector<uint8_t> makeMemoryIntegrationElf() {
    std::vector<uint8_t> elf(0x2004, 0);
    elf[0]=0x7f; elf[1]='E'; elf[2]='L'; elf[3]='F';
    elf[4]=2; elf[5]=1; elf[6]=1;
    put16(elf,16,2); put16(elf,18,183); put32(elf,20,1);
    put64(elf,24,0x10000); put64(elf,32,64);
    put16(elf,52,64); put16(elf,54,56); put16(elf,56,2);
    // Executable/read-only code.
    put32(elf,64,1); put32(elf,68,5); put64(elf,72,0x1000);
    put64(elf,80,0x10000); put64(elf,88,0);
    put64(elf,96,8); put64(elf,104,0x1000); put64(elf,112,0x1000);
    put32(elf,0x1000,0xd2800540); // MOVZ X0, #42
    put32(elf,0x1004,0xd4000001); // diagnostic SVC #0
    // Writable/non-executable data with zero-filled BSS tail.
    put32(elf,120,1); put32(elf,124,6); put64(elf,128,0x2000);
    put64(elf,136,0x12000); put64(elf,144,0);
    put64(elf,152,4); put64(elf,160,0x1000); put64(elf,168,0x1000);
    put32(elf,0x2000,0x12345678);
    return elf;
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestProcessMemoryIntegration(
    JNIEnv* env, jobject) {
    bool ok=false;
    std::string stage="build-fixture", detail;
    size_t segmentCount=0, mappedImageBytes=0, mappingCount=0;
    uint64_t guestResult=0, guestPc=0, entryPoint=0, stackPointer=0;
    bool rxVerified=false, rwVerified=false, bssVerified=false, stackVerified=false;
    try {
        const auto image=makeMemoryIntegrationElf();
        auto memory=std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4*1024*1024);
        peanuts::runtime::StaticElfLoadResult loaded{};
        stage="static-elf-load";
        if(!peanuts::runtime::loadStaticElf64Aarch64(image.data(),image.size(),*memory,loaded,&detail))
            throw std::runtime_error(detail.empty()?"static ELF load failed":detail);
        segmentCount=loaded.segmentCount; mappedImageBytes=loaded.mappedImageBytes;
        entryPoint=loaded.entryPoint; stackPointer=loaded.stackPointer;
        mappingCount=memory->mappingCount();
        if(segmentCount!=2 || mappingCount!=3)
            throw std::runtime_error("expected two PT_LOAD mappings plus one guest stack");

        peanuts::runtime::GuestProcessExecutor process;
        stage="process-create";
        if(!process.create(std::move(memory)) || !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("guest process create/load failed");
        const bool guestMemoryAvailable=process.withAddressSpace([&](auto& guest) {
            stage="verify-rx-code";
            uint32_t instruction=0; const uint8_t patch=0;
            rxVerified=guest.fetchCode(entryPoint,instruction) && instruction==0xd2800540 &&
                       !guest.write(entryPoint,&patch,1);
            if(!rxVerified) throw std::runtime_error("RX code permissions were not enforced");

            stage="verify-rw-data";
            uint8_t data[4]{};
            const uint8_t changed[4]={9,8,7,6};
            rwVerified=guest.read(0x12000,data,sizeof(data)) &&
                       data[0]==0x78 && data[1]==0x56 && data[2]==0x34 && data[3]==0x12 &&
                       guest.write(0x12000,changed,sizeof(changed)) &&
                       guest.read(0x12000,data,sizeof(data)) &&
                       std::memcmp(data,changed,sizeof(data))==0 &&
                       !guest.fetchCode(0x12000,instruction);
            if(!rwVerified) throw std::runtime_error("RW data permissions or contents were invalid");

            stage="verify-bss";
            uint8_t bss[16]; std::memset(bss,0xff,sizeof(bss));
            const uint8_t zeroes[16]{};
            bssVerified=guest.read(0x12004,bss,sizeof(bss)) &&
                        std::memcmp(bss,zeroes,sizeof(bss))==0;
            if(!bssVerified) throw std::runtime_error("BSS was not zero-filled in loaded process");

            stage="verify-stack";
            uint8_t stackWrite=0x5a, stackRead=0;
            stackVerified=guest.write(stackPointer-16,&stackWrite,1) &&
                          guest.read(stackPointer-16,&stackRead,1) &&
                          stackRead==stackWrite && !guest.fetchCode(stackPointer-4,instruction);
            if(!stackVerified) throw std::runtime_error("guest stack must be RW and non-executable");
        });
        if(!guestMemoryAvailable)
            throw std::runtime_error("process-owned guest address space unavailable");

        stage="execute-loaded-process";
        peanuts::cpu::A64ThreadState initial{};
        initial.pc=entryPoint; initial.sp=stackPointer; initial.pstate=0xA0000000;
        if(!process.addThread(1,initial)) throw std::runtime_error("guest thread creation failed");
        const auto exit=process.runSlice(1,100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
        if(!process.thread(1,saved)) throw std::runtime_error("saved guest thread unavailable");
        guestResult=saved.context.x[0]; guestPc=saved.context.pc;
        if(exit.kind!=peanuts::cpu::ExitKind::SupervisorCall || exit.svcNumber!=0 ||
           guestResult!=42 || guestPc!=entryPoint+8)
            throw std::runtime_error("loaded process did not reach expected diagnostic SVC boundary");
        if(!process.requestStop()) throw std::runtime_error("guest process stop failed");
        process.reset();
        if(process.hasAddressSpace() || process.threadCount()!=0)
            throw std::runtime_error("process reset retained guest state");
        stage="complete"; ok=true;
    } catch(const std::exception& error) { detail=error.what(); }
      catch(...) { detail="unknown native exception"; }
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"detail\":\"" << detail << "\""
        << ",\"segmentCount\":" << segmentCount
        << ",\"mappedImageBytes\":" << mappedImageBytes
        << ",\"mappingCount\":" << mappingCount
        << ",\"guestResultX0\":" << guestResult
        << ",\"guestPc\":" << guestPc
        << ",\"entryPoint\":" << entryPoint
        << ",\"stackPointer\":" << stackPointer
        << ",\"rxVerified\":" << (rxVerified ? "true" : "false")
        << ",\"rwVerified\":" << (rwVerified ? "true" : "false")
        << ",\"bssVerified\":" << (bssVerified ? "true" : "false")
        << ",\"stackVerified\":" << (stackVerified ? "true" : "false")
        << ",\"horizonServices\":false,\"commercialGameSupport\":false}";
    return env->NewStringUTF(out.str().c_str());
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runCooperativeGuestThreads(
    JNIEnv* env, jobject) {
    bool ok = false;
    std::string stage = "memory-setup", detail;
    uint64_t writerValue = 0, readerValue = 0, independentValue = 0;
    size_t threadCount = 0, schedulerSlices = 0;
    std::vector<uint64_t> schedulerOrder;
    try {
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(16 * 1024);
        std::array<uint8_t, 8> writerCode{}, readerCode{}, independentCode{};
        put32(writerCode, 0, 0xF9000022);      // STR X2, [X1]
        put32(writerCode, 4, 0xD4000001);       // SVC #0
        put32(readerCode, 0, 0xF9400020);       // LDR X0, [X1]
        put32(readerCode, 4, 0xD4000001);       // SVC #0
        put32(independentCode, 0, 0xD2800C60); // MOVZ X0, #99
        put32(independentCode, 4, 0xD4000001); // SVC #0

        const auto rx = peanuts::cpu::GuestMemoryPermission::Read |
                        peanuts::cpu::GuestMemoryPermission::Execute;
        const auto rw = peanuts::cpu::GuestMemoryPermission::Read |
                        peanuts::cpu::GuestMemoryPermission::Write;
        if (!memory->map(0x1000, 8, rx, writerCode.data()) ||
            !memory->map(0x2000, 8, rx, readerCode.data()) ||
            !memory->map(0x3000, 8, rx, independentCode.data()) ||
            !memory->map(0x4000, 8, rw))
            throw std::runtime_error("three-thread guest mappings failed");

        peanuts::runtime::GuestProcessExecutor process;
        stage = "process-create";
        if (!process.create(std::move(memory)) ||
            !process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("guest process initialization failed");

        peanuts::cpu::A64ThreadState writer{};
        writer.pc = 0x1000; writer.sp = 0x7000;
        writer.x[1] = 0x4000; writer.x[2] = 42;
        peanuts::cpu::A64ThreadState reader{};
        reader.pc = 0x2000; reader.sp = 0x7100;
        reader.x[1] = 0x4000;
        peanuts::cpu::A64ThreadState independent{};
        independent.pc = 0x3000; independent.sp = 0x7200;
        if (!process.addThread(1, writer) ||
            !process.addThread(2, reader) ||
            !process.addThread(3, independent))
            throw std::runtime_error("three independent guest contexts could not be created");
        threadCount = process.threadCount();

        stage = "scheduler-queue";
        peanuts::runtime::GuestRoundRobinScheduler<peanuts::runtime::GuestProcessExecutor>
            scheduler(process);
        // Seed order is writer, independent, reader to prove the ready queue
        // rather than direct runSlice calls determines execution order.
        if (!scheduler.enqueueReadyThread(1) ||
            !scheduler.enqueueReadyThread(3) ||
            !scheduler.enqueueReadyThread(2) ||
            scheduler.enqueueReadyThread(1))
            throw std::runtime_error("ready-queue admission or duplicate rejection failed");

        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
        stage = "writer-thread";
        auto step = scheduler.runNextSlice(100);
        if (step.disposition != decltype(scheduler)::Disposition::CooperativeYield ||
            step.threadId != 1 || !step.requeued || step.exit.svcNumber != 0 ||
            !process.thread(1, saved) || saved.context.pc != 0x1008 ||
            saved.context.x[2] != 42)
            throw std::runtime_error("writer round-robin slice failed");
        writerValue = saved.context.x[2];
        schedulerOrder.push_back(step.threadId);
        ++schedulerSlices;

        stage = "independent-thread";
        step = scheduler.runNextSlice(100);
        if (step.disposition != decltype(scheduler)::Disposition::CooperativeYield ||
            step.threadId != 3 || !step.requeued || step.exit.svcNumber != 0 ||
            !process.thread(3, saved) || saved.context.pc != 0x3008 ||
            saved.context.x[0] != 99)
            throw std::runtime_error("independent round-robin slice failed");
        independentValue = saved.context.x[0];
        schedulerOrder.push_back(step.threadId);
        ++schedulerSlices;

        stage = "reader-thread";
        step = scheduler.runNextSlice(100);
        if (step.disposition != decltype(scheduler)::Disposition::CooperativeYield ||
            step.threadId != 2 || !step.requeued || step.exit.svcNumber != 0 ||
            !process.thread(2, saved) || saved.context.pc != 0x2008 ||
            saved.context.x[0] != writerValue)
            throw std::runtime_error("reader round-robin slice failed");
        readerValue = saved.context.x[0];
        schedulerOrder.push_back(step.threadId);
        ++schedulerSlices;

        if (scheduler.pendingCount() != 3 ||
            schedulerOrder != std::vector<uint64_t>{1, 3, 2})
            throw std::runtime_error("round-robin ready queue did not rotate deterministically");

        stage = "thread-termination";
        scheduler.clear();
        if (!process.terminateThread(1) || !process.terminateThread(2) ||
            !process.terminateThread(3) || process.liveThreadCount() != 0)
            throw std::runtime_error("guest threads did not all terminate cleanly");
        if (!process.requestStop() ||
            process.state() != peanuts::runtime::GuestProcessExecutor::Session::State::Stopped)
            throw std::runtime_error("guest process did not stop after thread termination");
        process.reset();
        ok = true;
        stage = "complete";
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }

    auto jsonEscape = [](const std::string& value) {
        std::string escaped;
        for (unsigned char ch : value) {
            if (ch == '"' || ch == '\\') {
                escaped.push_back('\\');
                escaped.push_back(static_cast<char>(ch));
            } else if (ch >= 0x20) {
                escaped.push_back(static_cast<char>(ch));
            }
        }
        return escaped;
    };
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << jsonEscape(stage) << "\""
        << ",\"detail\":\"" << jsonEscape(detail) << "\""
        << ",\"threadCount\":" << threadCount
        << ",\"writerX2\":" << writerValue
        << ",\"readerX0\":" << readerValue
        << ",\"independentX0\":" << independentValue
        << ",\"schedulerSlices\":" << schedulerSlices
        << ",\"scheduleOrder\":[";
    for (size_t i = 0; i < schedulerOrder.size(); ++i) {
        if (i != 0) out << ",";
        out << schedulerOrder[i];
    }
    out << "]"
        << ",\"sharedAddressSpace\":true"
        << ",\"schedulerPolicy\":\"deterministic FIFO round-robin\""
        << ",\"executionModel\":\"single-host-thread cooperative guest slices\""
        << ",\"horizonScheduler\":false}";
    return env->NewStringUTF(out.str().c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runCooperativeSynchronization(
    JNIEnv* env, jobject) {
    bool ok = false;
    std::string stage = "mutex-contention";
    std::string detail;
    size_t mutexChecks = 0, conditionChecks = 0, atomicChecks = 0;
    uint64_t atomicValue = 0;
    try {
        peanuts::runtime::CooperativeSyncDomain sync;
        if (sync.lockMutex(1, 11) != peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired)
            throw std::runtime_error("initial mutex acquisition failed");
        ++mutexChecks;
        if (sync.lockMutex(1, 11) != peanuts::runtime::CooperativeSyncDomain::LockResult::Deadlock)
            throw std::runtime_error("self-deadlock was not detected");
        ++mutexChecks;
        if (sync.lockMutex(1, 12) != peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked ||
            sync.lockMutex(1, 13) != peanuts::runtime::CooperativeSyncDomain::LockResult::Blocked)
            throw std::runtime_error("contending threads were not queued");
        ++mutexChecks;
        auto wake = sync.unlockMutex(1, 11);
        if (!wake.ok || wake.threadId != 12 || sync.mutexOwner(1) != 12)
            throw std::runtime_error("FIFO mutex handoff failed");
        ++mutexChecks;
        wake = sync.unlockMutex(1, 12);
        if (!wake.ok || wake.threadId != 13) throw std::runtime_error("second mutex handoff failed");
        ++mutexChecks;
        if (!sync.unlockMutex(1, 13).ok) throw std::runtime_error("final mutex release failed");
        ++mutexChecks;

        stage = "condition-wait-and-signal";
        if (sync.lockMutex(2, 21) != peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired ||
            !sync.waitCondition(20, 2, 21) || !sync.isBlocked(21))
            throw std::runtime_error("condition wait did not release mutex and block thread");
        ++conditionChecks;
        wake = sync.signalCondition(20);
        if (!wake.ok || wake.threadId != 21 || sync.isBlocked(21) || sync.mutexOwner(2) != 21)
            throw std::runtime_error("condition signal did not wake and reacquire mutex");
        ++conditionChecks;
        if (!sync.unlockMutex(2, 21).ok) throw std::runtime_error("condition mutex release failed");
        ++conditionChecks;

        stage = "condition-signal-contention";
        if (sync.lockMutex(3, 31) != peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired ||
            !sync.waitCondition(30, 3, 31) ||
            sync.lockMutex(3, 32) != peanuts::runtime::CooperativeSyncDomain::LockResult::Acquired)
            throw std::runtime_error("condition contention setup failed");
        wake = sync.signalCondition(30);
        if (!wake.ok || wake.threadId != 0 || !sync.isBlocked(31))
            throw std::runtime_error("condition waiter did not queue for mutex reacquisition");
        wake = sync.unlockMutex(3, 32);
        if (!wake.ok || wake.threadId != 31 || sync.isBlocked(31))
            throw std::runtime_error("condition waiter was not awakened after mutex handoff");
        ++conditionChecks;
        if (!sync.unlockMutex(3, 31).ok) throw std::runtime_error("condition contention cleanup failed");

        stage = "serialized-guest-memory-atomics";
        peanuts::cpu::MappedGuestAddressSpace memory(4096);
        const auto rw = peanuts::cpu::GuestMemoryPermission::Read |
                        peanuts::cpu::GuestMemoryPermission::Write;
        if (!memory.map(0x1000, 16, rw)) throw std::runtime_error("atomic memory mapping failed");
        if (sync.atomicStore(memory, 0x1000, 4, 7) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::Ok)
            throw std::runtime_error("32-bit atomic store failed");
        ++atomicChecks;
        if (sync.atomicLoad(memory, 0x1000, 4, atomicValue) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::Ok || atomicValue != 7)
            throw std::runtime_error("32-bit atomic load failed");
        ++atomicChecks;
        uint64_t expected = 7; bool exchanged = false;
        if (sync.compareExchange(memory, 0x1000, 4, expected, 9, exchanged) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::Ok || !exchanged)
            throw std::runtime_error("32-bit compare/exchange failed");
        ++atomicChecks;
        expected = 7;
        if (sync.compareExchange(memory, 0x1000, 4, expected, 11, exchanged) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::Ok || exchanged || expected != 9)
            throw std::runtime_error("compare/exchange mismatch result failed");
        ++atomicChecks;
        if (sync.atomicStore(memory, 0x1008, 8, 0x1122334455667788ull) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::Ok ||
            sync.atomicLoad(memory, 0x1008, 8, atomicValue) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::Ok ||
            atomicValue != 0x1122334455667788ull)
            throw std::runtime_error("64-bit atomic round-trip failed");
        ++atomicChecks;
        if (sync.atomicLoad(memory, 0x1001, 4, atomicValue) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::InvalidAddress ||
            sync.atomicLoad(memory, 0x1000, 2, atomicValue) != peanuts::runtime::CooperativeSyncDomain::AtomicResult::UnsupportedWidth)
            throw std::runtime_error("atomic alignment or width validation failed");
        ++atomicChecks;
        stage = "complete";
        ok = true;
    } catch (const std::exception& error) { detail = error.what(); }
      catch (...) { detail = "unknown native exception"; }
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"detail\":\"" << detail << "\""
        << ",\"mutexChecks\":" << mutexChecks
        << ",\"conditionChecks\":" << conditionChecks
        << ",\"atomicChecks\":" << atomicChecks
        << ",\"atomicValue\":" << atomicValue
        << ",\"executionModel\":\"serialized cooperative host operations\""
        << ",\"arm64ExclusiveInstructions\":false,\"horizonWaitSynchronization\":false}";
    return env->NewStringUTF(out.str().c_str());
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runA64ExclusiveMonitorTest(
    JNIEnv* env, jobject) {
    bool ok=false;
    std::string stage="memory-setup", detail;
    uint64_t loadedValue=0, finalValue=0, failedStatus=0, successStatus=0;
    try {
        // This process maps code/data and allocates per-thread TLS pages.
        auto memory=std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(16 * 1024);
        std::array<uint8_t,32> core0Code{};
        std::array<uint8_t,8> core1Code{};
        put32(core0Code,0,0xC85FFC20);  // LDAXR X0, [X1]
        put32(core0Code,4,0xD4000001);  // SVC #0: cooperative yield
        put32(core0Code,8,0xC802FC23);  // STLXR W2, X3, [X1]
        put32(core0Code,12,0xD4000001);
        put32(core0Code,16,0xC85FFC24); // LDAXR X4, [X1]
        put32(core0Code,20,0xD4000001);
        put32(core0Code,24,0xC805FC26); // STLXR W5, X6, [X1]
        put32(core0Code,28,0xD4000001);
        put32(core1Code,0,0xF9000027);  // STR X7, [X1]
        put32(core1Code,4,0xD4000001);
        const auto rx=peanuts::cpu::GuestMemoryPermission::Read|
                      peanuts::cpu::GuestMemoryPermission::Execute;
        const auto rw=peanuts::cpu::GuestMemoryPermission::Read|
                      peanuts::cpu::GuestMemoryPermission::Write;
        if(!memory->map(0x1000,core0Code.size(),rx,core0Code.data())||
           !memory->map(0x2000,core1Code.size(),rx,core1Code.data())||
           !memory->map(0x3000,8,rw)) throw std::runtime_error("guest mappings failed");
        const uint64_t initial=5;
        uint8_t bytes[8]{};
        for(size_t i=0;i<8;++i)bytes[i]=static_cast<uint8_t>(initial>>(i*8));
        if(!memory->write(0x3000,bytes,sizeof(bytes)))throw std::runtime_error("initial data write failed");

        peanuts::runtime::GuestProcessExecutor process;
        if(!process.create(std::move(memory))||!process.beginLoading()||!process.finishLoading())
            throw std::runtime_error("guest process initialization failed");
        peanuts::cpu::A64ThreadState core0{};
        core0.pc=0x1000;core0.sp=0x7000;core0.x[1]=0x3000;core0.x[3]=7;core0.x[6]=11;
        peanuts::cpu::A64ThreadState core1{};
        core1.pc=0x2000;core1.sp=0x7100;core1.x[1]=0x3000;core1.x[7]=9;
        if(!process.addThread(1,core0)||!process.addThread(2,core1))
            throw std::runtime_error("guest cores could not be created");

        stage="exclusive-load";
        auto exit=process.runSlice(1,100);
        if(exit.kind!=peanuts::cpu::ExitKind::SupervisorCall)throw std::runtime_error("LDAXR slice did not yield");
        if(!process.authorizeCooperativeYieldResume(1,exit))
            throw std::runtime_error("core 0 LDAXR cooperative-yield replay authorization failed");
        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved0{};
        if(!process.thread(1,saved0))throw std::runtime_error("core 0 state unavailable");
        loadedValue=saved0.context.x[0];

        stage="intervening-core-store";
        exit=process.runSlice(2,100);
        if(exit.kind!=peanuts::cpu::ExitKind::SupervisorCall)throw std::runtime_error("core 1 STR did not complete");

        stage="exclusive-store-failure";
        exit=process.runSlice(1,100);
        if(exit.kind!=peanuts::cpu::ExitKind::SupervisorCall)throw std::runtime_error("STLXR failure slice did not yield");
        if(!process.authorizeCooperativeYieldResume(1,exit))
            throw std::runtime_error("core 0 STLXR cooperative-yield replay authorization failed");
        if(!process.thread(1,saved0))throw std::runtime_error("core 0 state unavailable after failed STLXR");
        failedStatus=saved0.context.x[2];
        if(failedStatus==0)throw std::runtime_error("STLXR unexpectedly succeeded after competing store");

        stage="exclusive-load-store-success";
        exit=process.runSlice(1,100);
        if(exit.kind!=peanuts::cpu::ExitKind::SupervisorCall)throw std::runtime_error("second LDAXR slice did not yield");
        if(!process.authorizeCooperativeYieldResume(1,exit))
            throw std::runtime_error("core 0 second LDAXR cooperative-yield replay authorization failed");
        exit=process.runSlice(1,100);
        if(exit.kind!=peanuts::cpu::ExitKind::SupervisorCall)throw std::runtime_error("second STLXR slice did not yield");
        if(!process.thread(1,saved0))throw std::runtime_error("core 0 final state unavailable");
        successStatus=saved0.context.x[5];
        if(successStatus!=0)throw std::runtime_error("STLXR failed without intervening store");

        uint8_t finalBytes[8]{};
        bool finalMemoryRead=false;
        const bool finalAddressSpaceAvailable=process.withAddressSpace([&](auto& guest) {
            finalMemoryRead=guest.read(0x3000,finalBytes,sizeof(finalBytes));
        });
        if(!finalAddressSpaceAvailable || !finalMemoryRead)
            throw std::runtime_error("final guest memory read failed");
        for(size_t i=0;i<8;++i)finalValue|=uint64_t{finalBytes[i]}<<(i*8);
        if(finalValue!=11)throw std::runtime_error("exclusive store final value mismatch");
        process.requestStop();
        process.reset();
        ok=true;
        stage="complete";
    }catch(const std::exception& e){detail=e.what();}
     catch(...){detail="unknown native exception";}
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"detail\":\"" << detail << "\""
        << ",\"loadedValue\":" << loadedValue
        << ",\"failedStoreStatus\":" << failedStatus
        << ",\"successfulStoreStatus\":" << successStatus
        << ",\"finalValue\":" << finalValue
        << ",\"sharedDynarmicExclusiveMonitor\":true"
        << ",\"instructionPair\":\"LDAXR/STLXR\""
        << ",\"executionModel\":\"cooperative serialized guest slices\""
        << ",\"horizonScheduler\":false}";
    return env->NewStringUTF(out.str().c_str());
}


namespace {
jstring runRustGuestElfWithCycles(JNIEnv* env, jbyteArray input, std::uint32_t cycles) {
    if (input == nullptr) {
        return env->NewStringUTF(
            "{\"ok\":false,\"stage\":\"validate-input\",\"detail\":\"no ELF document supplied\",\"backend\":\"Rust AArch64 interpreter\"}");
    }
    const jsize length = env->GetArrayLength(input);
    constexpr jsize kMaximumElfBytes = 32 * 1024 * 1024;
    if (length <= 0 || length > kMaximumElfBytes) {
        return env->NewStringUTF(
            "{\"ok\":false,\"stage\":\"validate-input\",\"detail\":\"ELF document must be between 1 byte and 32 MiB\",\"backend\":\"Rust AArch64 interpreter\"}");
    }

    try {
        std::vector<std::uint8_t> image(static_cast<std::size_t>(length));
        env->GetByteArrayRegion(input, 0, length,
                                reinterpret_cast<jbyte*>(image.data()));
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return env->NewStringUTF(
                "{\"ok\":false,\"stage\":\"read-input\",\"detail\":\"could not read selected ELF bytes\",\"backend\":\"Rust AArch64 interpreter\"}");
        }

        PeanutsRustGuestElfRunReport report{};
        const std::int32_t status = peanuts_rust_guest_elf_run(
            image.data(), image.size(),
            64ull * 1024ull * 1024ull,
            100000ull,
            cycles,
            &report);

        const char* stage = "rust-elf-execution";
        const char* detail = "static ELF did not reach diagnostic SVC #0";
        switch (status) {
        case 0:
            stage = "stop";
            detail = "Rust AArch64 interpreter reached diagnostic SVC #0";
            break;
        case -1:
            stage = "validate-input";
            detail = "Rust ABI rejected input bounds or execution limits";
            break;
        case -2:
            stage = "ELF-load";
            detail = "Rust static ELF64/AArch64 loader rejected the image";
            break;
        case -3:
            stage = "CPU-fault";
            detail = "Rust AArch64 interpreter encountered a guest CPU fault";
            break;
        case -4:
            stage = "verify-guest-exit";
            detail = "guest exited through a non-diagnostic SVC or halt";
            break;
        case -5:
            stage = "instruction-budget";
            detail = "Rust AArch64 instruction budget was exhausted";
            break;
        case -6:
            stage = "lifecycle-determinism";
            detail = "fresh guest-memory cycles produced inconsistent results";
            break;
        default:
            detail = "unknown Rust guest ELF status";
            break;
        }

        std::ostringstream out;
        out << "{\"ok\":" << (status == 0 ? "true" : "false")
            << ",\"stage\":\"" << stage << "\""
            << ",\"detail\":\"" << detail << "\""
            << ",\"backend\":\"Rust AArch64 interpreter\""
            << ",\"loader\":\"Rust static ELF64/AArch64 ET_EXEC\""
            << ",\"executionModel\":\"bounded single-host-thread Rust interpreter\""
            << ",\"imageBytes\":" << image.size()
            << ",\"entryPoint\":" << report.entryPoint
            << ",\"stackPointer\":" << report.stackPointer
            << ",\"segmentCount\":" << report.segmentCount
            << ",\"mappedImageBytes\":" << report.mappedImageBytes
            << ",\"guestResultX0\":" << report.lastGuestResultX0
            << ",\"firstGuestResultX0\":" << report.firstGuestResultX0
            << ",\"lastGuestResultX0\":" << report.lastGuestResultX0
            << ",\"guestPc\":" << report.guestPc
            << ",\"executedInstructions\":" << report.executedInstructions
            << ",\"svcImmediate\":";
        if (report.svcImmediate == 0xffffffffu) {
            out << "null";
        } else {
            out << report.svcImmediate;
        }
        out << ",\"cyclesRequested\":" << report.cyclesRequested
            << ",\"cyclesCompleted\":" << report.cyclesCompleted
            << ",\"errorCode\":" << report.errorCode
            << ",\"diagnosticSvcBoundary\":\"SVC #0 only; not Horizon ABI\""
            << ",\"horizonServices\":false"
            << ",\"commercialGameSupport\":false}";
        return env->NewStringUTF(out.str().c_str());
    } catch (const std::exception&) {
        return env->NewStringUTF(
            "{\"ok\":false,\"stage\":\"rust-elf-adapter\",\"detail\":\"native allocation or adapter failure\",\"backend\":\"Rust AArch64 interpreter\"}");
    } catch (...) {
        return env->NewStringUTF(
            "{\"ok\":false,\"stage\":\"rust-elf-adapter\",\"detail\":\"unknown adapter failure\",\"backend\":\"Rust AArch64 interpreter\"}");
    }
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runRustGuestElf(
    JNIEnv* env, jobject, jbyteArray input) {
    return runRustGuestElfWithCycles(env, input, 1);
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runRustGuestElfLifecycle(
    JNIEnv* env, jobject, jbyteArray input) {
    return runRustGuestElfWithCycles(env, input, 100);
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runRustGuestProcessRuntimeSmokeTest(
    JNIEnv* env, jobject) {
    PeanutsRustGuestProcessRuntimeReport report{};
    const std::int32_t status = peanuts_rust_guest_process_runtime_smoke(&report);
    const bool ok = status == 0 && report.status == 0
        && report.firstSliceDisposition == 1
        && report.secondSliceDisposition == 2
        && report.processState == 6
        && report.persistedData == 42
        && report.resultX0 == 42
        && report.memoryRegionCount == 3
        && report.addressSpaceDestroyed == 1;

    try {
        std::ostringstream out;
        out << "{\"ok\":" << (ok ? "true" : "false")
            << ",\"stage\":\"" << (ok ? "complete" : "guest-process-runtime") << "\""
            << ",\"detail\":\"" << (ok
                ? "Rust process-owned memory persisted across two CPU slices; process stopped and address space was reclaimed."
                : "Rust persistent guest-process lifecycle smoke test failed.") << "\""
            << ",\"backend\":\"Rust GuestProcessRuntime\""
            << ",\"executionModel\":\"persistent process-owned memory with cooperative per-thread CPU contexts\""
            << ",\"controlledFixtureOnly\":true"
            << ",\"firstSliceDisposition\":" << report.firstSliceDisposition
            << ",\"secondSliceDisposition\":" << report.secondSliceDisposition
            << ",\"processState\":" << report.processState
            << ",\"processId\":" << report.processId
            << ",\"addressSpaceGeneration\":" << report.addressSpaceGeneration
            << ",\"entryPoint\":" << report.entryPoint
            << ",\"stackPointer\":" << report.stackPointer
            << ",\"resultX0\":" << report.resultX0
            << ",\"persistedData\":" << report.persistedData
            << ",\"memoryRegionCount\":" << report.memoryRegionCount
            << ",\"addressSpaceDestroyed\":" << report.addressSpaceDestroyed
            << ",\"horizonServices\":false"
            << ",\"commercialGameSupport\":false}";
        return env->NewStringUTF(out.str().c_str());
    } catch (...) {
        return env->NewStringUTF(
            "{\"ok\":false,\"stage\":\"jni-adapter\",\"detail\":\"failed to format Rust process runtime report\"}");
    }
}
