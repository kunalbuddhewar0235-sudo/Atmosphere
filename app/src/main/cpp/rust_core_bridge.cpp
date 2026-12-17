#include <jni.h>
#include <android/log.h>

#include "peanuts_rust_core_ffi.h"
#include "vulkan_device_resources.h"
#include <cstdint>
#include <string>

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

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_trimMemory(
    JNIEnv* env, jobject, jint trimLevel) {
    uint32_t targetPercent = 100;
    if (trimLevel >= 80) targetPercent = 20;
    else if (trimLevel >= 60) targetPercent = 30;
    else if (trimLevel >= 40) targetPercent = 45;
    else if (trimLevel >= 20) targetPercent = 65;
    else if (trimLevel >= 15) targetPercent = 70;
    else if (trimLevel >= 10) targetPercent = 80;
    else if (trimLevel >= 5) targetPercent = 90;

    const uint64_t targetBytes =
        (peanuts::vulkan::kDefaultVramBudgetBytes * targetPercent) / 100;
    size_t evictedEntries = 0;
    uint64_t freedBytes = 0;
    std::string error;
    const bool ok = peanuts::vulkan::VulkanDeviceResourceManager::trimAllForMemoryPressure(
        targetBytes, evictedEntries, freedBytes, error);

    const std::string report =
        std::string("{\\"ok\\":") + (ok ? "true" : "false") +
        ",\\"level\\":" + std::to_string(trimLevel) +
        ",\\"targetPercent\\":" + std::to_string(targetPercent) +
        ",\\"targetBytes\\":" + std::to_string(targetBytes) +
        ",\\"evictedEntries\\":" + std::to_string(evictedEntries) +
        ",\\"freedBytes\\":" + std::to_string(freedBytes) +
        ",\\"detail\\":\\"" + (error.empty() ? "ok" : error) + "\\"}";
    return env->NewStringUTF(report.c_str());
}
