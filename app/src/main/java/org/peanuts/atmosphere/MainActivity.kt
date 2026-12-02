package org.peanuts.atmosphere

import android.app.Activity
import android.os.Bundle
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.peanuts.atmosphere.runtime.AndroidHostProfile
import org.peanuts.atmosphere.runtime.RuntimeCapability
import org.peanuts.atmosphere.runtime.RuntimeReadiness

class MainActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val density = resources.displayMetrics.density
        fun dp(value: Int) = (value * density).toInt()
        fun label(value: String, size: Float, bold: Boolean = false) = TextView(this).apply {
            text = value
            textSize = size
            setTextColor(0xFFECEFF4.toInt())
            if (bold) setTypeface(typeface, Typeface.BOLD)
            setPadding(dp(4), dp(7), dp(4), dp(7))
        }

        val host = AndroidHostProfile.collect(this)
        val vulkanFeature = packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_LEVEL)
        val vulkanVersion = packageManager.getSystemAvailableFeatures()
            .firstOrNull { it.name == PackageManager.FEATURE_VULKAN_HARDWARE_VERSION }
            ?.version ?: 0
        val readiness = RuntimeReadiness()

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(20), dp(24), dp(20))
            setBackgroundColor(0xFF101318.toInt())
        }
        root.addView(label("PEANUTS ATMOSPHERE", 25f, true))
        root.addView(label("Android compatibility runtime · 0.2.0 foundation", 14f))
        root.addView(label("HOST DEVICE", 18f, true))
        root.addView(label("Manufacturer / model: ${host.manufacturer} / ${host.model}", 14f))
        root.addView(label("Android: ${host.androidRelease} (API ${host.apiLevel})", 14f))
        root.addView(label("ABI: ${host.supportedAbis.joinToString()}", 14f))
        root.addView(label("Memory class: ${host.memoryClassMb} MB · large class: ${host.largeMemoryClassMb} MB", 14f))
        root.addView(label("Low-RAM classification: ${host.lowRamDevice}", 14f))
        root.addView(label("GRAPHICS CAPABILITIES", 18f, true))
        root.addView(label("Vulkan hardware feature: ${if (vulkanFeature) "reported" else "not reported"}", 14f))
        root.addView(label("Vulkan feature version code: $vulkanVersion", 14f))
        root.addView(label("RUNTIME READINESS", 18f, true))
        RuntimeCapability.values().forEach { capability ->
            root.addView(label("${capability.name}: ${if (readiness.isImplemented(capability)) "implemented" else "not implemented"}", 13f))
        }
        root.addView(label("This build is a host diagnostics and architecture foundation. It does not yet execute Switch games or translate Tegra GPU commands.", 14f))
        setContentView(ScrollView(this).apply { addView(root) })
    }
}
