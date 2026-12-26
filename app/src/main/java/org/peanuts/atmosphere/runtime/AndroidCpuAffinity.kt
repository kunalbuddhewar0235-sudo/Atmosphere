package org.peanuts.atmosphere.runtime

import org.peanuts.atmosphere.graphics.NativeVulkanProbe
import java.io.File

/**
 * Best-effort Android big.LITTLE affinity. Derive clusters from the kernel's
 * cpu_capacity values and intersect with the app cpuset. If topology is hidden
 * or sched_setaffinity is rejected, Android keeps normal scheduler ownership.
 */
object AndroidCpuAffinity {
    private data class Masks(val efficiency: Long, val performance: Long)

    private val masks: Masks? by lazy(LazyThreadSafetyMode.SYNCHRONIZED) {
        runCatching { detectMasks() }.getOrNull()
    }

    private fun parseCpuList(value: String): Set<Int> = buildSet {
        value.trim().split(',').forEach { segment ->
            val parts = segment.trim().split('-', limit = 2)
            val start = parts.firstOrNull()?.toIntOrNull() ?: return@forEach
            val end = parts.getOrNull(1)?.toIntOrNull() ?: start
            if (start < 0 || end < start || end > 255) return@forEach
            (start..end).forEach(::add)
        }
    }

    private fun detectMasks(): Masks? {
        val online = parseCpuList(File("/sys/devices/system/cpu/online").readText())
        val status = File("/proc/self/status").readLines()
        val allowedLine = status.firstOrNull { it.startsWith("Cpus_allowed_list:") }
            ?.substringAfter(':')?.trim()
        val allowed = allowedLine?.let(::parseCpuList) ?: online
        val eligible = online.intersect(allowed).filter { it < 64 }
        if (eligible.size < 2) return null

        val capacities = eligible.map { cpu ->
            val value = File("/sys/devices/system/cpu/cpu$cpu/cpu_capacity")
                .readText().trim().toIntOrNull() ?: return null
            cpu to value
        }
        val sorted = capacities.map { it.second }.sorted()
        val median = sorted[sorted.size / 2]
        var efficiency = 0L
        var performance = 0L
        capacities.forEach { (cpu, capacity) ->
            if (capacity < median) efficiency = efficiency or (1L shl cpu)
            else performance = performance or (1L shl cpu)
        }
        if (efficiency == 0L || performance == 0L) return null
        return Masks(efficiency, performance)
    }

    fun bindEfficiencyThread(): Boolean {
        val mask = masks?.efficiency ?: return false
        return runCatching {
            NativeVulkanProbe.isLoaded && NativeVulkanProbe.setCurrentThreadCpuAffinity(mask)
        }.getOrDefault(false)
    }
}
