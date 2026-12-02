package org.peanuts.atmosphere

import android.app.Activity
import android.os.Bundle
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
  val density=resources.displayMetrics.density
  fun dp(v:Int)=(v*density).toInt()
  fun label(v:String,size:Float,bold:Boolean=false)=TextView(this).apply{text=v;textSize=size;setTextColor(0xFFECEFF4.toInt());if(bold)setTypeface(typeface,Typeface.BOLD);setPadding(dp(4),dp(7),dp(4),dp(7))}
  val root=LinearLayout(this).apply{orientation=LinearLayout.VERTICAL;setPadding(dp(24),dp(20),dp(24),dp(20));setBackgroundColor(0xFF101318.toInt())}
  val host=AndroidHostProfile.collect(this)
  root.addView(label("PEANUTS ATMOSPHERE",25f,true))
  root.addView(label("Android compatibility runtime · 0.5.0 rendering foundation",14f))
  root.addView(label("HOST DEVICE",18f,true))
  root.addView(label("${host.manufacturer} / ${host.model} · Android ${host.androidRelease} (API ${host.apiLevel})",14f))
  root.addView(label("ABI: ${host.supportedAbis.joinToString()} · Memory class: ${host.memoryClassMb} MB",14f))
  root.addView(label("VULKAN DEVICE",18f,true))
  try {
   val report=JSONObject(NativeVulkanProbe.run())
   if(!report.optBoolean("ok")) root.addView(label("GPU query failed: ${report.optString("stage")}",14f))
   else {
    root.addView(label("Loader ${report.optString("loaderVersion")} · ${report.optInt("deviceCount")} physical device(s)",14f))
    val devices=report.optJSONArray("devices")
    if(devices!=null&&devices.length()>0){
     val gpu=devices.getJSONObject(0)
     root.addView(label(gpu.optString("name"),20f,true))
     root.addView(label("Vendor 0x${gpu.optInt("vendorId").toString(16)} · Device 0x${gpu.optInt("deviceId").toString(16)} · Vulkan ${gpu.optString("apiVersion")}",13f))
     if(gpu.optBoolean("driverPropertiesAvailable"))root.addView(label("${gpu.optString("driverName")} · ${gpu.optString("driverInfo")}",12f))
     val allocation=gpu.optJSONObject("allocationProbe")
     root.addView(label("Memory types: ${gpu.optJSONArray("memoryTypes")?.length()?:0} · heaps: ${gpu.optJSONArray("memoryHeaps")?.length()?:0}",14f))
     if(allocation!=null)root.addView(label("Device ${allocation.optBoolean("deviceCreated")} · buffer ${allocation.optBoolean("bufferCreated")} · memory ${allocation.optBoolean("memoryAllocated")} · bound ${allocation.optBoolean("memoryBound")}",14f))
     root.addView(label("Extensions: ${gpu.optJSONArray("extensions")?.length()?:0} · sampler limit: ${gpu.optInt("maxPerStageDescriptorSamplers")}",13f))
    }
   }
  }catch(_:Exception){root.addView(label("GPU report could not be parsed.",14f))}
  root.addView(label("OFFSCREEN RENDER TEST",18f,true))
  val resultLabel=label("Running native Vulkan triangle test…",14f);root.addView(resultLabel)
  try {
   val result=JSONObject(NativeVulkanProbe.render())
   if(result.optBoolean("ok")){
    resultLabel.text="PASS · ${result.optString("renderer")}\n${result.optInt("width")} × ${result.optInt("height")} · ${result.optInt("vertices")} vertices · ${result.optInt("drawCalls")} draw call\nColored pixels: ${result.optInt("coloredPixels")}\nReadback checksum: ${result.optString("checksum")}\nGPU fence wait: ${result.optString("fenceWait")}"
    resultLabel.setTextColor(0xFF80D8A0.toInt())
   }else{resultLabel.text="NOT PASSED · ${result.optString("stage")} · VkResult ${result.optInt("vkResult")}";resultLabel.setTextColor(0xFFFFC078.toInt())}
  }catch(_:Exception){resultLabel.text="Render report could not be parsed."}
  root.addView(label("RUNTIME READINESS",18f,true))
  val readiness=RuntimeReadiness()
  RuntimeCapability.values().forEach{root.addView(label("${it.name}: ${if(readiness.isImplemented(it))"implemented" else "not implemented"}",13f))}
  root.addView(label("This milestone tests an actual offscreen Vulkan draw and readback. It does not yet translate Tegra commands or execute Switch games.",14f))
  setContentView(ScrollView(this).apply{addView(root)})
 }
}
