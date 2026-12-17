package org.peanuts.atmosphere.runtime

/** Advisory policy only; it never changes guest resolution, cadence, or clocks. */
object PerformanceGovernor {
    enum class Action { HOLD, REDUCE_RENDER_SCALE, REDUCE_CPU_SIDE_WORK, REDUCE_NONESSENTIAL_WORK, INSUFFICIENT_GUEST_TIMING }
    data class Input(
        val guestFrameBudgetMs: Double?,
        val frameIntervalP95Ms: Double?,
        val cpuSubmitP95Ms: Double?,
        val gpuExecutionP95Ms: Double?,
        val thermalStatus: Int,
        val availableMemoryFraction: Double,
        val dynamicResolutionSupported: Boolean,
        val lowMemory: Boolean = false
    )
    data class Recommendation(val action: Action, val reason: String)

    fun evaluate(input: Input): Recommendation {
        // Android ThermalStatus is defined from NONE (0) through SHUTDOWN (6).
        // Reject out-of-range samples rather than treating arbitrary values as heat.
        if (input.thermalStatus !in 0..6)
            return Recommendation(Action.INSUFFICIENT_GUEST_TIMING, "Android thermal status sample is invalid")
        if (input.thermalStatus >= 3)
            return Recommendation(Action.REDUCE_NONESSENTIAL_WORK, "Android thermal status is severe or higher")
        if (input.lowMemory)
            return Recommendation(Action.REDUCE_NONESSENTIAL_WORK, "Android ActivityManager reports low memory")
        if (!input.availableMemoryFraction.isFinite() || input.availableMemoryFraction !in 0.0..1.0)
            return Recommendation(Action.INSUFFICIENT_GUEST_TIMING, "Memory pressure sample is invalid")
        if (input.availableMemoryFraction < 0.10)
            return Recommendation(Action.REDUCE_NONESSENTIAL_WORK, "Available system memory is below 10 percent")
        val budget = input.guestFrameBudgetMs
        val frame = input.frameIntervalP95Ms
        // A zero frame interval means there is no usable cadence sample.
        if (budget == null || !budget.isFinite() || budget <= 0.0 ||
            frame == null || !frame.isFinite() || frame <= 0.0)
            return Recommendation(Action.INSUFFICIENT_GUEST_TIMING, "Guest frame cadence has not been measured")
        if (frame <= budget * 1.05)
            return Recommendation(Action.HOLD, "Measured P95 frame interval is within 5 percent of guest budget")
        val cpu = input.cpuSubmitP95Ms
        val gpu = input.gpuExecutionP95Ms
        // Invalid component timings must not be used to infer a bottleneck.
        // In particular, negative values can make the other side look artificially dominant.
        if (cpu != null && gpu != null && cpu.isFinite() && gpu.isFinite() &&
            cpu > 0.0 && gpu > 0.0) {
            if (gpu > cpu * 1.15 && input.dynamicResolutionSupported)
                return Recommendation(Action.REDUCE_RENDER_SCALE, "GPU execution dominates CPU submission and guest DRS is supported")
            if (cpu > gpu * 1.15)
                return Recommendation(Action.REDUCE_CPU_SIDE_WORK, "CPU submission dominates GPU execution")
        }
        return Recommendation(Action.REDUCE_NONESSENTIAL_WORK, "Frame budget is missed but the bottleneck is not isolated")
    }
}
