package org.peanuts.atmosphere.graphics

object NativeVulkanProbe {
    val isLoaded: Boolean = try {
        System.loadLibrary("peanuts_vulkan")
        true
    } catch (_: UnsatisfiedLinkError) { false }

    external fun query(): String

    fun run(): String = if (isLoaded) {
        try { query() } catch (_: Exception) {
            "{\"ok\":false,\"stage\":\"JNI\",\"error\":\"Native Vulkan query threw an exception\"}"
        }
    } else {
        "{\"ok\":false,\"stage\":\"nativeLibrary\",\"error\":\"Vulkan diagnostics library is unavailable\"}"
    }
}
