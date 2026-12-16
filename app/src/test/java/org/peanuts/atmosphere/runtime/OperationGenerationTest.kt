package org.peanuts.atmosphere.runtime

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class OperationGenerationTest {
    @Test
    fun advancingInvalidatesPreviousDocumentWorkers() {
        val generation = OperationGeneration()
        val firstWorker = generation.snapshot()
        assertTrue(generation.isCurrent(firstWorker))
        val selectedDocument = generation.advance()
        assertFalse(generation.isCurrent(firstWorker))
        assertTrue(generation.isCurrent(selectedDocument))
        val secondInspection = generation.advance()
        assertFalse(generation.isCurrent(selectedDocument))
        assertTrue(generation.isCurrent(secondInspection))
    }

    @Test
    fun concurrentAdvancesNeverLoseInvalidations() {
        val generation = OperationGeneration()
        val staleSnapshot = generation.snapshot()
        val workerCount = 8
        val advancesPerWorker = 1000
        val workers = List(workerCount) {
            Thread { repeat(advancesPerWorker) { generation.advance() } }
        }
        workers.forEach { it.start() }
        workers.forEach { it.join() }
        assertEquals((workerCount * advancesPerWorker).toLong(), generation.snapshot())
        assertFalse(generation.isCurrent(staleSnapshot))
    }
}
