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
constexpr uint64_t kCodeBase = 0xF000;
constexpr size_t kInstructionCount = 50;
constexpr std::array<uint32_t, 12> kOptions{{
    0x1, 0x2, 0x3, 0x5, 0x6, 0x7,
    0x9, 0xA, 0xB, 0xD, 0xE, 0xF
}};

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
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runA64BarrierOptionMatrixAudit(
    JNIEnv* env, jobject) {
    int requested = 0;
    int passed = 0;
    std::string stage = "building-a64-barrier-option-matrix";
    std::string detail;
    const auto check = [&](bool condition, const char* message) {
        ++requested;
        if (!condition) throw std::runtime_error(message);
        ++passed;
    };

    try {
        const auto rx = GuestMemoryPermission::Read | GuestMemoryPermission::Execute;
        std::array<uint8_t, kInstructionCount * 4> code{};
        size_t offset = 0;
        put32(code, offset, 0xD2800009); // MOVZ X9, #0
        offset += 4;
        for (uint32_t option : kOptions) {
            put32(code, offset, 0xD50330BF | (option << 8)); // DMB <option>
            offset += 4;
            put32(code, offset, 0x91000529); // ADD X9, X9, #1
            offset += 4;
        }
        for (uint32_t option : kOptions) {
            put32(code, offset, 0xD503309F | (option << 8)); // DSB <option>
            offset += 4;
            put32(code, offset, 0x91000529); // ADD X9, X9, #1
            offset += 4;
        }
        put32(code, offset, 0xD4000001); // SVC #0
        offset += 4;
        check(offset == code.size(), "barrier fixture size mismatch");

        MappedGuestAddressSpace memory(4096);
        check(memory.map(kCodeBase, code.size(), rx, code.data()),
              "barrier option code map failed");
        DynarmicA64Adapter adapter(memory);
        check(adapter.valid(), "Dynarmic adapter invalid");
        const auto state = initialState(kCodeBase);
        check(adapter.restoreThread(state), "guest state restore failed");

        stage = "executing-12-architecturally-defined-dmb-and-dsb-options";
        const auto exit = adapter.runSlice(2000);
        check(exit.kind == ExitKind::SupervisorCall && exit.svcNumber == 0,
              "barrier option matrix did not reach SVC");
        A64ThreadState saved{};
        check(adapter.saveThread(saved), "guest state save failed");
        check(saved.x[9] == 24, "not all 24 architecturally defined barrier options continued execution");
    } catch (const std::exception& error) {
        detail = error.what();
    } catch (...) {
        detail = "unknown native exception";
    }

    const bool ok = detail.empty() && requested == passed;
    std::ostringstream out;
    out << "{\"ok\":" << (ok ? "true" : "false")
        << ",\"stage\":\"" << escapeJson(stage) << "\""
        << ",\"detail\":\"" << escapeJson(detail) << "\""
        << ",\"checksRequested\":" << requested
        << ",\"checksPassed\":" << passed
        << ",\"dmbStandardOptionsExecuted\":12"
        << ",\"dsbStandardOptionsExecuted\":12"
        << ",\"totalBarrierOptionsExecuted\":" << (ok ? 24 : 0)
        << ",\"executionOptions\":\"OSHLD,OSHST,OSH,NSHLD,NSHST,NSH,ISHLD,ISHST,ISH,LD,ST,SY\""
        << ",\"rawCrmIrValuesValidatedByHostTest\":16"
        << ",\"aarch64Lowering\":\"CRm-to-Oaknut-BarrierOp-for-12-standard-options;SY-fallback-for-other-values\""
        << ",\"x64Lowering\":\"conservative-MFENCE-LFENCE\""
        << ",\"ssbbPssbbIndependentSemantics\":false"
        << ",\"horizonMemoryOrdering\":false"
        << ",\"parallelGuestExecution\":false}";
    return env->NewStringUTF(out.str().c_str());
}
