#include "guest_process_executor.h"
#include "mapped_guest_address_space.h"
#include <jni.h>
#include <array>
#include <cstdint>
#include <memory>
#include <sstream>
#include <stdexcept>

namespace {
void put32(std::array<uint8_t, 8>& code, size_t offset, uint32_t value) {
    for (size_t i = 0; i < 4; ++i)
        code[offset + i] = static_cast<uint8_t>(value >> (i * 8u));
}
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestRuntimeSmoke(
    JNIEnv* env, jobject) {
    bool ok = false;
    uint64_t result = 0;
    uint64_t pc = 0;
    std::string stage = "initialize";
    try {
        auto memory = std::make_unique<peanuts::cpu::MappedGuestAddressSpace>(4096);
        std::array<uint8_t, 8> code{};
        // Controlled AArch64 fixture: MOVZ X0, #42; SVC #0.
        put32(code, 0, 0xd2800540);
        put32(code, 4, 0xd4000001);
        if (!memory->map(0x8000, code.size(),
                peanuts::cpu::GuestMemoryPermission::Read |
                peanuts::cpu::GuestMemoryPermission::Execute, code.data()))
            throw std::runtime_error("guest code mapping failed");

        peanuts::runtime::GuestProcessExecutor process;
        if (!process.create(std::move(memory))) throw std::runtime_error("process creation failed");
        if (!process.beginLoading() || !process.finishLoading())
            throw std::runtime_error("controlled fixture lifecycle failed");
        peanuts::cpu::A64ThreadState initial{};
        initial.pc = 0x8000;
        initial.sp = 0x7000;
        initial.pstate = 0x3c5;
        if (!process.addThread(1, initial)) throw std::runtime_error("thread creation failed");

        stage = "execute";
        const auto exit = process.runSlice(1, 100);
        peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
        if (!process.thread(1, saved)) throw std::runtime_error("saved thread unavailable");
        result = saved.context.x[0];
        pc = saved.context.pc;
        ok = exit.kind == peanuts::cpu::ExitKind::SupervisorCall &&
             exit.svcNumber == 0 && result == 42 && pc == 0x8008 &&
             process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Ready;
        if (!ok) stage = "verify-exit-state";
        if (ok) {
            stage = "stop";
            ok = process.requestStop() &&
                 process.state() == peanuts::runtime::GuestProcessExecutor::Session::State::Stopped;
            if (!ok) stage = "verify-stop";
        }
        process.reset();
    } catch (const std::exception& error) {
        stage = error.what();
    } catch (...) {
        stage = "unknown-native-exception";
    }
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << stage << "\""
        << ",\"backend\":\"Dynarmic A64\""
        << ",\"integration\":\"production peanuts_vulkan shared library\""
        << ",\"guestResult\":" << result << ",\"guestPc\":" << pc
        << ",\"controlledFixtureOnly\":true}";
    return env->NewStringUTF(out.str().c_str());
}
