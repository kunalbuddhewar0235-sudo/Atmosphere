package org.peanuts.atmosphere

import android.app.Activity
import android.os.Bundle
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import org.peanuts.atmosphere.graphics.NativeVulkanProbe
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
        val declaredVulkan = packageManager.hasSystemFeature(PackageManager.FEATURE_VULKAN_HARDWARE_LEVEL)
        val declaredVersion = packageManager.getSystemAvailableFeatures()
            .firstOrNull { it.name == PackageManager.FEATURE_VULKAN_HARDWARE_VERSION }?.version ?: 0
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(20), dp(24), dp(20))
            setBackgroundColor(0xFF101318.toInt())
        }
        root.addView(label("PEANUTS ATMOSPHERE", 25f, true))
        root.addView(label("Android compatibility runtime · 0.4.0 GPU validation", 14f))
        root.addView(label("HOST DEVICE", 18f, true))
        root.addView(label("Manufacturer / model: ${host.manufacturer} / ${host.model}", 14f))
        root.addView(label("Android: ${host.androidRelease} (API ${host.apiLevel})", 14f))
        root.addView(label("ABI: ${host.supportedAbis.joinToString()}", 14f))
        root.addView(label("Memory class: ${host.memoryClassMb} MB · large class: ${host.largeMemoryClassMb} MB", 14f))
        root.addView(label("Low-RAM classification: ${host.lowRamDevice}", 14f))
        root.addView(label("ANDROID VULKAN DECLARATION", 18f, true))
        root.addView(label("Hardware feature: ${if (declaredVulkan) "reported" else "not reported"} · version code: $declaredVersion", 14f))
        root.addView(label("NATIVE VULKAN PHYSICAL DEVICE QUERY", 18f, true))
        val report = NativeVulkanProbe.run()
        root.addView(label("DETAILED GPU VALIDATION REPORT\\n" + report, 10f))
        try {
            val json = JSONObject(report)
            if (!json.optBoolean("ok")) {
                root.addView(label("Native query failed at ${json.optString("stage")}: ${json.optString("error", "VkResult " + json.optInt("vkResult"))}", 14f))
            } else {
                root.addView(label("Loader version: ${json.optString("loaderVersion")} · Devices: ${json.optInt("deviceCount")}", 14f))
                val devices = json.optJSONArray("devices")
                if (devices != null) for (i in 0 until devices.length()) {
                    val gpu = devices.getJSONObject(i)
                    root.addView(label("GPU ${i + 1}: ${gpu.optString("name")}", 18f, true))
                    root.addView(label("Vendor ID: 0x${gpu.optInt("vendorId").toString(16)} · Device ID: 0x${gpu.optInt("deviceId").toString(16)}", 14f))
                    root.addView(label("Device API: ${gpu.optString("apiVersion")} · Raw driver version: ${gpu.optLong("driverVersionRaw")}", 14f))
                    root.addView(label("Max 2D image: ${gpu.optInt("maxImageDimension2D")} · Descriptor sets: ${gpu.optInt("maxBoundDescriptorSets")}", 14f))
                    root.addView(label("Push constants: ${gpu.optInt("maxPushConstantsSize")} bytes · Uniform range: ${gpu.optLong("maxUniformBufferRange")} bytes", 14f))
                    root.addView(label("Storage range: ${gpu.optLong("maxStorageBufferRange")} bytes · Samplers/stage: ${gpu.optInt("maxPerStageDescriptorSamplers")}", 14f))
                    val heaps = gpu.optJSONArray("memoryHeaps")
                    if (heaps != null) for (h in 0 until heaps.length()) {
                        val heap = heaps.getJSONObject(h)
                        root.addView(label("Memory heap $h: ${heap.optLong("sizeBytes") / (1024L * 1024L)} MiB · device-local: ${heap.optBoolean("deviceLocal")}", 14f))
                    }
                    val queues = gpu.optJSONArray("queueFamilies")
                    if (queues != null) for (q in 0 until queues.length()) {
                        val queue = queues.getJSONObject(q)
                        root.addView(label("Queue ${queue.optInt("index")}: count ${queue.optInt("queueCount")} · graphics ${queue.optBoolean("graphics")} · compute ${queue.optBoolean("compute")} · transfer ${queue.optBoolean("transfer")}", 13f))
                    }
                    val extensions = gpu.optJSONArray("extensions")
                    root.addView(label("Device extensions: ${extensions?.length() ?: 0}", 14f, true))
                    val important = listOf("VK_KHR_timeline_semaphore", "VK_KHR_synchronization2", "VK_KHR_dynamic_rendering", "VK_KHR_driver_properties", "VK_EXT_memory_budget", "VK_KHR_push_descriptor")
                    important.forEach { name ->
                        val present = extensions?.let { a -> (0 until a.length()).any { a.optString(it) == name } } ?: false
                        root.addView(label("$name: ${if (present) "available" else "not advertised"}", 13f))
                    }
                }
            }
        } catch (_: Exception) {
            root.addView(label("Could not parse native Vulkan report.", 14f))
            root.addView(label(report, 11f))
        }
        root.addView(label("RUNTIME READINESS", 18f, true))
        val readiness = RuntimeReadiness()
        RuntimeCapability.values().forEach { capability ->
            root.addView(label("${capability.name}: ${if (readiness.isImplemented(capability)) "implemented" else "not implemented"}", 13f))
        }
        root.addView(label("This build queries actual Vulkan physical devices. It does not yet execute Switch games or translate Tegra GPU commands.", 14f))
        setContentView(ScrollView(this).apply { addView(root) })
    }
}
