#include <jni.h>
#include <android/log.h>

#include "peanuts_rust_core_ffi.h"

namespace {
constexpr std::uint32_t kExpectedRustCoreAbiVersion = 1;
constexpr char kRustCoreLogTag[] = "PeanutRustCore";
}

extern "C" JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM*, void*) {
    const std::uint32_t abiVersion = peanuts_rust_core_abi_version();
    const std::int32_t selfCheck = peanuts_rust_core_self_check();
    const bool ready = abiVersion == kExpectedRustCoreAbiVersion && selfCheck == 1;

    __android_log_print(
        ready ? ANDROID_LOG_INFO : ANDROID_LOG_ERROR,
        kRustCoreLogTag,
        "Rust graphics core %s (ABI=%u, selfCheck=%d)",
        ready ? "linked" : "ABI check failed",
        static_cast<unsigned int>(abiVersion),
        static_cast<int>(selfCheck));

    // Preserve the existing C++ runtime if a future Rust-core self-check
    // detects a mismatch. The log entry makes the fault visible during tests.
    return JNI_VERSION_1_6;
}
