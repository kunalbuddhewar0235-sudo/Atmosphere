package org.peanuts.atmosphere.runtime

/**
 * Contracts only: these interfaces deliberately have no fake emulator implementation.
 * Horizon OS compatibility must be implemented and validated subsystem by subsystem.
 */
enum class CpuExecutionMode { INTERPRETER, DYNAMIC_RECOMPILER, NATIVE_CODE_EXECUTION }

enum class RuntimeCapability {
    VULKAN_HOST_RENDERING,
    VULKAN_RESOURCE_PIPELINE,
    MAXWELL_DECODER_DIAGNOSTICS,
    TEGRA_ADDRESS_SPACE_MODEL,
    GPU_BUFFER_RANGE_VALIDATION,
    MAXWELL_DRAW_STATE_VALIDATION,
    VULKAN_DRAW_DESCRIPTION_PREPARATION,
    ARM64_GUEST_EXECUTION,
    HORIZON_KERNEL_SERVICES,
    HORIZON_IPC,
    TEGRA_GPU_TRANSLATION,
    MAXWELL_GPU_COMMAND_EXECUTION,
    GAME_CONTENT_LOADING,
    AUDIO_OUTPUT,
    CONTROLLER_INPUT
}

enum class RuntimeStatus { PASS, CI_TESTED_ONLY, PARTIAL, NOT_IMPLEMENTED }

data class RuntimeReadiness(
    val passedOnDevice: Set<RuntimeCapability> = emptySet(),
    val ciTestedOnly: Set<RuntimeCapability> = emptySet(),
    val syntheticOnDevice: Set<RuntimeCapability> = emptySet(),
    val partial: Set<RuntimeCapability> = emptySet()
) {
    fun status(capability: RuntimeCapability): RuntimeStatus = when {
        capability in passedOnDevice -> RuntimeStatus.PASS
        capability in ciTestedOnly -> RuntimeStatus.CI_TESTED_ONLY
        capability in partial -> RuntimeStatus.PARTIAL
        else -> RuntimeStatus.NOT_IMPLEMENTED
    }

    fun statusLabel(capability: RuntimeCapability): String = if (capability in syntheticOnDevice) {
        "CI-TESTED + PASS · bounded synthetic device fixture"
    } else when (status(capability)) {
        RuntimeStatus.PASS -> "PASS · device diagnostic"
        RuntimeStatus.CI_TESTED_ONLY -> "implemented · host CI tests only"
        RuntimeStatus.PARTIAL -> "PARTIAL · limited diagnostic/model"
        RuntimeStatus.NOT_IMPLEMENTED -> "not implemented"
    }
}


data class GuestLaunchRequest(
    val displayName: String,
    val contentUri: String,
    val cpuMode: CpuExecutionMode = CpuExecutionMode.DYNAMIC_RECOMPILER
)

interface GuestCpuBackend {
    val mode: CpuExecutionMode
    fun initialize(): BackendResult
    fun execute(entryPoint: Long): BackendResult
    fun close()
}

interface GuestGpuBackend {
    fun initialize(): BackendResult
    fun submit(commands: ByteArray): BackendResult
    fun close()
}

interface HorizonService {
    val serviceName: String
    fun handleRequest(request: ByteArray): BackendResult
}

interface GuestContentProvider {
    fun open(contentUri: String): BackendResult
}

sealed class BackendResult {
    data object Success : BackendResult()
    data class Unsupported(val reason: String) : BackendResult()
    data class Failure(val reason: String) : BackendResult()
}
