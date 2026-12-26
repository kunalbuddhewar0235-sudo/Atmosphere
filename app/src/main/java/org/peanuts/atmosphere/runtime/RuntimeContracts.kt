package org.peanuts.atmosphere.runtime

/**
 * Runtime readiness model used by the diagnostic UI. Backend interfaces that
 * had no implementation or call sites were removed during Stage 1 cleanup.
 */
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
