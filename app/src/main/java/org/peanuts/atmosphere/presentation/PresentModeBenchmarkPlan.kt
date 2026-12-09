package org.peanuts.atmosphere.presentation

/**
 * Deterministic two-round A/B comparison with reversed order in round two.
 * Numeric mode values match NativeVulkanProbe: 0 = FIFO, 1 = MAILBOX.
 */
internal data class PresentModeBenchmarkConfig(
    val round: Int,
    val positionInRound: Int,
    val presentMode: Int,
    val presentModeName: String
)

internal object PresentModeBenchmarkPlan {
    fun counterbalanced(): List<PresentModeBenchmarkConfig> = listOf(
        PresentModeBenchmarkConfig(1, 1, 0, "FIFO"),
        PresentModeBenchmarkConfig(1, 2, 1, "MAILBOX"),
        PresentModeBenchmarkConfig(2, 1, 1, "MAILBOX"),
        PresentModeBenchmarkConfig(2, 2, 0, "FIFO")
    )
}
