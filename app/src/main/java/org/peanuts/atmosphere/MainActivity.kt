package org.peanuts.atmosphere

import android.app.Activity
import android.os.Bundle
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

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
            setPadding(dp(4), dp(8), dp(4), dp(8))
        }

        val vulkanFeature = packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_LEVEL)
        val vulkanVersion = packageManager.getSystemAvailableFeatures()
            .firstOrNull { it.name == PackageManager.FEATURE_VULKAN_HARDWARE_VERSION }
            ?.version ?: 0

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(20), dp(24), dp(20))
            setBackgroundColor(0xFF101318.toInt())
        }
        root.addView(label("PEANUTS ATMOSPHERE", 24f, true))
        root.addView(label("Android compatibility runtime · Phase 1", 14f))
        root.addView(label("Device diagnostics", 18f, true))
        root.addView(label("ABI: " + android.os.Build.SUPPORTED_ABIS.joinToString(), 14f))
        root.addView(label("Android: " + android.os.Build.VERSION.RELEASE + " (API " + android.os.Build.VERSION.SDK_INT + ")", 14f))
        root.addView(label("Vulkan hardware feature: " + if (vulkanFeature) "reported" else "not reported", 14f))
        root.addView(label("Vulkan feature version code: " + vulkanVersion, 14f))
        root.addView(label("Status: UI and capability probe only. No Horizon services, game loader, CPU translator or GPU renderer is implemented yet.", 14f))
        root.addView(label("Next: collect real Vulkan physical-device properties and establish renderer conformance tests.", 14f))
        val scroll = ScrollView(this).apply { addView(root) }
        setContentView(scroll)
    }
}
