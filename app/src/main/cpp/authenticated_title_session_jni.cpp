#include "peanuts_rust_core_ffi.h"

#include <jni.h>
#include <android/native_window_jni.h>
#include <unistd.h>

#include <cstdint>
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

const char* titleSessionErrorName(std::int32_t status);

class ScopedNativeWindow {
public:
    explicit ScopedNativeWindow(ANativeWindow* window) noexcept : window_(window) {}
    ~ScopedNativeWindow() { if (window_ != nullptr) ANativeWindow_release(window_); }
    ScopedNativeWindow(const ScopedNativeWindow&) = delete;
    ScopedNativeWindow& operator=(const ScopedNativeWindow&) = delete;
    ANativeWindow* get() const noexcept { return window_; }
private:
    ANativeWindow* window_;
};

const char* titleVulkanPresentationName(std::uint32_t presentation) {
    switch (presentation) {
    case 0: return "presented";
    case 1: return "suboptimal";
    case 2: return "outOfDate";
    case 3: return "failed";
    case 4: return "noPendingWork";
    default: return "unknown";
    }
}

std::string titleVulkanReportJson(
    const char* stage,
    std::int32_t status,
    const PeanutsTitleVulkanReport& report) {
    std::ostringstream json;
    json << "{\"ok\":"
         << (status == 0 && report.vk_result == 0 &&
             report.resource_tracking_error == 0 ? "true" : "false")
         << ",\"stage\":\"" << stage << "\""
         << ",\"status\":" << status
         << ",\"error\":\"" << titleSessionErrorName(status) << "\""
         << ",\"presentation\":\"" << titleVulkanPresentationName(report.presentation) << "\""
         << ",\"queueSubmitted\":" << (report.queue_submitted ? "true" : "false")
         << ",\"vkResult\":" << report.vk_result
         << ",\"resourceTrackingError\":" << report.resource_tracking_error
         << ",\"width\":" << report.width
         << ",\"height\":" << report.height
         << ",\"imageCount\":" << report.image_count << '}';
    return json.str();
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
    case -14: return "titleVulkanRendererFailed";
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
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_createAuthenticatedTitleVulkanRenderer(
    JNIEnv* env, jobject, jlong sessionHandle, jobject surface, jint width, jint height) {
    try {
        if (sessionHandle <= 0 || surface == nullptr || width <= 0 || height <= 0) {
            return makeJsonString(env, createFailureJson(-1, "titleVulkanRendererCreate"));
        }
        ScopedNativeWindow window(ANativeWindow_fromSurface(env, surface));
        if (window.get() == nullptr) {
            if (env->ExceptionCheck()) env->ExceptionClear();
            return makeJsonString(env,
                R"({"ok":false,"stage":"titleVulkanRendererCreate","error":"nativeWindowUnavailable"})");
        }
        PeanutsTitleVulkanReport report{};
        const std::int32_t status = peanuts_title_session_vulkan_renderer_create(
            static_cast<std::uint64_t>(sessionHandle),
            static_cast<void*>(window.get()),
            static_cast<std::uint32_t>(width),
            static_cast<std::uint32_t>(height),
            &report);
        return makeJsonString(env, titleVulkanReportJson(
            "titleVulkanRendererCreate", status, report));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"titleVulkanRendererCreate","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_resizeAuthenticatedTitleVulkanRenderer(
    JNIEnv* env, jobject, jlong sessionHandle, jint width, jint height) {
    try {
        if (sessionHandle <= 0 || width <= 0 || height <= 0) {
            return makeJsonString(env, createFailureJson(-1, "titleVulkanRendererResize"));
        }
        PeanutsTitleVulkanReport report{};
        const std::int32_t status = peanuts_title_session_vulkan_renderer_resize(
            static_cast<std::uint64_t>(sessionHandle),
            static_cast<std::uint32_t>(width),
            static_cast<std::uint32_t>(height),
            &report);
        return makeJsonString(env, titleVulkanReportJson(
            "titleVulkanRendererResize", status, report));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"titleVulkanRendererResize","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_presentAuthenticatedTitleVulkanFrame(
    JNIEnv* env, jobject, jlong sessionHandle) {
    try {
        if (sessionHandle <= 0) {
            return makeJsonString(env, createFailureJson(-1, "titleVulkanRendererPresent"));
        }
        PeanutsTitleVulkanReport report{};
        const std::int32_t status = peanuts_title_session_vulkan_renderer_present(
            static_cast<std::uint64_t>(sessionHandle), &report);
        return makeJsonString(env, titleVulkanReportJson(
            "titleVulkanRendererPresent", status, report));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"titleVulkanRendererPresent","error":"nativeException"})");
    }
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_destroyAuthenticatedTitleVulkanRenderer(
    JNIEnv* env, jobject, jlong sessionHandle) {
    try {
        if (sessionHandle <= 0) {
            return makeJsonString(env, createFailureJson(-1, "titleVulkanRendererDestroy"));
        }
        PeanutsTitleVulkanReport report{};
        report.abi_version = 1;
        const std::int32_t status = peanuts_title_session_vulkan_renderer_destroy(
            static_cast<std::uint64_t>(sessionHandle));
        report.status = status;
        return makeJsonString(env, titleVulkanReportJson(
            "titleVulkanRendererDestroy", status, report));
    } catch (...) {
        return makeJsonString(env,
            R"({"ok":false,"stage":"titleVulkanRendererDestroy","error":"nativeException"})");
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
    if (sessionHandle <= 0 || (deviceKind != 0 && deviceKind != 1)) {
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
