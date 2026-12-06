#include "guest_process_executor.h"
#include "mapped_guest_address_space.h"
#include "static_elf64_aarch64_loader.h"
#include <jni.h>
#include <cstdint>
#include <memory>
#include <sstream>
#include <stdexcept>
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
std::vector<uint8_t> makeControlledStaticElf() {
    // Minimal static ELF64/AArch64 ET_EXEC containing:
    // MOVZ X0, #42; SVC #0. This is a loader/execution fixture, not homebrew.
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
    put32(elf, 0x1004, 0xd4000001); // SVC #0: diagnostic exit boundary
    return elf;
}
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
             exit.svcNumber == 0 && result == 42 && pc == 0x10008 &&
             process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Ready;
        if (!ok) stage = "verify-ELF-execution";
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
        << ",\"controlledFixtureOnly\":true}";
    return env->NewStringUTF(out.str().c_str());
}
