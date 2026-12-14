package org.peanuts.atmosphere.runtime

/**
 * Conservative host-RAM guidance for future guest-memory allocations.
 * This is a recommendation, not a reservation or allocator enforcement.
 */
object GuestMemoryBudgetPolicy {
    const val MEBIBYTE: Long = 1024L * 1024L
    const val GIBIBYTE: Long = 1024L * 1024L * 1024L
    const val MAX_GUEST_MEMORY_BYTES: Long = 4L * GIBIBYTE
    const val MIN_HOST_RESERVE_BYTES: Long = 512L * MEBIBYTE

    fun recommendBytes(
        availableBytes: Long,
        lowMemoryThresholdBytes: Long,
        lowRamDevice: Boolean
    ): Long {
        val available = availableBytes.coerceAtLeast(0L)
        val threshold = lowMemoryThresholdBytes.coerceAtLeast(0L)
        val reserve = maxOf(MIN_HOST_RESERVE_BYTES, threshold)
        val headroom = (available - reserve).coerceAtLeast(0L)
        val divisor = if (lowRamDevice) 4L else 2L
        return minOf(MAX_GUEST_MEMORY_BYTES, headroom / divisor)
    }
}
