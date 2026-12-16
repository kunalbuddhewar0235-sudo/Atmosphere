package org.peanuts.atmosphere.runtime

import java.util.concurrent.atomic.AtomicLong

/** Monotonic token used to discard stale asynchronous document-operation results. */
internal class OperationGeneration {
    private val value = AtomicLong(0L)
    fun snapshot(): Long = value.get()
    fun advance(): Long = value.incrementAndGet()
    fun isCurrent(snapshot: Long): Boolean = value.get() == snapshot
}
