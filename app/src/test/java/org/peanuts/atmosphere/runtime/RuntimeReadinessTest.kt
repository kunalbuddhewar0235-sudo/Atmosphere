package org.peanuts.atmosphere.runtime

import org.junit.Assert.assertFalse
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class RuntimeReadinessTest {
    @Test
    fun capabilitiesAreNotClaimedBeforeImplementation() {
        val readiness = RuntimeReadiness()
        RuntimeCapability.values().forEach { capability ->
            assertEquals(RuntimeStatus.NOT_IMPLEMENTED, readiness.status(capability))
        }
    }

    @Test
    fun explicitlyImplementedCapabilityIsReported() {
        val readiness = RuntimeReadiness(
            passedOnDevice = setOf(RuntimeCapability.VULKAN_HOST_RENDERING),
            ciTestedOnly = setOf(RuntimeCapability.TEGRA_ADDRESS_SPACE_MODEL)
        )
        assertEquals(RuntimeStatus.PASS, readiness.status(RuntimeCapability.VULKAN_HOST_RENDERING))
        assertEquals(RuntimeStatus.CI_TESTED_ONLY, readiness.status(RuntimeCapability.TEGRA_ADDRESS_SPACE_MODEL))
        assertEquals(RuntimeStatus.NOT_IMPLEMENTED, readiness.status(RuntimeCapability.TEGRA_GPU_TRANSLATION))
    }
}
