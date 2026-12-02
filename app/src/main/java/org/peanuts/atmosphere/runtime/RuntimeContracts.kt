package org.peanuts.atmosphere.runtime

/**
 * Contracts only: these interfaces deliberately have no fake emulator implementation.
 * Horizon OS compatibility must be implemented and validated subsystem by subsystem.
 */
enum class CpuExecutionMode { INTERPRETER, DYNAMIC_RECOMPILER, NATIVE_CODE_EXECUTION }

enum class RuntimeCapability {
    ARM64_GUEST_EXECUTION,
    HORIZON_KERNEL_SERVICES,
    HORIZON_IPC,
    TEGRA_GPU_TRANSLATION,
    VULKAN_RENDERING,
    GAME_CONTENT_LOADING,
    AUDIO_OUTPUT,
    CONTROLLER_INPUT
}

data class RuntimeReadiness(
    val implemented: Set<RuntimeCapability> = emptySet(),
    val experimental: Set<RuntimeCapability> = emptySet()
) {
    fun isImplemented(capability: RuntimeCapability): Boolean =
        capability in implemented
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
