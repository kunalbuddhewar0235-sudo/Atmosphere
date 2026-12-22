#include "peanuts_rust_core_ffi.h"

#include <jni.h>
#include <unistd.h>

#include <cstdint>
#include <iomanip>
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

std::string createFailureJson(
    std::int32_t status,
    const char* stage = "authenticatedTitleSessionCreate") {
    std::ostringstream json;
    json << "{\"ok\":false,\"stage\":\"" << stage << "\""
         << ",\"status\":" << status
         << ",\"error\":\"" << titleSessionErrorName(status) << "\"}";
    return json.str();
}

std::string stepReportJson(
    std::int32_t status,
    const PeanutsTitleSessionStepReport& report,
    const char* stage) {
    std::ostringstream json;
    json << "{\"ok\":" << (status == 0 ? "true" : "false")
         << ",\"stage\":\"" << stage << "\""
         << ",\"status\":" << status
         << ",\"error\":\"" << titleSessionErrorName(status) << "\""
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

} // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_createAuthenticatedTitleSessionFromPfs0(
    JNIEnv* env, jobject, jint fileDescriptor, jbyteArray prodKeysArray,
    jbyteArray titleKeysArray, jlong guestMemoryBudgetBytes) {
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

        PeanutsTitleSessionCreateReport report{};
        const std::uint64_t memoryBudget =
            guestMemoryBudgetBytes > 0
                ? static_cast<std::uint64_t>(guestMemoryBudgetBytes)
                : 0;
        const std::int32_t status = peanuts_title_session_create_from_pfs0_owned_fd(
            ownedFd.release(),
            prodKeys.bytes.data(), prodKeys.bytes.size(),
            titleKeys.bytes.empty() ? nullptr : titleKeys.bytes.data(),
            titleKeys.bytes.size(),
            memoryBudget,
            &report);

        createdHandle = report.session_handle;
        if (status != 0 || report.abi_version != 1 || report.status != 0 ||
            report.session_handle == 0) {
            if (createdHandle != 0) {
                (void)peanuts_title_session_stop_and_release(createdHandle);
                createdHandle = 0;
            }
            return makeJsonString(env, createFailureJson(status != 0 ? status : -11));
        }

        std::ostringstream json;
        json << "{\"ok\":true,\"stage\":\"authenticatedTitleSessionCreate\""
             << ",\"status\":0,\"sessionHandle\":\"" << report.session_handle << "\""
             << ",\"programId\":\"" << std::hex << std::setw(16) << std::setfill('0')
             << report.program_id << "\""
             << ",\"entryPoint\":\"0x" << std::hex << report.entry_point << "\""
             << ",\"guestMemoryBudgetBytes\":" << std::dec
             << report.guest_memory_budget_bytes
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
