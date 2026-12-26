#include "peanuts_rust_core_ffi.h"

#include <jni.h>
#include <sched.h>
#include <unistd.h>

#include <cstdint>
#include <cstring>
#include <iomanip>
#include <limits>
#include <sstream>
#include <string>
#include <vector>

namespace {

constexpr jsize kMaximumKeyBytes = 1024 * 1024;
constexpr std::uint64_t kMaximumSliceInstructions = 1000000;

struct ZeroizingByteVector {
    std::vector<std::uint8_t> bytes;

    ~ZeroizingByteVector() {
        volatile std::uint8_t* cursor = bytes.data();
        for (std::size_t index = 0; index < bytes.size(); ++index) {
            cursor[index] = 0;
        }
    }
};

class ScopedFd {
public:
    explicit ScopedFd(int fd) noexcept : fd_(fd) {}
    ~ScopedFd() { if (fd_ >= 0) ::close(fd_); }
    ScopedFd(const ScopedFd&) = delete;
    ScopedFd& operator=(const ScopedFd&) = delete;
    int get() const noexcept { return fd_; }
    int release() noexcept {
        const int result = fd_;
        fd_ = -1;
        return result;
    }
private:
    int fd_;
};

jstring makeJavaStringFromUtf8(JNIEnv* env, const std::uint8_t* bytes, std::size_t length) {
    if (length > static_cast<std::size_t>(std::numeric_limits<jsize>::max())) return nullptr;

    std::vector<jchar> utf16;
    utf16.reserve(length);
    std::size_t offset = 0;
    while (offset < length) {
        const std::uint8_t first = bytes[offset];
        std::uint32_t codePoint = 0;
        std::size_t width = 0;
        if (first <= 0x7f) {
            codePoint = first;
            width = 1;
        } else if (first >= 0xc2 && first <= 0xdf) {
            codePoint = first & 0x1f;
            width = 2;
        } else if (first >= 0xe0 && first <= 0xef) {
            codePoint = first & 0x0f;
            width = 3;
        } else if (first >= 0xf0 && first <= 0xf4) {
            codePoint = first & 0x07;
            width = 4;
        } else {
            return nullptr;
        }
        if (width > length - offset) return nullptr;
        for (std::size_t index = 1; index < width; ++index) {
            const std::uint8_t continuation = bytes[offset + index];
            if ((continuation & 0xc0) != 0x80) return nullptr;
            codePoint = (codePoint << 6) | (continuation & 0x3f);
        }
        if ((width == 2 && codePoint < 0x80) ||
            (width == 3 && (codePoint < 0x800 ||
                (codePoint >= 0xd800 && codePoint <= 0xdfff))) ||
            (width == 4 && (codePoint < 0x10000 || codePoint > 0x10ffff))) {
            return nullptr;
        }
        if (codePoint <= 0xffff) {
            utf16.push_back(static_cast<jchar>(codePoint));
        } else {
            codePoint -= 0x10000;
            utf16.push_back(static_cast<jchar>(0xd800 + (codePoint >> 10)));
            utf16.push_back(static_cast<jchar>(0xdc00 + (codePoint & 0x3ff)));
        }
        offset += width;
    }

    static constexpr jchar kEmptyString = 0;
    const jchar* data = utf16.empty() ? &kEmptyString : utf16.data();
    return env->NewString(data, static_cast<jsize>(utf16.size()));
}

jstring makeJsonString(JNIEnv* env, const std::string& json) {
    return env->NewStringUTF(json.c_str());
}

const char* titleSessionErrorName(std::int32_t status) {
    switch (status) {
    case 0: return "none";
    case -1: return "invalidArgument";
    case -2: return "invalidFileDescriptor";
    case -3: return "invalidKeys";
    case -4: return "packageSourceOpenFailed";
    case -5: return "authenticatedTitleLoadFailed";
    case -6: return "secureEntropyUnavailable";
    case -7: return "sessionRegistryPoisoned";
    case -8: return "anotherTitleSessionIsActive";
    case -9: return "sessionHandleExhausted";
    case -10: return "sessionNotFound";
    case -11: return "sessionRuntimeFailed";
    case -12: return "invalidInstructionBudget";
    case -13: return "insufficientGuestMemory";
    default: return "unknownTitleSessionError";
    }
}

const char* processStateName(std::uint32_t state) {
    switch (state) {
    case 0: return "empty";
    case 1: return "created";
    case 2: return "loading";
    case 3: return "ready";
    case 4: return "running";
    case 5: return "stopping";
    case 6: return "stopped";
    case 7: return "faulted";
    default: return "unknown";
    }
}

const char* schedulerDispositionName(std::uint32_t disposition) {
    switch (disposition) {
    case 0: return "idle";
    case 1: return "invalidBudget";
    case 2: return "processNotReady";
    case 3: return "processStopped";
    case 4: return "processFaulted";
    case 5: return "sliceBudgetYield";
    case 6: return "kernelServiceBoundary";
    case 7: return "serviceHandled";
    case 8: return "serviceRejected";
    case 9: return "threadBlocked";
    case 10: return "threadExited";
    case 11: return "queueMaintenancePending";
    case 12: return "queueAdmissionFailed";
    case 13: return "invariantFailure";
    default: return "unknown";
    }
}

bool copyJavaBytes(
    JNIEnv* env,
    jbyteArray input,
    ZeroizingByteVector& output,
    bool required,
    const char** failure) {
    if (input == nullptr) {
        if (required) {
            *failure = "requiredKeyDocumentMissing";
            return false;
        }
        return true;
    }

    const jsize length = env->GetArrayLength(input);
    if (length < 0 || length > kMaximumKeyBytes || (required && length == 0)) {
        *failure = "keyFileSizeOutOfRange";
        return false;
    }
    output.bytes.resize(static_cast<std::size_t>(length));
    if (length == 0) return true;

    env->GetByteArrayRegion(
        input, 0, length,
        reinterpret_cast<jbyte*>(output.bytes.data()));
    if (env->ExceptionCheck()) {
        env->ExceptionClear();
        *failure = "keyFileReadFailed";
        return false;
    }
    return true;
}

std::string readLastSessionErrorEscaped() {
    std::uint8_t buffer[1024]{};
    const std::size_t n = peanuts_title_session_last_error(buffer, sizeof(buffer));
    std::string out;
    out.reserve(n + 16);
    for (std::size_t i = 0; i < n; ++i) {
        const unsigned char c = buffer[i];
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

std::string createFailureJson(
    std::int32_t status,
    const char* stage = "authenticatedTitleSessionCreate") {
    const std::string detail = readLastSessionErrorEscaped();
    std::ostringstream json;
    json << "{\"ok\":false,\"stage\":\"" << stage << "\""
         << ",\"status\":" << status
         << ",\"error\":\"" << titleSessionErrorName(status) << "\"";
    if (!detail.empty()) {
        json << ",\"detail\":\"" << detail << "\"";
    }
    json << '}';
    return json.str();
}

std::string stepReportJson(
    std::int32_t status,
    const PeanutsTitleSessionStepReport& report,
    const char* stage) {
    const std::string detail = status == 0 ? "" : readLastSessionErrorEscaped();
    std::ostringstream json;
    json << "{\"ok\":" << (status == 0 ? "true" : "false")
         << ",\"stage\":\"" << stage << "\""
         << ",\"status\":" << status
         << ",\"error\":\"" << titleSessionErrorName(status) << "\""
         << (detail.empty() ? "" : std::string(",\"detail\":\"") + detail + "\"")
         << ",\"processState\":\"" << processStateName(report.process_state) << "\""
         << ",\"processStateCode\":" << report.process_state
         << ",\"disposition\":\"" << schedulerDispositionName(report.disposition) << "\""
         << ",\"dispositionCode\":" << report.disposition
         << ",\"threadId\":\"" << report.thread_id << "\""
         << ",\"programId\":\"" << std::hex << std::setw(16) << std::setfill('0')
         << report.program_id << "\""
         << ",\"entryPoint\":\"0x" << std::hex << report.entry_point << "\""
         << ",\"slicesCompleted\":" << std::dec << report.slices_completed
         << ",\"requeued\":" << (report.requeued != 0 ? "true" : "false") << '}';
    return json.str();
}

std::string guestMemoryPlanJson(
    std::int32_t status,
    const PeanutsGuestMemoryBudgetReport& report) {
    const bool lowMemory = (report.flags & 1U) != 0;
    const bool lowRamDevice = (report.flags & 2U) != 0;
    const char* error = status == 0 ? "none"
        : status == -13 ? (lowMemory ? "androidLowMemory" : "insufficientAvailableMemory")
        : "invalidMemorySample";
    std::ostringstream json;
    json << "{\"ok\":" << (status == 0 ? "true" : "false")
         << ",\"status\":" << status
         << ",\"error\":\"" << error << "\""
         << ",\"totalMemoryBytes\":" << report.total_memory_bytes
         << ",\"availableMemoryBytes\":" << report.available_memory_bytes
         << ",\"hostReserveBytes\":" << report.host_reserve_bytes
         << ",\"guestMemoryBudgetBytes\":" << report.guest_memory_budget_bytes
         << ",\"guestResidentBackingBudgetBytes\":" << report.guest_memory_budget_bytes
         << ",\"switchApplicationPoolBytes\":" << report.absolute_cap_bytes
         << ",\"effectiveCapBytes\":" << report.effective_cap_bytes
         << ",\"absoluteCapBytes\":" << report.absolute_cap_bytes
         << ",\"lowMemory\":" << (lowMemory ? "true" : "false")
         << ",\"lowRamDevice\":" << (lowRamDevice ? "true" : "false") << '}';
    return json.str();
}

} // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_planGuestMemory(
    JNIEnv* env, jobject, jlong totalMemoryBytes, jlong availableMemoryBytes,
    jlong memoryThresholdBytes, jboolean lowMemory, jboolean lowRamDevice) {
    try {
        PeanutsGuestMemoryBudgetReport report{};
        if (totalMemoryBytes <= 0 || availableMemoryBytes < 0 || memoryThresholdBytes < 0 ||
            (lowMemory != JNI_FALSE && lowMemory != JNI_TRUE) ||
            (lowRamDevice != JNI_FALSE && lowRamDevice != JNI_TRUE)) {
            return makeJsonString(env, guestMemoryPlanJson(-1, report));
        }
        const std::int32_t status = peanuts_guest_memory_budget_plan(
            static_cast<std::uint64_t>(totalMemoryBytes),
            static_cast<std::uint64_t>(availableMemoryBytes),
            static_cast<std::uint64_t>(memoryThresholdBytes),
            lowMemory == JNI_TRUE ? 1U : 0U,
            lowRamDevice == JNI_TRUE ? 1U : 0U,
            &report);
        return makeJsonString(env, guestMemoryPlanJson(status, report));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"guestMemoryBudgetPlan","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_createAuthenticatedTitleSessionFromPfs0(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray, jlong totalMemoryBytes, jlong availableMemoryBytes,
    jlong memoryThresholdBytes, jboolean lowMemory, jboolean lowRamDevice) {
    std::uint64_t createdHandle = 0;
    try {
        if (fileDescriptor < 0) {
            return makeJsonString(env, createFailureJson(-2));
        }

        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                std::string("{\"ok\":false,\"stage\":\"titleSessionKeys\",\"error\":\"")
                + keyFailure + "\"}");
        }

        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) {
            return makeJsonString(env, createFailureJson(-2));
        }

        if (totalMemoryBytes <= 0 || availableMemoryBytes < 0 ||
            memoryThresholdBytes < 0 ||
            (lowMemory != JNI_FALSE && lowMemory != JNI_TRUE) ||
            (lowRamDevice != JNI_FALSE && lowRamDevice != JNI_TRUE)) {
            return makeJsonString(env, createFailureJson(-1, "guestMemoryBudgetSample"));
        }

        PeanutsTitleSessionCreateReport report{};
        PeanutsGuestMemoryBudgetReport memoryPlan{};
        const std::int32_t status = peanuts_title_session_create_from_pfs0_owned_fd_with_memory_sample(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            static_cast<std::uint64_t>(totalMemoryBytes),
            static_cast<std::uint64_t>(availableMemoryBytes),
            static_cast<std::uint64_t>(memoryThresholdBytes),
            lowMemory == JNI_TRUE ? 1U : 0U,
            lowRamDevice == JNI_TRUE ? 1U : 0U,
            &report,
            &memoryPlan);

        createdHandle = report.session_handle;
        if (status != 0 || report.abi_version != 1 || report.status != 0 ||
            report.session_handle == 0) {
            if (createdHandle != 0) {
                (void)peanuts_title_session_stop_and_release(createdHandle);
                createdHandle = 0;
            }
            std::string failure = createFailureJson(status != 0 ? status : -11);
            if (memoryPlan.abi_version == 1) {
                failure.pop_back();
                failure += ",\"memoryBudgetPlan\":" +
                    guestMemoryPlanJson(memoryPlan.status, memoryPlan) + "}";
            }
            return makeJsonString(env, failure);
        }

        std::ostringstream json;
        json << "{\"ok\":true,\"stage\":\"authenticatedTitleSessionCreate\""
             << ",\"status\":0,\"sessionHandle\":\"" << report.session_handle << "\""
             << ",\"programId\":\"" << std::hex << std::setw(16) << std::setfill('0')
             << report.program_id << "\""
             << ",\"entryPoint\":\"0x" << std::hex << report.entry_point << "\""
             << ",\"guestMemoryBudgetBytes\":" << std::dec
             << report.guest_memory_budget_bytes
             << ",\"guestResidentBackingBudgetBytes\":" << report.guest_memory_budget_bytes
             << ",\"switchApplicationPoolBytes\":" << memoryPlan.absolute_cap_bytes
             << ",\"memoryBudgetPlan\":" << guestMemoryPlanJson(0, memoryPlan)
             << ",\"launchState\":\"readyForBoundedCpuSlices\""
             << ",\"graphicsSubmissionConnected\":false}";
        jstring result = makeJsonString(env, json.str());
        if (result != nullptr) {
            // Ownership of the live handle is now transferred to Kotlin.
            createdHandle = 0;
            return result;
        }
        (void)peanuts_title_session_stop_and_release(createdHandle);
        createdHandle = 0;
        return nullptr;
    } catch (...) {
        if (createdHandle != 0) {
            (void)peanuts_title_session_stop_and_release(createdHandle);
        }
        return makeJsonString(env,
            R"({"ok":false,"stage":"authenticatedTitleSessionCreate","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_setAuthenticatedTitleCheatProgram(
    JNIEnv* env, jobject, jlong sessionHandle, jintArray programWordsArray, jboolean enabled) {
    constexpr jsize kMaximumCheatWords = 16 * 1024;
    if (sessionHandle <= 0 || programWordsArray == nullptr) {
        return makeJsonString(env, createFailureJson(-1, "setAuthenticatedTitleCheatProgramArguments"));
    }
    const jsize count = env->GetArrayLength(programWordsArray);
    if (count < 0 || count > kMaximumCheatWords) {
        return makeJsonString(env, createFailureJson(-1, "setAuthenticatedTitleCheatProgramLength"));
    }
    std::vector<jint> raw(static_cast<std::size_t>(count));
    if (count > 0) {
        env->GetIntArrayRegion(programWordsArray, 0, count, raw.data());
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return makeJsonString(env, createFailureJson(-1, "setAuthenticatedTitleCheatProgramCopy"));
        }
    }
    std::vector<std::uint32_t> words;
    words.reserve(raw.size());
    for (jint word : raw) {
        words.push_back(static_cast<std::uint32_t>(word));
    }
    const std::int32_t status = peanuts_title_session_set_cheat_program(
        static_cast<std::uint64_t>(sessionHandle),
        words.empty() ? nullptr : words.data(),
        words.size(),
        enabled == JNI_TRUE ? 1u : 0u);
    if (status != 0) {
        return makeJsonString(env, createFailureJson(status, "setAuthenticatedTitleCheatProgram"));
    }
    return makeJsonString(env,
        R"({"ok":true,"stage":"atmosphereCheatProgramInstalled","enabled":true})");
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_setAuthenticatedTitleCheatPaused(
    JNIEnv* env, jobject, jlong sessionHandle, jboolean paused) {
    if (sessionHandle <= 0) {
        return makeJsonString(env, createFailureJson(-1, "setCheatPausedArguments"));
    }
    const std::int32_t status = peanuts_title_session_set_cheat_paused(
        static_cast<std::uint64_t>(sessionHandle), paused == JNI_TRUE ? 1u : 0u);
    if (status != 0) {
        return makeJsonString(env, createFailureJson(status, "setCheatPaused"));
    }
    return makeJsonString(env,
        paused == JNI_TRUE
            ? R"({"ok":true,"stage":"cheatsPaused","enabled":false})"
            : R"({"ok":true,"stage":"cheatsResumed","enabled":true})");
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_registerAuthenticatedTitleCheatMemoryRegion(
    JNIEnv* env, jobject, jlong sessionHandle, jint memoryType, jlong base, jlong size) {
    if (sessionHandle <= 0 || memoryType < 1 || memoryType > 3 || base <= 0 || size <= 0) {
        return makeJsonString(env, createFailureJson(-1, "registerCheatMemoryRegionArguments"));
    }
    const std::int32_t status = peanuts_title_session_register_cheat_memory_region(
        static_cast<std::uint64_t>(sessionHandle),
        static_cast<std::uint32_t>(memoryType),
        static_cast<std::uint64_t>(base),
        static_cast<std::uint64_t>(size));
    if (status != 0) {
        return makeJsonString(env, createFailureJson(status, "registerCheatMemoryRegion"));
    }
    return makeJsonString(env,
        R"({"ok":true,"stage":"cheatMemoryRegionRegistered","status":0})");
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runAuthenticatedTitleSessionSlice(
    JNIEnv* env, jobject, jlong sessionHandle, jlong instructionBudget) {
    try {
        if (sessionHandle <= 0) {
            return makeJsonString(env, createFailureJson(-10, "authenticatedTitleSessionSlice"));
        }
        if (instructionBudget <= 0 ||
            static_cast<std::uint64_t>(instructionBudget) > kMaximumSliceInstructions) {
            return makeJsonString(env, createFailureJson(-12, "authenticatedTitleSessionSlice"));
        }

        PeanutsTitleSessionStepReport report{};
        const std::int32_t status = peanuts_title_session_run_slice(
            static_cast<std::uint64_t>(sessionHandle),
            static_cast<std::uint64_t>(instructionBudget),
            &report);
        return makeJsonString(env, stepReportJson(
            status, report, "authenticatedTitleSessionSlice"));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"authenticatedTitleSessionSlice","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_queryAuthenticatedTitleSession(
    JNIEnv* env, jobject, jlong sessionHandle) {
    try {
        if (sessionHandle <= 0) {
            return makeJsonString(env, createFailureJson(-10, "authenticatedTitleSessionQuery"));
        }
        PeanutsTitleSessionStepReport report{};
        const std::int32_t status = peanuts_title_session_query(
            static_cast<std::uint64_t>(sessionHandle), &report);
        return makeJsonString(env, stepReportJson(
            status, report, "authenticatedTitleSessionQuery"));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"authenticatedTitleSessionQuery","error":"nativeException"})");
    }
}


std::string gpuMemoryOperationJson(std::int32_t status, const char* stage,
                                   const std::string& fields = {}) {
    std::ostringstream json;
    json << "{\"ok\":" << (status == 0 ? "true" : "false")
         << ",\"stage\":\"" << stage << "\""
         << ",\"status\":" << status
         << ",\"error\":\"" << titleSessionErrorName(status) << "\"";
    if (!fields.empty()) json << "," << fields;
    json << '}';
    return json.str();
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_addAuthenticatedTitleGpuVaRegion(
    JNIEnv* env, jobject, jlong sessionHandle, jlong base,
    jint pageSize, jlong pageCount) {
    if (sessionHandle <= 0 || base <= 0 || pageSize <= 0 || pageCount <= 0)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuVaAddRegion"));
    const auto status = peanuts_title_session_add_gpu_va_region(
        static_cast<std::uint64_t>(sessionHandle), static_cast<std::uint64_t>(base),
        static_cast<std::uint32_t>(pageSize), static_cast<std::uint64_t>(pageCount));
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuVaAddRegion"));
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_reserveAuthenticatedTitleGpuVa(
    JNIEnv* env, jobject, jlong sessionHandle, jlong pages,
    jint pageSize, jlong alignment) {
    if (sessionHandle <= 0 || pages <= 0 || pageSize <= 0 || alignment <= 0)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuVaReserve"));
    std::uint64_t gpuVa = 0;
    const auto status = peanuts_title_session_reserve_gpu_va(
        static_cast<std::uint64_t>(sessionHandle), static_cast<std::uint64_t>(pages),
        static_cast<std::uint32_t>(pageSize), static_cast<std::uint64_t>(alignment),
        &gpuVa);
    std::ostringstream fields;
    fields << "\"gpuVa\":\"" << gpuVa << "\"";
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuVaReserve",
                                                       status == 0 ? fields.str() : ""));
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_freeAuthenticatedTitleGpuVa(
    JNIEnv* env, jobject, jlong sessionHandle, jlong gpuVa,
    jlong pages, jint pageSize) {
    if (sessionHandle <= 0 || gpuVa <= 0 || pages <= 0 || pageSize <= 0)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuVaFree"));
    const auto status = peanuts_title_session_free_gpu_va(
        static_cast<std::uint64_t>(sessionHandle), static_cast<std::uint64_t>(gpuVa),
        static_cast<std::uint64_t>(pages), static_cast<std::uint32_t>(pageSize));
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuVaFree"));
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_registerAuthenticatedTitleGpuMemory(
    JNIEnv* env, jobject, jlong sessionHandle, jlong memoryHandle,
    jlong guestCpuBase, jlong byteLength, jint access) {
    if (sessionHandle <= 0 || memoryHandle <= 0 ||
        static_cast<std::uint64_t>(memoryHandle) > std::numeric_limits<std::uint32_t>::max() ||
        guestCpuBase <= 0 || byteLength <= 0 || access < 0 || access > 2)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuMemoryRegister"));
    PeanutsTitleGpuMemoryObjectIdentity identity{};
    const auto status = peanuts_title_session_register_gpu_memory(
        static_cast<std::uint64_t>(sessionHandle),
        static_cast<std::uint32_t>(memoryHandle),
        static_cast<std::uint64_t>(guestCpuBase),
        static_cast<std::uint64_t>(byteLength),
        static_cast<std::uint8_t>(access), &identity);
    std::ostringstream fields;
    fields << "\"memoryHandle\":" << identity.memory_handle
           << ",\"generation\":\"" << identity.generation << "\"";
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuMemoryRegister",
                                                       status == 0 ? fields.str() : ""));
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_mapAuthenticatedTitleGpuBuffer(
    JNIEnv* env, jobject, jlong sessionHandle, jlong memoryHandle,
    jlong generation, jlong bufferOffset, jlong mappingSize, jlong gpuVa) {
    if (sessionHandle <= 0 || memoryHandle <= 0 ||
        static_cast<std::uint64_t>(memoryHandle) > std::numeric_limits<std::uint32_t>::max() || generation <= 0 ||
        bufferOffset < 0 || mappingSize <= 0 || gpuVa <= 0)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuBufferMap"));
    const auto status = peanuts_title_session_map_gpu_buffer(
        static_cast<std::uint64_t>(sessionHandle),
        static_cast<std::uint32_t>(memoryHandle),
        static_cast<std::uint64_t>(generation),
        static_cast<std::uint64_t>(bufferOffset),
        static_cast<std::uint64_t>(mappingSize),
        static_cast<std::uint64_t>(gpuVa));
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuBufferMap"));
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_unmapAuthenticatedTitleGpuBuffer(
    JNIEnv* env, jobject, jlong sessionHandle, jlong gpuVa) {
    if (sessionHandle <= 0 || gpuVa <= 0)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuBufferUnmap"));
    const auto status = peanuts_title_session_unmap_gpu_buffer(
        static_cast<std::uint64_t>(sessionHandle), static_cast<std::uint64_t>(gpuVa));
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuBufferUnmap"));
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_unregisterAuthenticatedTitleGpuMemory(
    JNIEnv* env, jobject, jlong sessionHandle, jlong memoryHandle, jlong generation) {
    if (sessionHandle <= 0 || memoryHandle <= 0 ||
        static_cast<std::uint64_t>(memoryHandle) > std::numeric_limits<std::uint32_t>::max() || generation <= 0)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuMemoryUnregister"));
    const auto status = peanuts_title_session_unregister_gpu_memory(
        static_cast<std::uint64_t>(sessionHandle),
        static_cast<std::uint32_t>(memoryHandle),
        static_cast<std::uint64_t>(generation));
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuMemoryUnregister"));
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_queryAuthenticatedTitleGpuBufferIdentity(
    JNIEnv* env, jobject, jlong sessionHandle, jlong guestGpuVa, jlong byteLength) {
    if (sessionHandle <= 0 || guestGpuVa <= 0 || byteLength <= 0)
        return makeJsonString(env, gpuMemoryOperationJson(-1, "titleGpuBufferIdentity"));
    PeanutsTitleGuestGpuBufferIdentity identity{};
    const auto status = peanuts_title_session_guest_gpu_buffer_identity(
        static_cast<std::uint64_t>(sessionHandle),
        static_cast<std::uint64_t>(guestGpuVa),
        static_cast<std::size_t>(byteLength), &identity);
    std::ostringstream fields;
    fields << "\"memoryHandle\":" << identity.memory_handle
           << ",\"allocationGeneration\":\"" << identity.allocation_generation
           << "\",\"allocationOffset\":\"" << identity.allocation_offset
           << "\",\"contentRevision\":\"" << identity.content_revision << "\"";
    return makeJsonString(env, gpuMemoryOperationJson(status, "titleGpuBufferIdentity",
                                                       status == 0 ? fields.str() : ""));
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_openAuthenticatedTitleNvDrvDevice(
    JNIEnv* env, jobject, jlong sessionHandle, jint deviceKind) {
    if (sessionHandle <= 0 || deviceKind < 0 || deviceKind > 2) {
        return makeJsonString(env, gpuMemoryOperationJson(-1, "nvdrvOpen"));
    }
    std::uint32_t fd = 0;
    const std::int32_t status = peanuts_title_session_nvdrv_open(
        static_cast<std::uint64_t>(sessionHandle),
        static_cast<std::uint32_t>(deviceKind), &fd);
    std::ostringstream json;
    json << "{\"ok\":" << (status == 0 ? "true" : "false")
         << ",\"stage\":\"nvdrvOpen\""
         << ",\"status\":" << status
         << ",\"error\":\"" << titleSessionErrorName(status) << "\""
         << ",\"fd\":" << fd << '}';
    return makeJsonString(env, json.str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_ioctlAuthenticatedTitleNvDrv(
    JNIEnv* env, jobject, jlong sessionHandle, jint fd, jint command, jbyteArray inputArray) {
    if (sessionHandle <= 0 || fd < 0 || inputArray == nullptr) {
        return makeJsonString(env, gpuMemoryOperationJson(-1, "nvdrvIoctl"));
    }
    const jsize inputLength = env->GetArrayLength(inputArray);
    if (inputLength <= 0 || inputLength > 64) {
        return makeJsonString(env, gpuMemoryOperationJson(-1, "nvdrvIoctl"));
    }
    try {
        std::vector<std::uint8_t> input(static_cast<std::size_t>(inputLength));
        env->GetByteArrayRegion(inputArray, 0, inputLength,
                                reinterpret_cast<jbyte*>(input.data()));
        if (env->ExceptionCheck()) return nullptr;

        std::vector<std::uint8_t> output(64, 0);
        std::size_t outputLength = 0;
        std::uint32_t nvResult = 0;
        const std::int32_t status = peanuts_title_session_nvdrv_ioctl(
            static_cast<std::uint64_t>(sessionHandle),
            static_cast<std::uint32_t>(fd),
            static_cast<std::uint32_t>(command),
            input.data(), input.size(),
            output.data(), output.size(), &outputLength, &nvResult);
        if (outputLength > output.size()) {
            return makeJsonString(env, gpuMemoryOperationJson(-1, "nvdrvIoctlOutputBounds"));
        }
        std::ostringstream outputHex;
        for (std::size_t i = 0; i < outputLength; ++i) {
            outputHex << std::hex << std::setw(2) << std::setfill('0')
                      << static_cast<unsigned>(output[i]);
        }
        std::ostringstream json;
        json << "{\"ok\":" << (status == 0 && nvResult == 0 ? "true" : "false")
             << ",\"stage\":\"nvdrvIoctl\""
             << ",\"status\":" << status
             << ",\"error\":\"" << titleSessionErrorName(status) << "\""
             << ",\"nvResult\":" << nvResult
             << ",\"outputLength\":" << outputLength
             << ",\"outputHex\":\"" << outputHex.str() << "\"}";
        return makeJsonString(env, json.str());
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"nvdrvIoctl","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_closeAuthenticatedTitleNvDrvDevice(
    JNIEnv* env, jobject, jlong sessionHandle, jint fd) {
    if (sessionHandle <= 0 || fd < 0) {
        return makeJsonString(env, gpuMemoryOperationJson(-1, "nvdrvClose"));
    }
    const std::int32_t status = peanuts_title_session_nvdrv_close(
        static_cast<std::uint64_t>(sessionHandle), static_cast<std::uint32_t>(fd));
    return makeJsonString(env, gpuMemoryOperationJson(status, "nvdrvClose"));
}


extern "C" JNIEXPORT jboolean JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_updateAuthenticatedTitleHidKey(
    JNIEnv*, jobject, jlong sessionHandle, jint deviceId, jint androidKeyCode, jboolean pressed) {
    if (sessionHandle <= 0) return JNI_FALSE;
    std::uint32_t mapped = 0;
    const std::int32_t status = peanuts_title_session_hid_update_key(
        static_cast<std::uint64_t>(sessionHandle), deviceId, androidKeyCode,
        pressed == JNI_TRUE ? 1U : 0U, &mapped);
    return status == 0 && mapped != 0 ? JNI_TRUE : JNI_FALSE;
}

extern "C" JNIEXPORT jboolean JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_updateAuthenticatedTitleHidAxes(
    JNIEnv*, jobject, jlong sessionHandle, jint deviceId,
    jfloat leftX, jfloat leftY, jfloat rightX, jfloat rightY,
    jfloat leftTrigger, jfloat rightTrigger) {
    if (sessionHandle <= 0) return JNI_FALSE;
    const std::int32_t status = peanuts_title_session_hid_update_axes(
        static_cast<std::uint64_t>(sessionHandle), deviceId,
        leftX, leftY, rightX, rightY, leftTrigger, rightTrigger);
    return status == 0 ? JNI_TRUE : JNI_FALSE;
}

extern "C" JNIEXPORT jboolean JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_updateAuthenticatedTitleHidTouch(
    JNIEnv*, jobject, jlong sessionHandle, jint pointerId, jfloat x, jfloat y,
    jint width, jint height, jboolean active) {
    if (sessionHandle <= 0 || pointerId < 0 || width <= 0 || height <= 0)
        return JNI_FALSE;
    const std::int32_t status = peanuts_title_session_hid_update_touch(
        static_cast<std::uint64_t>(sessionHandle), static_cast<std::uint32_t>(pointerId),
        x, y, static_cast<std::uint32_t>(width), static_cast<std::uint32_t>(height),
        active == JNI_TRUE ? 1U : 0U);
    return status == 0 ? JNI_TRUE : JNI_FALSE;
}

extern "C" JNIEXPORT jboolean JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_removeAuthenticatedTitleHidInputDevice(
    JNIEnv*, jobject, jlong sessionHandle, jint deviceId) {
    if (sessionHandle <= 0 || deviceId < -1) return JNI_FALSE;
    const std::int32_t status = peanuts_title_session_hid_remove_device(
        static_cast<std::uint64_t>(sessionHandle), deviceId);
    return status == 0 ? JNI_TRUE : JNI_FALSE;
}

extern "C" JNIEXPORT jboolean JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_clearAuthenticatedTitleHidTouches(
    JNIEnv*, jobject, jlong sessionHandle) {
    if (sessionHandle <= 0) return JNI_FALSE;
    const std::int32_t status = peanuts_title_session_hid_clear_touches(
        static_cast<std::uint64_t>(sessionHandle));
    return status == 0 ? JNI_TRUE : JNI_FALSE;
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_trimAuthenticatedTitleSessionMemory(
    JNIEnv* env, jobject, jlong sessionHandle) {
    try {
        if (sessionHandle <= 0) {
            return makeJsonString(env, gpuMemoryOperationJson(-1, "guestMemoryTrim"));
        }
        std::uint64_t releasedBytes = 0;
        const std::int32_t status = peanuts_title_session_trim_cached_guest_memory(
            static_cast<std::uint64_t>(sessionHandle), &releasedBytes);
        std::ostringstream fields;
        fields << "\"releasedBytes\":" << releasedBytes;
        return makeJsonString(env, gpuMemoryOperationJson(
            status, "guestMemoryTrim", status == 0 ? fields.str() : ""));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"guestMemoryTrim","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_recompressAuthenticatedTitleSessionZstd(
    JNIEnv* env, jobject, jlong sessionHandle, jint maximumPages) {
    try {
        if (sessionHandle <= 0 || maximumPages <= 0 || maximumPages > 64) {
            return makeJsonString(env, gpuMemoryOperationJson(-1, "guestMemoryZstdRecompression"));
        }
        PeanutsTitleSessionZstdRecompressionReport report{};
        const std::int32_t status = peanuts_title_session_recompress_idle_guest_memory_zstd(
            static_cast<std::uint64_t>(sessionHandle),
            static_cast<std::uint32_t>(maximumPages),
            &report);
        std::ostringstream fields;
        fields << "\"pagesExamined\":" << report.pages_examined
               << ",\"pagesRecompressed\":" << report.pages_recompressed
               << ",\"bytesReclaimed\":" << report.bytes_reclaimed;
        return makeJsonString(env, gpuMemoryOperationJson(
            status, "guestMemoryZstdRecompression", status == 0 ? fields.str() : ""));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"guestMemoryZstdRecompression","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_applyAuthenticatedTitleSessionMemoryPressure(
    JNIEnv* env, jobject, jlong sessionHandle, jlong totalMemoryBytes,
    jlong availableMemoryBytes, jlong memoryThresholdBytes,
    jboolean lowMemory, jboolean lowRamDevice) {
    try {
        if (sessionHandle <= 0 || totalMemoryBytes <= 0 || availableMemoryBytes < 0
            || memoryThresholdBytes < 0) {
            return makeJsonString(env, gpuMemoryOperationJson(-1, "guestMemoryPressure"));
        }
        PeanutsTitleSessionMemoryPressureReport report{};
        const std::int32_t status = peanuts_title_session_apply_memory_pressure(
            static_cast<std::uint64_t>(sessionHandle),
            static_cast<std::uint64_t>(totalMemoryBytes),
            static_cast<std::uint64_t>(availableMemoryBytes),
            static_cast<std::uint64_t>(memoryThresholdBytes),
            lowMemory == JNI_TRUE ? 1u : 0u,
            lowRamDevice == JNI_TRUE ? 1u : 0u,
            &report);
        std::ostringstream fields;
        fields << "\"budgetStatus\":" << report.budget_status
               << ",\"releasedCachedBytes\":" << report.released_cached_bytes
               << ",\"previousBudgetBytes\":" << report.previous_budget_bytes
               << ",\"requestedBudgetBytes\":" << report.requested_budget_bytes
               << ",\"appliedBudgetBytes\":" << report.applied_budget_bytes
               << ",\"committedBytes\":" << report.committed_bytes;
        return makeJsonString(env, gpuMemoryOperationJson(
            status, "guestMemoryPressure", status == 0 ? fields.str() : ""));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"guestMemoryPressure","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_createAuthenticatedTitleSessionFromXci(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray, jlong totalMemoryBytes, jlong availableMemoryBytes,
    jlong memoryThresholdBytes, jboolean lowMemory, jboolean lowRamDevice) {
    std::uint64_t createdHandle = 0;
    try {
        if (fileDescriptor < 0) {
            return makeJsonString(env, createFailureJson(-2));
        }

        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                std::string("{\"ok\":false,\"stage\":\"titleSessionKeys\",\"error\":\"")
                + keyFailure + "\"}");
        }

        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) {
            return makeJsonString(env, createFailureJson(-2));
        }

        if (totalMemoryBytes <= 0 || availableMemoryBytes < 0 ||
            memoryThresholdBytes < 0 ||
            (lowMemory != JNI_FALSE && lowMemory != JNI_TRUE) ||
            (lowRamDevice != JNI_FALSE && lowRamDevice != JNI_TRUE)) {
            return makeJsonString(env, createFailureJson(-1, "guestMemoryBudgetSample"));
        }

        PeanutsTitleSessionCreateReport report{};
        PeanutsGuestMemoryBudgetReport memoryPlan{};
        const std::int32_t status = peanuts_title_session_create_from_xci_owned_fd_with_memory_sample(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            static_cast<std::uint64_t>(totalMemoryBytes),
            static_cast<std::uint64_t>(availableMemoryBytes),
            static_cast<std::uint64_t>(memoryThresholdBytes),
            lowMemory == JNI_TRUE ? 1U : 0U,
            lowRamDevice == JNI_TRUE ? 1U : 0U,
            &report,
            &memoryPlan);

        createdHandle = report.session_handle;
        if (status != 0 || report.abi_version != 1 || report.status != 0 ||
            report.session_handle == 0) {
            if (createdHandle != 0) {
                (void)peanuts_title_session_stop_and_release(createdHandle);
                createdHandle = 0;
            }
            std::string failure = createFailureJson(status != 0 ? status : -11);
            if (memoryPlan.abi_version == 1) {
                failure.pop_back();
                failure += ",\"memoryBudgetPlan\":" +
                    guestMemoryPlanJson(memoryPlan.status, memoryPlan) + "}";
            }
            return makeJsonString(env, failure);
        }

        std::ostringstream json;
        json << "{\"ok\":true,\"stage\":\"authenticatedTitleSessionCreate\""
             << ",\"status\":0,\"sessionHandle\":\"" << report.session_handle << "\""
             << ",\"programId\":\"" << std::hex << std::setw(16) << std::setfill('0')
             << report.program_id << "\""
             << ",\"entryPoint\":\"0x" << std::hex << report.entry_point << "\""
             << ",\"guestMemoryBudgetBytes\":" << std::dec
             << report.guest_memory_budget_bytes
             << ",\"guestResidentBackingBudgetBytes\":" << report.guest_memory_budget_bytes
             << ",\"switchApplicationPoolBytes\":" << memoryPlan.absolute_cap_bytes
             << ",\"memoryBudgetPlan\":" << guestMemoryPlanJson(0, memoryPlan)
             << ",\"launchState\":\"readyForBoundedCpuSlices\""
             << ",\"graphicsSubmissionConnected\":false}";
        jstring result = makeJsonString(env, json.str());
        if (result != nullptr) {
            // Ownership of the live handle is now transferred to Kotlin.
            createdHandle = 0;
            return result;
        }
        (void)peanuts_title_session_stop_and_release(createdHandle);
        createdHandle = 0;
        return nullptr;
    } catch (...) {
        if (createdHandle != 0) {
            (void)peanuts_title_session_stop_and_release(createdHandle);
        }
        return makeJsonString(env,
            R"({"ok":false,"stage":"authenticatedTitleSessionCreate","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_stopAuthenticatedTitleSession(
    JNIEnv* env, jobject, jlong sessionHandle) {
    try {
        if (sessionHandle <= 0) {
            return makeJsonString(env, createFailureJson(-10, "authenticatedTitleSessionStop"));
        }
        const std::int32_t status = peanuts_title_session_stop_and_release(
            static_cast<std::uint64_t>(sessionHandle));
        std::ostringstream json;
        json << "{\"ok\":" << (status == 0 ? "true" : "false")
             << ",\"stage\":\"authenticatedTitleSessionStop\""
             << ",\"status\":" << status
             << ",\"error\":\"" << titleSessionErrorName(status) << "\""
             << ",\"sessionReleased\":" << (status == 0 ? "true" : "false") << '}';
        return makeJsonString(env, json.str());
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"authenticatedTitleSessionStop","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_verifyTitleReadinessFromPfs0(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray) {
    try {
        if (fileDescriptor < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"titleReadinessFd","detail":"Invalid file descriptor."})");
        }
        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                std::string("{\"ok\":false,\"stage\":\"titleReadinessKeys\",\"detail\":\"")
                + keyFailure + "\"}");
        }
        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"titleReadinessFd","detail":"Could not duplicate package descriptor."})");
        }
        std::vector<std::uint8_t> buffer(8192, 0);
        std::size_t outLen = 0;
        const std::int32_t status = peanuts_verify_title_readiness_pfs0_owned_fd(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            buffer.data(), buffer.size(), &outLen);
        if (outLen > 0 && outLen <= buffer.size()) {
            return makeJsonString(env,
                std::string(reinterpret_cast<const char*>(buffer.data()), outLen));
        }
        return makeJsonString(env,
            std::string("{\"ok\":false,\"stage\":\"titleReadinessFfi\",\"detail\":\"status ")
            + std::to_string(status) + "\"}");
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"titleReadinessException","detail":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_verifyTitleReadinessFromXci(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray) {
    try {
        if (fileDescriptor < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"titleReadinessFd","detail":"Invalid file descriptor."})");
        }
        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                std::string("{\"ok\":false,\"stage\":\"titleReadinessKeys\",\"detail\":\"")
                + keyFailure + "\"}");
        }
        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"titleReadinessFd","detail":"Could not duplicate package descriptor."})");
        }
        std::vector<std::uint8_t> buffer(8192, 0);
        std::size_t outLen = 0;
        const std::int32_t status = peanuts_verify_title_readiness_xci_owned_fd(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            buffer.data(), buffer.size(), &outLen);
        if (outLen > 0 && outLen <= buffer.size()) {
            return makeJsonString(env,
                std::string(reinterpret_cast<const char*>(buffer.data()), outLen));
        }
        return makeJsonString(env,
            std::string("{\"ok\":false,\"stage\":\"titleReadinessFfi\",\"detail\":\"status ")
            + std::to_string(status) + "\"}");
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"titleReadinessException","detail":"nativeException"})");
    }
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectVerifiedCnmtFromPfs0(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray) {
    try {
        if (fileDescriptor < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"verifiedCnmtFd","errorCode":-2})");
        }
        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"verifiedCnmtKeys","errorCode":-3})");
        }
        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"verifiedCnmtFd","errorCode":-2})");
        }
        std::vector<std::uint8_t> buffer(4096, 0);
        std::size_t outLen = 0;
        const std::int32_t status = peanuts_inspect_verified_cnmt_pfs0_owned_fd(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            buffer.data(), buffer.size(), &outLen);
        if (outLen > 0 && outLen <= buffer.size()) {
            return makeJsonString(env,
                std::string(reinterpret_cast<const char*>(buffer.data()), outLen));
        }
        return makeJsonString(env,
            std::string("{\"ok\":false,\"stage\":\"verifiedCnmtFfi\",\"errorCode\":")
            + std::to_string(status) + "}");
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"verifiedCnmtException","errorCode":-99})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_inspectVerifiedCnmtFromXci(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray) {
    try {
        if (fileDescriptor < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"verifiedCnmtFd","errorCode":-2})");
        }
        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"verifiedCnmtKeys","errorCode":-3})");
        }
        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) {
            return makeJsonString(env,
                R"({"ok":false,"stage":"verifiedCnmtFd","errorCode":-2})");
        }
        std::vector<std::uint8_t> buffer(4096, 0);
        std::size_t outLen = 0;
        const std::int32_t status = peanuts_inspect_verified_cnmt_xci_owned_fd(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            buffer.data(), buffer.size(), &outLen);
        if (outLen > 0 && outLen <= buffer.size()) {
            return makeJsonString(env,
                std::string(reinterpret_cast<const char*>(buffer.data()), outLen));
        }
        return makeJsonString(env,
            std::string("{\"ok\":false,\"stage\":\"verifiedCnmtFfi\",\"errorCode\":")
            + std::to_string(status) + "}");
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"verifiedCnmtException","errorCode":-99})");
    }
}


extern "C" JNIEXPORT jobject JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_extractControlMetadataFromPfs0(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray, jintArray languagePreferencesArray) {
    constexpr std::size_t kMaximumControlIconBytes = 8u * 1024u * 1024u;
    try {
        auto makeBundle = [&]() -> jobject {
            jclass bundleClass = env->FindClass("android/os/Bundle");
            if (bundleClass == nullptr) return nullptr;
            jmethodID constructor = env->GetMethodID(bundleClass, "<init>", "()V");
            if (constructor == nullptr) return nullptr;
            return env->NewObject(bundleClass, constructor);
        };
        auto putInt = [&](jobject bundle, const char* key, jint value) {
            jclass type = env->GetObjectClass(bundle);
            jmethodID method = env->GetMethodID(type, "putInt", "(Ljava/lang/String;I)V");
            jstring name = env->NewStringUTF(key);
            if (method != nullptr && name != nullptr) env->CallVoidMethod(bundle, method, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
            env->DeleteLocalRef(type);
        };
        auto putBoolean = [&](jobject bundle, const char* key, jboolean value) {
            jclass type = env->GetObjectClass(bundle);
            jmethodID method = env->GetMethodID(type, "putBoolean", "(Ljava/lang/String;Z)V");
            jstring name = env->NewStringUTF(key);
            if (method != nullptr && name != nullptr) env->CallVoidMethod(bundle, method, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
            env->DeleteLocalRef(type);
        };
        auto putString = [&](jobject bundle, const char* key, jstring value) {
            jclass type = env->GetObjectClass(bundle);
            jmethodID method = env->GetMethodID(
                type, "putString", "(Ljava/lang/String;Ljava/lang/String;)V");
            jstring name = env->NewStringUTF(key);
            if (method != nullptr && name != nullptr) env->CallVoidMethod(bundle, method, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
            env->DeleteLocalRef(type);
        };
        auto fail = [&](jint status) -> jobject {
            jobject bundle = makeBundle();
            if (bundle == nullptr) return nullptr;
            putBoolean(bundle, "ok", JNI_FALSE);
            putInt(bundle, "errorCode", status);
            return bundle;
        };

        if (fileDescriptor < 0) return fail(-1);
        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return fail(-2);
        }

        std::vector<std::uint32_t> preferences;
        if (languagePreferencesArray != nullptr) {
            const jsize count = env->GetArrayLength(languagePreferencesArray);
            if (count < 0 || count > 16) return fail(-3);
            std::vector<jint> raw(static_cast<std::size_t>(count));
            if (count > 0) {
                env->GetIntArrayRegion(languagePreferencesArray, 0, count, raw.data());
                if (env->ExceptionCheck()) {
                    env->ExceptionClear();
                    return fail(-3);
                }
            }
            preferences.reserve(raw.size());
            for (jint value : raw) {
                if (value < 0 || value >= 16) return fail(-3);
                preferences.push_back(static_cast<std::uint32_t>(value));
            }
        }

        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) return fail(-1);

        std::vector<std::uint8_t> title(4096, 0);
        std::vector<std::uint8_t> publisher(2048, 0);
        std::vector<std::uint8_t> displayVersion(256, 0);
        std::vector<std::uint8_t> icon(kMaximumControlIconBytes, 0);
        PeanutsControlMetadataReportFfi report{};
        const std::int32_t status = peanuts_control_metadata_extract_from_pfs0_owned_fd(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            0,
            preferences.empty() ? nullptr : preferences.data(),
            preferences.size(),
            title.data(), title.size(),
            publisher.data(), publisher.size(),
            displayVersion.data(), displayVersion.size(),
            icon.data(), icon.size(),
            &report);
        if (status != 0 || report.abi_version != 1 ||
            report.status != 0 || report.title_len > title.size() ||
            report.publisher_len > publisher.size() ||
            report.display_version_len > displayVersion.size() ||
            report.icon_len > icon.size()) {
            return fail(status != 0 ? status : -4);
        }

        jobject bundle = makeBundle();
        if (bundle == nullptr) return nullptr;
        putBoolean(bundle, "ok", JNI_TRUE);
        putInt(bundle, "titleVersion", static_cast<jint>(report.title_version));
        putInt(bundle, "language", static_cast<jint>(report.language));
        jclass bundleClass = env->GetObjectClass(bundle);
        jmethodID putLongMethod = env->GetMethodID(
            bundleClass, "putLong", "(Ljava/lang/String;J)V");
        jmethodID putBytesMethod = env->GetMethodID(
            bundleClass, "putByteArray", "(Ljava/lang/String;[B)V");
        auto putLong = [&](const char* key, jlong value) {
            jstring name = env->NewStringUTF(key);
            if (putLongMethod != nullptr && name != nullptr)
                env->CallVoidMethod(bundle, putLongMethod, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
        };
        auto putText = [&](const char* key, const std::vector<std::uint8_t>& bytes, std::size_t length) {
            jstring textValue = makeJavaStringFromUtf8(env, bytes.data(), length);
            if (textValue == nullptr) return false;
            putString(bundle, key, textValue);
            env->DeleteLocalRef(textValue);
            return !env->ExceptionCheck();
        };
        putLong("titleId", static_cast<jlong>(report.title_id));
        if (!putText("title", title, report.title_len) ||
            !putText("publisher", publisher, report.publisher_len) ||
            !putText("displayVersion", displayVersion, report.display_version_len)) {
            if (env->ExceptionCheck()) env->ExceptionClear();
            env->DeleteLocalRef(bundleClass);
            return fail(-5);
        }

        jbyteArray iconArray = env->NewByteArray(static_cast<jsize>(report.icon_len));
        if (iconArray == nullptr) {
            env->DeleteLocalRef(bundleClass);
            return nullptr;
        }
        if (report.icon_len > 0) {
            env->SetByteArrayRegion(
                iconArray, 0, static_cast<jsize>(report.icon_len),
                reinterpret_cast<const jbyte*>(icon.data()));
            if (env->ExceptionCheck()) {
                env->ExceptionClear();
                env->DeleteLocalRef(iconArray);
                env->DeleteLocalRef(bundleClass);
                return fail(-5);
            }
        }
        jstring iconKey = env->NewStringUTF("iconBytes");
        if (putBytesMethod != nullptr && iconKey != nullptr)
            env->CallVoidMethod(bundle, putBytesMethod, iconKey, iconArray);
        if (iconKey != nullptr) env->DeleteLocalRef(iconKey);
        env->DeleteLocalRef(iconArray);
        env->DeleteLocalRef(bundleClass);
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return fail(-5);
        }
        return bundle;
    } catch (...) {
        return nullptr;
    }
}

extern "C" JNIEXPORT jobject JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_extractControlMetadataFromXci(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray, jintArray languagePreferencesArray) {
    constexpr std::size_t kMaximumControlIconBytes = 8u * 1024u * 1024u;
    try {
        auto makeBundle = [&]() -> jobject {
            jclass bundleClass = env->FindClass("android/os/Bundle");
            if (bundleClass == nullptr) return nullptr;
            jmethodID constructor = env->GetMethodID(bundleClass, "<init>", "()V");
            if (constructor == nullptr) return nullptr;
            return env->NewObject(bundleClass, constructor);
        };
        auto putInt = [&](jobject bundle, const char* key, jint value) {
            jclass type = env->GetObjectClass(bundle);
            jmethodID method = env->GetMethodID(type, "putInt", "(Ljava/lang/String;I)V");
            jstring name = env->NewStringUTF(key);
            if (method != nullptr && name != nullptr) env->CallVoidMethod(bundle, method, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
            env->DeleteLocalRef(type);
        };
        auto putBoolean = [&](jobject bundle, const char* key, jboolean value) {
            jclass type = env->GetObjectClass(bundle);
            jmethodID method = env->GetMethodID(type, "putBoolean", "(Ljava/lang/String;Z)V");
            jstring name = env->NewStringUTF(key);
            if (method != nullptr && name != nullptr) env->CallVoidMethod(bundle, method, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
            env->DeleteLocalRef(type);
        };
        auto putString = [&](jobject bundle, const char* key, jstring value) {
            jclass type = env->GetObjectClass(bundle);
            jmethodID method = env->GetMethodID(
                type, "putString", "(Ljava/lang/String;Ljava/lang/String;)V");
            jstring name = env->NewStringUTF(key);
            if (method != nullptr && name != nullptr) env->CallVoidMethod(bundle, method, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
            env->DeleteLocalRef(type);
        };
        auto fail = [&](jint status) -> jobject {
            jobject bundle = makeBundle();
            if (bundle == nullptr) return nullptr;
            putBoolean(bundle, "ok", JNI_FALSE);
            putInt(bundle, "errorCode", status);
            return bundle;
        };

        if (fileDescriptor < 0) return fail(-1);
        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return fail(-2);
        }

        std::vector<std::uint32_t> preferences;
        if (languagePreferencesArray != nullptr) {
            const jsize count = env->GetArrayLength(languagePreferencesArray);
            if (count < 0 || count > 16) return fail(-3);
            std::vector<jint> raw(static_cast<std::size_t>(count));
            if (count > 0) {
                env->GetIntArrayRegion(languagePreferencesArray, 0, count, raw.data());
                if (env->ExceptionCheck()) {
                    env->ExceptionClear();
                    return fail(-3);
                }
            }
            preferences.reserve(raw.size());
            for (jint value : raw) {
                if (value < 0 || value >= 16) return fail(-3);
                preferences.push_back(static_cast<std::uint32_t>(value));
            }
        }

        ScopedFd ownedFd(::dup(fileDescriptor));
        if (ownedFd.get() < 0) return fail(-1);

        std::vector<std::uint8_t> title(4096, 0);
        std::vector<std::uint8_t> publisher(2048, 0);
        std::vector<std::uint8_t> displayVersion(256, 0);
        std::vector<std::uint8_t> icon(kMaximumControlIconBytes, 0);
        PeanutsControlMetadataReportFfi report{};
        const std::int32_t status = peanuts_control_metadata_extract_from_xci_owned_fd(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            0,
            preferences.empty() ? nullptr : preferences.data(),
            preferences.size(),
            title.data(), title.size(),
            publisher.data(), publisher.size(),
            displayVersion.data(), displayVersion.size(),
            icon.data(), icon.size(),
            &report);
        if (status != 0 || report.abi_version != 1 ||
            report.status != 0 || report.title_len > title.size() ||
            report.publisher_len > publisher.size() ||
            report.display_version_len > displayVersion.size() ||
            report.icon_len > icon.size()) {
            return fail(status != 0 ? status : -4);
        }

        jobject bundle = makeBundle();
        if (bundle == nullptr) return nullptr;
        putBoolean(bundle, "ok", JNI_TRUE);
        putInt(bundle, "titleVersion", static_cast<jint>(report.title_version));
        putInt(bundle, "language", static_cast<jint>(report.language));
        jclass bundleClass = env->GetObjectClass(bundle);
        jmethodID putLongMethod = env->GetMethodID(
            bundleClass, "putLong", "(Ljava/lang/String;J)V");
        jmethodID putBytesMethod = env->GetMethodID(
            bundleClass, "putByteArray", "(Ljava/lang/String;[B)V");
        auto putLong = [&](const char* key, jlong value) {
            jstring name = env->NewStringUTF(key);
            if (putLongMethod != nullptr && name != nullptr)
                env->CallVoidMethod(bundle, putLongMethod, name, value);
            if (name != nullptr) env->DeleteLocalRef(name);
        };
        auto putText = [&](const char* key, const std::vector<std::uint8_t>& bytes, std::size_t length) {
            jstring textValue = makeJavaStringFromUtf8(env, bytes.data(), length);
            if (textValue == nullptr) return false;
            putString(bundle, key, textValue);
            env->DeleteLocalRef(textValue);
            return !env->ExceptionCheck();
        };
        putLong("titleId", static_cast<jlong>(report.title_id));
        if (!putText("title", title, report.title_len) ||
            !putText("publisher", publisher, report.publisher_len) ||
            !putText("displayVersion", displayVersion, report.display_version_len)) {
            if (env->ExceptionCheck()) env->ExceptionClear();
            env->DeleteLocalRef(bundleClass);
            return fail(-5);
        }

        jbyteArray iconArray = env->NewByteArray(static_cast<jsize>(report.icon_len));
        if (iconArray == nullptr) {
            env->DeleteLocalRef(bundleClass);
            return nullptr;
        }
        if (report.icon_len > 0) {
            env->SetByteArrayRegion(
                iconArray, 0, static_cast<jsize>(report.icon_len),
                reinterpret_cast<const jbyte*>(icon.data()));
            if (env->ExceptionCheck()) {
                env->ExceptionClear();
                env->DeleteLocalRef(iconArray);
                env->DeleteLocalRef(bundleClass);
                return fail(-5);
            }
        }
        jstring iconKey = env->NewStringUTF("iconBytes");
        if (putBytesMethod != nullptr && iconKey != nullptr)
            env->CallVoidMethod(bundle, putBytesMethod, iconKey, iconArray);
        if (iconKey != nullptr) env->DeleteLocalRef(iconKey);
        env->DeleteLocalRef(iconArray);
        env->DeleteLocalRef(bundleClass);
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return fail(-5);
        }
        return bundle;
    } catch (...) {
        return nullptr;
    }
}



extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_mountAuthenticatedTitleSessionBktrUpdateFromPfs0(
    JNIEnv* env, jobject, jlong sessionHandle, jint baseFileDescriptor,
    jint updateFileDescriptor, jbyteArray prodKeysArray, jbyteArray titleKeysArray,
    jint programIdOffset) {
    try {
        if (sessionHandle <= 0 || baseFileDescriptor < 0 || updateFileDescriptor < 0 ||
            programIdOffset < 0 || programIdOffset > 255) {
            return makeJsonString(env, createFailureJson(-1, "mountBktrUpdateArguments"));
        }

        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                std::string("{\"ok\":false,\"stage\":\"mountBktrUpdateKeys\",\"error\":\"")
                + keyFailure + "\"}");
        }

        ScopedFd ownedBaseFd(::dup(baseFileDescriptor));
        ScopedFd ownedUpdateFd(::dup(updateFileDescriptor));
        if (ownedBaseFd.get() < 0 || ownedUpdateFd.get() < 0) {
            return makeJsonString(env, createFailureJson(-2, "mountBktrUpdateDescriptor"));
        }

        const std::int32_t status = peanuts_title_session_mount_bktr_update_from_pfs0_owned_fds(
            static_cast<std::uint64_t>(sessionHandle),
            ownedBaseFd.release(),
            ownedUpdateFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            static_cast<std::uint32_t>(programIdOffset));
        if (status != 0) {
            return makeJsonString(env, createFailureJson(status, "mountAuthenticatedBktrUpdate"));
        }
        return makeJsonString(env,
            R"({"ok":true,"stage":"authenticatedBktrUpdateMount","status":0})");
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"mountAuthenticatedBktrUpdate","error":"nativeException"})");
    }
}


extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_mountAuthenticatedTitleSessionBktrUpdateFromXci(
    JNIEnv* env, jobject, jlong sessionHandle, jint baseFileDescriptor,
    jint updateFileDescriptor, jbyteArray prodKeysArray, jbyteArray titleKeysArray,
    jint programIdOffset) {
    try {
        if (sessionHandle <= 0 || baseFileDescriptor < 0 || updateFileDescriptor < 0 ||
            programIdOffset < 0 || programIdOffset > 255) {
            return makeJsonString(env, createFailureJson(-1, "mountXciBktrUpdateArguments"));
        }

        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                std::string("{\"ok\":false,\"stage\":\"mountXciBktrUpdateKeys\",\"error\":\"")
                + keyFailure + "\"}");
        }

        ScopedFd ownedBaseFd(::dup(baseFileDescriptor));
        ScopedFd ownedUpdateFd(::dup(updateFileDescriptor));
        if (ownedBaseFd.get() < 0 || ownedUpdateFd.get() < 0) {
            return makeJsonString(env, createFailureJson(-2, "mountXciBktrUpdateDescriptor"));
        }

        const std::int32_t status = peanuts_title_session_mount_bktr_update_from_xci_owned_fds(
            static_cast<std::uint64_t>(sessionHandle),
            ownedBaseFd.release(),
            ownedUpdateFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            static_cast<std::uint32_t>(programIdOffset));
        if (status != 0) {
            return makeJsonString(env, createFailureJson(status, "mountAuthenticatedXciBktrUpdate"));
        }
        return makeJsonString(env,
            R"({"ok":true,"stage":"authenticatedBktrUpdateMount","status":0})");
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"mountAuthenticatedXciBktrUpdate","error":"nativeException"})");
    }
}



extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_attachAuthenticatedTitleLayeredFsModFromDirectory(
    JNIEnv* env, jobject, jlong sessionHandle, jstring directoryPath) {
    if (sessionHandle <= 0 || directoryPath == nullptr) {
        return makeJsonString(env, createFailureJson(-1, "attachLayeredFsModArguments"));
    }
    const char* path = env->GetStringUTFChars(directoryPath, nullptr);
    if (path == nullptr) {
        return makeJsonString(env, createFailureJson(-1, "attachLayeredFsModPath"));
    }
    const std::size_t pathLength = std::strlen(path);
    if (pathLength == 0 || pathLength > 4096) {
        env->ReleaseStringUTFChars(directoryPath, path);
        return makeJsonString(env, createFailureJson(-1, "attachLayeredFsModPathLength"));
    }
    const std::int32_t status = peanuts_title_session_attach_layeredfs_mod_directory(
        static_cast<std::uint64_t>(sessionHandle),
        reinterpret_cast<const std::uint8_t*>(path), pathLength);
    env->ReleaseStringUTFChars(directoryPath, path);
    if (status != 0) {
        return makeJsonString(env, createFailureJson(status, "attachLayeredFsMod"));
    }
    return makeJsonString(env,
        R"({"ok":true,"stage":"layeredFsModAttached","status":0})");
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_attachAuthenticatedTitleDlcFromPfs0(
    JNIEnv* env, jobject, jlong sessionHandle, jint dlcFileDescriptor,
    jbyteArray prodKeysArray, jbyteArray titleKeysArray) {
    try {
        if (sessionHandle <= 0 || dlcFileDescriptor < 0) {
            return makeJsonString(env, createFailureJson(-1, "attachDlcArguments"));
        }
        ZeroizingByteVector prodKeys;
        ZeroizingByteVector titleKeys;
        const char* keyFailure = "invalidKeys";
        if (!copyJavaBytes(env, prodKeysArray, prodKeys, true, &keyFailure) ||
            !copyJavaBytes(env, titleKeysArray, titleKeys, false, &keyFailure)) {
            return makeJsonString(env,
                std::string("{\"ok\":false,\"stage\":\"attachDlcKeys\",\"error\":\"")
                + keyFailure + "\"}");
        }
        ScopedFd ownedDlcFd(::dup(dlcFileDescriptor));
        if (ownedDlcFd.get() < 0) {
            return makeJsonString(env, createFailureJson(-2, "attachDlcDescriptor"));
        }
        const std::int32_t status = peanuts_title_session_attach_dlc_from_pfs0_owned_fd(
            static_cast<std::uint64_t>(sessionHandle),
            ownedDlcFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size());
        if (status != 0) {
            return makeJsonString(env, createFailureJson(status, "attachAuthenticatedDlc"));
        }
        return makeJsonString(env,
            R"({"ok":true,"stage":"authenticatedDlcAttached","status":0})");
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"attachAuthenticatedDlc","error":"nativeException"})");
    }
}


extern "C" JNIEXPORT jboolean JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_setCurrentThreadCpuAffinity(
    JNIEnv*, jobject, jlong cpuMask) {
    const auto mask = static_cast<std::uint64_t>(cpuMask);
    if (mask == 0) return JNI_FALSE;
    cpu_set_t set;
    CPU_ZERO(&set);
    for (int cpu = 0; cpu < 64 && cpu < CPU_SETSIZE; ++cpu) {
        if ((mask & (std::uint64_t{1} << cpu)) != 0) CPU_SET(cpu, &set);
    }
    return ::sched_setaffinity(0, sizeof(set), &set) == 0 ? JNI_TRUE : JNI_FALSE;
}
