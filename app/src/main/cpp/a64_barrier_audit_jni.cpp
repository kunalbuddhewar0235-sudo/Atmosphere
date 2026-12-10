#include "dynarmic_a64_adapter.h"
#include "mapped_guest_address_space.h"

#include <jni.h>
#include <array>
#include <cstdint>
#include <sstream>
#include <stdexcept>
#include <string>

namespace {
using namespace peanuts::cpu;
constexpr uint64_t kCodeBase = 0xD000;
constexpr uint64_t kDataBase = 0xE000;
constexpr uint64_t kExpectedValue = 0xA57B4A771EULL;

template<size_t N>
void put32(std::array<uint8_t, N>& bytes, size_t offset, uint32_t value) {
    if (offset > bytes.size() || bytes.size() - offset < 4)
        throw std::runtime_error("instruction bounds");
    for (size_t i = 0; i < 4; ++i)
        bytes[offset + i] = static_cast<uint8_t>(value >> (8 * i));
}

A64ThreadState initialState(uint64_t pc) {
    A64ThreadState state{};
    state.pc = pc;
    state.sp = 0x7000;
    state.pstate = 0xA0000000;
    return state;
}

std::string escapeJson(const std::string& value) {
    std::string out;
    for (unsigned char ch : value) {
        if (ch == '"' || ch == '\\') {
            out.push_back('\\');
            out.push_back(static_cast<char>(ch));
        } else if (ch == '\n') {
            out += "\\n";
        } else if (ch >= 0x20) {
            out.push_back(static_cast<char>(ch));
        }
    }
    return out;
}
} // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runA64BarrierAudit(
    JNIEnv* env, jobject) {
    int requested = 0;
    int passed = 0;
    std::string stage = "mapping-controlled-a64-barrier-fixture";
    std::string detail;
    const auto check = [&](bool condition, const char* message) {
        ++requested;
        if (!condition) throw std::runtime_error(message);
        ++passed;
    };
    bool dmbIsH = false;
    bool dsbSy = false;
    bool isbObserved = false;
    bool postIsbDispatch = false;
    bool memoryRoundTrip = false;

    try {
        const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
        const auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
        std::array<uint8_t, 24> code{};
        put32(code, 0, 0xF9000024);  // STR X4, [X1]
        put32(code, 4, 0xD5033BBF);  // DMB ISH
        put32(code, 8, 0xF9400022);  // LDR X2, [X1]
        put32(code, 12, 0xD5033F9F); // DSB SY
        put32(code, 16, 0xD5033FDF); // ISB
        put32(code, 20, 0xD4000001); // SVC #0

        MappedGuestAddressSpace memory(4096);
        std::array<uint8_t, 8> initial{};
        check(memory.map(kCodeBase, code.size(), rx, code.data()), "barrier code map failed");
        check(memory.map(kDataBase, initial.size(), rw, initial.data()), "barrier data map failed");

        DynarmicA64Adapter adapter(memory);
        check(adapter.valid(), "Dynarmic adapter invalid");
        auto state = initialState(kCodeBase);
        state.x[1] = kDataBase;
        state.x[4] = kExpectedValue;
        check(adapter.restoreThread(state), "guest state restore failed");

        stage = "executing-dmb-dsb-isb-sequence";
        const auto exit = adapter.runSlice(1000);
        check(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0,
              "post-barrier SVC was not reached");

        A64ThreadState saved{};
        check(adapter.saveThread(saved), "guest state save failed");
        check(saved.x[2] == kExpectedValue, "load after DMB did not observe preceding store");
        memoryRoundTrip = true;
        check(adapter.instructionSynchronizationBarrierCount() == 1,
              "ISB callback count mismatch");
        isbObserved = true;
        postIsbDispatch = true;

        std::array<uint8_t, 8> observed{};
        check(memory.read(kDataBase, observed.data(), observed.size()), "barrier memory readback failed");
        uint64_t value = 0;
        for (size_t i = 0; i < observed.size(); ++i)
            value |= uint64_t{observed[i]} << (8 * i);
        check(value == kExpectedValue, "store before DMB was not committed");
        dmbIsH = true;
        dsbSy = true;
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }

    const bool ok = detail.empty() && requested == passed && dmbIsH &&
        dsbSy && isbObserved && postIsbDispatch && memoryRoundTrip;
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << escapeJson(stage) << "\""
        << ",\"detail\":\"" << escapeJson(detail) << "\""
        << ",\"checksRequested\":" << requested
        << ",\"checksPassed\":" << passed
        << ",\"dmbIshExecuted\":" << (dmbIsH ? "true" : "false")
        << ",\"dsbSyExecuted\":" << (dsbSy ? "true" : "false")
        << ",\"isbCallbackCount\":" << (isbObserved ? 1 : 0)
        << ",\"postIsbDispatch\":" << (postIsbDispatch ? "true" : "false")
        << ",\"memoryRoundTrip\":" << (memoryRoundTrip ? "true" : "false")
        << ",\"horizonMemoryOrdering\":false"
        << ",\"parallelGuestExecution\":false}";
    return env->NewStringUTF(out.str().c_str());
}
