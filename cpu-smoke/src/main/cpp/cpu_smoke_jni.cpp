#include "dynarmic_a64_adapter.h"
#include "guest_process_executor.h"
#include "mapped_guest_address_space.h"
#include <jni.h>
#include <array>
#include <cstdint>
#include <sstream>
#include <stdexcept>
using namespace peanuts::cpu;
namespace {
void require(bool condition, const char* message) {
    if (!condition) throw std::runtime_error(message);
}
template <size_t N>
void put32(std::array<uint8_t, N>& bytes, size_t offset, uint32_t value) {
    require(offset <= N - sizeof(value), "instruction write outside code buffer");
    for (size_t i = 0; i < 4; ++i) bytes[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
A64ThreadState initialState(uint64_t pc) {
    A64ThreadState state{};
    state.pc = pc; state.sp = 0x7000; state.pstate = 0x3c5;
    return state;
}
void testExecutionAndState() {
    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 32> code{};
    put32(code, 0, 0xd2820001); put32(code, 4, 0xd2800542);
    put32(code, 8, 0xf9000022); put32(code, 12, 0x91000440);
    put32(code, 16, 0xd4000001);
    require(memory.map(0x2000, 20, GuestMemoryPermission::Read | GuestMemoryPermission::Execute, code.data()), "map executable guest code");
    require(memory.map(0x1000, 8, GuestMemoryPermission::Read | GuestMemoryPermission::Write), "map guest data");
    DynarmicA64Adapter cpu(memory);
    require(cpu.valid(), "create Dynarmic JIT");
    require(cpu.restoreThread(initialState(0x2000)), "restore initial thread state");
    const auto exit = cpu.runSlice(100);
    require(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0, "guest sequence did not exit through expected SVC");
    require(exit.guestPc == 0x2014, "unexpected post-SVC guest PC");
    A64ThreadState saved{};
    require(cpu.saveThread(saved), "save thread state");
    require(saved.x[0] == 43 && saved.x[1] == 0x1000 && saved.x[2] == 42, "guest register results mismatch");
    require(saved.sp == 0x7000, "guest SP mismatch");
    uint8_t raw[8]{};
    require(memory.read(0x1000, raw, sizeof(raw)), "read guest store result");
    uint64_t stored = 0;
    for (unsigned i = 0; i < 8; ++i) stored |= uint64_t{raw[i]} << (i * 8u);
    require(stored == 42, "guest STR did not update guest memory");
    saved.pc = 0x2010; saved.x[0] = 99;
    require(cpu.restoreThread(saved), "restore saved thread state");
    A64ThreadState restored{};
    require(cpu.saveThread(restored) && restored.x[0] == 99 && restored.pc == 0x2010, "thread state round trip mismatch");
}
void testCodeCacheInvalidation() {
    MappedGuestAddressSpace memory(4096);
    std::array<uint8_t, 8> code{};
    put32(code, 0, 0xd2800020); put32(code, 4, 0xd4000001);
    require(memory.map(0x3000, code.size(), GuestMemoryPermission::Read | GuestMemoryPermission::Write | GuestMemoryPermission::Execute, code.data()), "map writable executable guest code");
    DynarmicA64Adapter cpu(memory);
    require(cpu.restoreThread(initialState(0x3000)), "restore cache-test state");
    require(cpu.runSlice(100).kind == ExitKind::SupervisorCall, "initial code did not execute");
    A64ThreadState state{};
    require(cpu.saveThread(state) && state.x[0] == 1, "initial code result mismatch");
    const uint8_t replacement[4] = {0x40, 0x00, 0x80, 0xd2};
    require(memory.write(0x3000, replacement, sizeof(replacement)), "rewrite guest code");
    require(cpu.invalidateCode(0x3000, sizeof(replacement)), "invalidate JIT code cache");
    state.pc = 0x3000; state.x[0] = 0;
    require(cpu.restoreThread(state), "restore state after code rewrite");
    require(cpu.runSlice(100).kind == ExitKind::SupervisorCall, "rewritten code did not execute");
    require(cpu.saveThread(state) && state.x[0] == 2, "JIT executed stale cached instruction");
    require(!cpu.invalidateCode(0x3000, 0), "zero-length invalidation should be rejected");
}
void testFaults() {
    {
        MappedGuestAddressSpace memory(4096);
        const uint8_t instruction[4] = {0x20, 0x00, 0x80, 0xd2};
        require(memory.map(0x4000, 4, GuestMemoryPermission::Read | GuestMemoryPermission::Write, instruction), "map non-executable code");
        DynarmicA64Adapter cpu(memory);
        require(cpu.restoreThread(initialState(0x4000)), "restore execute-fault state");
        const auto exit = cpu.runSlice(10);
        require(exit.kind == ExitKind::MemoryFault && exit.faultAddress == 0x4000, "execute permission fault mismatch");
    }
    {
        MappedGuestAddressSpace memory(4096);
        std::array<uint8_t, 8> code{};
        put32(code, 0, 0xf9400020); put32(code, 4, 0xd4000001);
        require(memory.map(0x5000, 8, GuestMemoryPermission::Read | GuestMemoryPermission::Execute, code.data()), "map load-fault code");
        auto state = initialState(0x5000); state.x[1] = 0x9000;
        DynarmicA64Adapter cpu(memory);
        require(cpu.restoreThread(state), "restore load-fault state");
        const auto exit = cpu.runSlice(10);
        require(exit.kind == ExitKind::MemoryFault && exit.faultAddress == 0x9000, "unmapped load fault mismatch");
    }
    {
        MappedGuestAddressSpace memory(4096);
        std::array<uint8_t, 8> code{};
        put32(code, 0, 0xf9000020); put32(code, 4, 0xd4000001);
        require(memory.map(0x6000, 8, GuestMemoryPermission::Read | GuestMemoryPermission::Execute, code.data()), "map store-fault code");
        auto state = initialState(0x6000); state.x[0] = 7; state.x[1] = 0xa000;
        DynarmicA64Adapter cpu(memory);
        require(cpu.restoreThread(state), "restore store-fault state");
        const auto exit = cpu.runSlice(10);
        require(exit.kind == ExitKind::MemoryFault && exit.faultAddress == 0xa000, "unmapped store fault mismatch");
    }
}

void testSessionOwnedExecution() {
    // A session-owned thread allocates a separate guest TLS page in addition
    // to its executable mappings. A 4 KiB logical budget cannot fit both, so
    // this process fixture uses a bounded 64 KiB arena for code plus TLS.
    auto memory = std::make_unique<MappedGuestAddressSpace>(64u * 1024u);
    std::array<uint8_t, 8> code{};
    put32(code, 0, 0xd2800540); put32(code, 4, 0xd4000001);
    require(memory->map(0x8000, code.size(),
        GuestMemoryPermission::Read | GuestMemoryPermission::Execute, code.data()),
        "map process-owned executable code");
    peanuts::runtime::GuestProcessExecutor process;
    require(process.create(std::move(memory)), "create guest process");
    require(process.beginLoading() && process.finishLoading(), "complete guest load lifecycle");
    require(process.addThread(11, initialState(0x8000)), "create guest execution thread");
    require(process.runSlice(999, 100).kind == ExitKind::InvalidRequest,
            "unknown thread request must be rejected");
    require(process.runSlice(11, 0).kind == ExitKind::InvalidRequest,
            "zero tick budget must be rejected");
    peanuts::runtime::GuestProcessSession::ThreadRecord beforeRun{};
    require(process.thread(11, beforeRun) &&
            beforeRun.state == peanuts::runtime::GuestProcessSession::ThreadState::Ready &&
            process.state() == peanuts::runtime::GuestProcessSession::State::Ready,
            "invalid requests mutated process/thread state");
    const auto exit = process.runSlice(11, 100);
    require(exit.kind == ExitKind::SupervisorCall, "process executor did not receive SVC exit");
    peanuts::runtime::GuestProcessSession::ThreadRecord saved{};
    require(process.thread(11, saved), "read saved guest thread");
    require(saved.context.x[0] == 42 && saved.context.pc == 0x8008,
            "process executor did not persist architectural state");
    require(process.state() == peanuts::runtime::GuestProcessSession::State::Ready,
            "process did not return to ready after SVC boundary");
    require(process.requestStop(), "stop guest process between slices");
    require(process.state() == peanuts::runtime::GuestProcessSession::State::Stopped,
            "guest process did not stop cleanly");
    process.reset();
}

}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_cpusmoke_NativeCpuSmoke_runAll(JNIEnv* env, jobject) {
    std::ostringstream report;
    unsigned passed = 0;
    const auto run = [&](const char* name, void (*test)()) {
        try { test(); ++passed; report << "PASS  " << name << "\n"; }
        catch (const std::exception& error) { report << "FAIL  " << name << " — " << error.what() << "\n"; }
        catch (...) { report << "FAIL  " << name << " — unknown native exception\n"; }
    };
    run("AArch64 instruction execution + guest memory + state", testExecutionAndState);
    run("JIT code-cache invalidation", testCodeCacheInvalidation);
    run("Execute permission + unmapped load/store faults", testFaults);
    run("Session-owned Dynarmic execution + saved thread state", testSessionOwnedExecution);
    report << "\nRESULT: " << passed << "/4 test groups passed"
           << "\nABI: arm64-v8a"
           << "\nBackend: pinned Dynarmic A64";
    return env->NewStringUTF(report.str().c_str());
}
