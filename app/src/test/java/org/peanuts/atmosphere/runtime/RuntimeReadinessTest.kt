package org.peanuts.atmosphere.runtime

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RuntimeReadinessTest {
    @Test
    fun capabilitiesAreNotClaimedBeforeImplementation() {
        val readiness = RuntimeReadiness()
        RuntimeCapability.values().forEach { capability ->
            assertFalse(readiness.isImplemented(capability))
        }
    }

    @Test
    fun explicitlyImplementedCapabilityIsReported() {
        val readiness = RuntimeReadiness(
            implemented = setOf(RuntimeCapability.VULKAN_RENDERING)
        )
        assertTrue(readiness.isImplemented(RuntimeCapability.VULKAN_RENDERING))
        assertFalse(readiness.isImplemented(RuntimeCapability.TEGRA_GPU_TRANSLATION))
    }
}
