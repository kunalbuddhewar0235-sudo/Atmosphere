#include <jni.h>
#include <android/log.h>

#include "peanuts_rust_core_ffi.h"
#include "vulkan_device_resources.h"
#include <cstdint>
#include <string>

namespace {
constexpr std::uint32_t kExpectedRustCoreAbiVersion = 1;
constexpr char kRustCoreLogTag[] = "PeanutRustCore";
std::uint32_t g_rust_core_abi_version = 0;
std::int32_t g_rust_core_self_check = 0;

std::string jsonEscape(const std::string& input) {
    std::string out;
    out.reserve(input.size() + 8);
    for (unsigned char c : input) {
        switch (c) {
        case '"': out += "\\\""; break;
        case '\\': out += "\\\\"; break;
        case '\n': out += "\\n"; break;
        case '\r': out += "\\r"; break;
        case '\t': out += "\\t"; break;
        default: out += (c < 0x20 ? ' ' : static_cast<char>(c)); break;
        }
    }
    return out;
}
}

extern "C" JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM*, void*) {
    const std::uint32_t abiVersion = peanuts_rust_core_abi_version();
    const std::int32_t selfCheck = peanuts_rust_core_self_check();
    g_rust_core_abi_version = abiVersion;
    g_rust_core_self_check = selfCheck;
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
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_getRustCoreStatus(
    JNIEnv* env, jobject) {
    const bool ready = g_rust_core_abi_version == kExpectedRustCoreAbiVersion &&
        g_rust_core_self_check == 1;
    std::string report = std::string("{\"ok\":") + (ready ? "true" : "false") +
        ",\"abiVersion\":" + std::to_string(g_rust_core_abi_version) +
        ",\"expectedAbiVersion\":" + std::to_string(kExpectedRustCoreAbiVersion) +
        ",\"selfCheck\":" + std::to_string(g_rust_core_self_check) + "}";
    return env->NewStringUTF(report.c_str());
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

    std::string report = R"({"ok":)";
    report += ok ? "true" : "false";
    report += R"(,"level":)" + std::to_string(trimLevel);
    report += R"(,"targetPercent":)" + std::to_string(targetPercent);
    report += R"(,"targetBytes":)" + std::to_string(targetBytes);
    report += R"(,"evictedEntries":)" + std::to_string(evictedEntries);
    report += R"(,"freedBytes":)" + std::to_string(freedBytes);
    report += R"(,"detail":")";
    report += jsonEscape(error.empty() ? "ok" : error);
    report += R"("})";

    // Make memory-pressure behavior observable on real devices even though
    // Android calls onTrimMemory outside the diagnostic UI.
    __android_log_print(
        ok ? ANDROID_LOG_INFO : ANDROID_LOG_WARN,
        kRustCoreLogTag,
        "onTrimMemory level=%d target=%u%% evicted=%zu freed=%llu bytes result=%s",
        static_cast<int>(trimLevel),
        static_cast<unsigned int>(targetPercent),
        evictedEntries,
        static_cast<unsigned long long>(freedBytes),
        error.empty() ? "ok" : error.c_str());
    return env->NewStringUTF(report.c_str());
}
