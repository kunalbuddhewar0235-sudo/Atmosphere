package org.peanuts.atmosphere.presentation

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PresentModeBenchmarkPlanTest {
    @Test
    fun counterbalancesOrderAcrossTwoRounds() {
        val plan = PresentModeBenchmarkPlan.counterbalanced()

        assertEquals(4, plan.size)
        assertEquals(listOf("FIFO", "MAILBOX", "MAILBOX", "FIFO"), plan.map { it.presentModeName })
        assertEquals(listOf(0, 1, 1, 0), plan.map { it.presentMode })
        assertEquals(listOf(1, 1, 2, 2), plan.map { it.round })
        assertEquals(listOf(1, 2, 1, 2), plan.map { it.positionInRound })
    }

    @Test
    fun eachModeAppearsTwiceAndOccupiesEachRoundPositionOnce() {
        val plan = PresentModeBenchmarkPlan.counterbalanced()
        val fifo = plan.filter { it.presentModeName == "FIFO" }
        val mailbox = plan.filter { it.presentModeName == "MAILBOX" }

        assertEquals(2, fifo.size)
        assertEquals(2, mailbox.size)
        assertEquals(setOf(1, 2), fifo.map { it.positionInRound }.toSet())
        assertEquals(setOf(1, 2), mailbox.map { it.positionInRound }.toSet())
        assertTrue(plan.all { it.round in 1..2 && it.positionInRound in 1..2 })
    }
}
