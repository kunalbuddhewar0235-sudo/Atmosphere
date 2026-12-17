package org.peanuts.atmosphere.runtime

import org.junit.Assert.assertEquals
import org.junit.Test

class PerformanceGovernorTest {
    private fun input(budget: Double? = 16.667, frame: Double? = 16.0, cpu: Double? = 2.0,
        gpu: Double? = 5.0, thermal: Int = 0, available: Double = 0.5,
        drs: Boolean = true, lowMemory: Boolean = false) =
        PerformanceGovernor.Input(budget, frame, cpu, gpu, thermal, available, drs, lowMemory)

    @Test fun holdsWhenP95MeetsGuestBudget() {
        assertEquals(PerformanceGovernor.Action.HOLD, PerformanceGovernor.evaluate(input()).action)
    }
    @Test fun neverTreatsDisplayRefreshAsGuestCadence() {
        assertEquals(PerformanceGovernor.Action.INSUFFICIENT_GUEST_TIMING,
            PerformanceGovernor.evaluate(input(budget = null, frame = 8.0)).action)
    }
    @Test fun gpuBoundWorkMayRecommendDrsOnlyWhenGuestAllowsIt() {
        assertEquals(PerformanceGovernor.Action.REDUCE_RENDER_SCALE,
            PerformanceGovernor.evaluate(input(frame = 20.0, cpu = 2.0, gpu = 8.0, drs = true)).action)
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK,
            PerformanceGovernor.evaluate(input(frame = 20.0, cpu = 2.0, gpu = 8.0, drs = false)).action)
    }
    @Test fun cpuBoundWorkDoesNotRecommendResolutionReduction() {
        assertEquals(PerformanceGovernor.Action.REDUCE_CPU_SIDE_WORK,
            PerformanceGovernor.evaluate(input(frame = 20.0, cpu = 8.0, gpu = 2.0)).action)
    }
    @Test fun severeThermalStatusTakesPriority() {
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK,
            PerformanceGovernor.evaluate(input(thermal = 3, available = 0.8)).action)
    }
    @Test fun explicitAndroidLowMemorySignalTakesPriorityOverHealthyFraction() {
        val recommendation = PerformanceGovernor.evaluate(input(available = 0.45, lowMemory = true))
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK, recommendation.action)
        org.junit.Assert.assertTrue(recommendation.reason.contains("ActivityManager"))
    }
    @Test fun negativeCpuSampleCannotTriggerGpuBoundScaleReduction() {
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK,
            PerformanceGovernor.evaluate(input(frame = 20.0, cpu = -1.0, gpu = 8.0)).action)
    }
    @Test fun negativeGpuSampleCannotTriggerCpuBoundWorkReduction() {
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK,
            PerformanceGovernor.evaluate(input(frame = 20.0, cpu = 8.0, gpu = -1.0)).action)
    }
    @Test fun zeroFrameIntervalIsNotTreatedAsHealthyCadence() {
        assertEquals(PerformanceGovernor.Action.INSUFFICIENT_GUEST_TIMING,
            PerformanceGovernor.evaluate(input(frame = 0.0)).action)
    }
    @Test fun invalidThermalStatusesAreRejected() {
        assertEquals(PerformanceGovernor.Action.INSUFFICIENT_GUEST_TIMING,
            PerformanceGovernor.evaluate(input(thermal = -1)).action)
        assertEquals(PerformanceGovernor.Action.INSUFFICIENT_GUEST_TIMING,
            PerformanceGovernor.evaluate(input(thermal = 7)).action)
    }
    @Test fun nonPositiveComponentTimingsCannotSelectABottleneck() {
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK,
            PerformanceGovernor.evaluate(input(frame = 20.0, cpu = -1.0, gpu = 8.0)).action)
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK,
            PerformanceGovernor.evaluate(input(frame = 20.0, cpu = 8.0, gpu = 0.0)).action)
    }
    @Test fun lowAvailableMemoryTakesPriority() {
        assertEquals(PerformanceGovernor.Action.REDUCE_NONESSENTIAL_WORK,
            PerformanceGovernor.evaluate(input(available = 0.05)).action)
    }
}
