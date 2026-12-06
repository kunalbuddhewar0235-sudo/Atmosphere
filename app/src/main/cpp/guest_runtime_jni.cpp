#include "guest_process_executor.h"
#include "mapped_guest_address_space.h"
#include "static_elf64_aarch64_loader.h"
#include <jni.h>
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
    constexpr int kCycles = 10;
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
