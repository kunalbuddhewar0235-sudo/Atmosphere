package org.peanuts.atmosphere.runtime

import org.junit.Assert.assertEquals
import org.junit.Test

class GuestMemoryBudgetPolicyTest {
    @Test
    fun preservesHostReserveAndUsesHalfOfRemainingHeadroom() {
        val budget = GuestMemoryBudgetPolicy.recommendBytes(
            5L * GuestMemoryBudgetPolicy.GIBIBYTE,
            512L * GuestMemoryBudgetPolicy.MEBIBYTE, false
        )
        assertEquals(2304L * GuestMemoryBudgetPolicy.MEBIBYTE, budget)
    }

    @Test
    fun usesMoreConservativeFractionOnLowRamDevices() {
        val budget = GuestMemoryBudgetPolicy.recommendBytes(
            5L * GuestMemoryBudgetPolicy.GIBIBYTE,
            512L * GuestMemoryBudgetPolicy.MEBIBYTE, true
        )
        assertEquals(1152L * GuestMemoryBudgetPolicy.MEBIBYTE, budget)
    }

    @Test
    fun returnsZeroWhenAvailableRamDoesNotCoverReserve() {
        assertEquals(0L, GuestMemoryBudgetPolicy.recommendBytes(
            512L * GuestMemoryBudgetPolicy.MEBIBYTE,
            768L * GuestMemoryBudgetPolicy.MEBIBYTE, false
        ))
    }

    @Test
    fun neverExceedsProjectCeiling() {
        assertEquals(GuestMemoryBudgetPolicy.MAX_GUEST_MEMORY_BYTES,
            GuestMemoryBudgetPolicy.recommendBytes(
                20L * GuestMemoryBudgetPolicy.GIBIBYTE,
                512L * GuestMemoryBudgetPolicy.MEBIBYTE, false
            ))
    }

    @Test
    fun clampsNegativeInputs() {
        assertEquals(0L, GuestMemoryBudgetPolicy.recommendBytes(-1L, -1L, false))
    }
}
