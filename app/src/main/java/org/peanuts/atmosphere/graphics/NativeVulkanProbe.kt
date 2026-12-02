package org.peanuts.atmosphere.graphics

import android.view.Surface

object NativeVulkanProbe {
    val isLoaded: Boolean = try { System.loadLibrary("peanuts_vulkan"); true } catch (_: UnsatisfiedLinkError) { false }
    external fun query(): String
    external fun renderTriangle(): String
    external fun renderSurface(surface: Surface, width: Int, height: Int, frames: Int): String
    fun run(): String = if (isLoaded) try { query() } catch (_: Exception) { "{\"ok\":false,\"stage\":\"JNI\"}" } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
    fun render(): String = if (isLoaded) try { renderTriangle() } catch (_: Exception) { "{\"ok\":false,\"stage\":\"renderJNI\"}" } else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
    fun present(surface: Surface, width: Int, height: Int, frames: Int): String =
        if (isLoaded) try { renderSurface(surface, width, height, frames) }
        catch (_: Exception) { "{\"ok\":false,\"stage\":\"surfaceJNI\"}" }
        else "{\"ok\":false,\"stage\":\"nativeLibrary\"}"
}
