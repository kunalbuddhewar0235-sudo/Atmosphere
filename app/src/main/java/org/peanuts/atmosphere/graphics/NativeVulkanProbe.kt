package org.peanuts.atmosphere.graphics

object NativeVulkanProbe {
    val isLoaded: Boolean = try { System.loadLibrary("peanuts_vulkan"); true } catch (_: UnsatisfiedLinkError) { false }
    external fun query(): String
    external fun renderTriangle(): String
    fun run(): String = if (isLoaded) try { query() } catch (_: Exception) { "{\"ok\":false,\"stage\":\"JNI\"}" } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
    fun render(): String = if (isLoaded) try { renderTriangle() } catch (_: Exception) { "{\"ok\":false,\"stage\":\"renderJNI\"}" } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
}
