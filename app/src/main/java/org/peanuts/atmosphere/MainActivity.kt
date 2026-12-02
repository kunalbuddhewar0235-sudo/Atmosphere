package org.peanuts.atmosphere

import android.app.Activity
import android.os.Bundle
import android.os.PowerManager
import android.graphics.Typeface
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import org.peanuts.atmosphere.graphics.NativeVulkanProbe
import org.peanuts.atmosphere.runtime.AndroidHostProfile
import org.peanuts.atmosphere.runtime.RuntimeCapability
import org.peanuts.atmosphere.runtime.RuntimeReadiness
import kotlin.concurrent.thread

class MainActivity : Activity(), SurfaceHolder.Callback {
 private lateinit var presentationStatus: TextView
 @Volatile private var presentationRunning = false
 private var presentationThread: Thread? = null
 override fun onCreate(savedInstanceState: Bundle?) {
  super.onCreate(savedInstanceState)
  val density=resources.displayMetrics.density
  fun dp(v:Int)=(v*density).toInt()
  fun label(v:String,size:Float,bold:Boolean=false)=TextView(this).apply{text=v;textSize=size;setTextColor(0xFFECEFF4.toInt());if(bold)setTypeface(typeface,Typeface.BOLD);setPadding(dp(4),dp(7),dp(4),dp(7))}
  val root=LinearLayout(this).apply{orientation=LinearLayout.VERTICAL;setPadding(dp(24),dp(20),dp(24),dp(20));setBackgroundColor(0xFF101318.toInt())}
  val host=AndroidHostProfile.collect(this)
  root.addView(label("PEANUTS ATMOSPHERE",25f,true))
  root.addView(label("Android compatibility runtime · 0.7.1 visible-render diagnostics",14f))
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
     val gpu=devices.getJSONObject(0);root.addView(label(gpu.optString("name"),20f,true))
     root.addView(label("Vendor 0x${gpu.optInt("vendorId").toString(16)} · Device 0x${gpu.optInt("deviceId").toString(16)} · Vulkan ${gpu.optString("apiVersion")}",13f))
     if(gpu.optBoolean("driverPropertiesAvailable"))root.addView(label("${gpu.optString("driverName")} · ${gpu.optString("driverInfo")}",12f))
     val allocation=gpu.optJSONObject("allocationProbe")
     root.addView(label("Memory types: ${gpu.optJSONArray("memoryTypes")?.length()?:0} · heaps: ${gpu.optJSONArray("memoryHeaps")?.length()?:0}",14f))
     if(allocation!=null)root.addView(label("Device ${allocation.optBoolean("deviceCreated")} · buffer ${allocation.optBoolean("bufferCreated")} · memory ${allocation.optBoolean("memoryAllocated")} · bound ${allocation.optBoolean("memoryBound")}",14f))
    }
   }
  }catch(_:Exception){root.addView(label("GPU report could not be parsed.",14f))}
  root.addView(label("OFFSCREEN RENDER TEST",18f,true))
  try { val result=JSONObject(NativeVulkanProbe.render());root.addView(label(if(result.optBoolean("ok")) "PASS · ${result.optString("width")} × ${result.optString("height")} · ${result.optInt("coloredPixels")} colored pixels · fence passed" else "NOT PASSED · ${result.optString("stage")}",14f)) }
  catch(_:Exception){root.addView(label("Offscreen render report unavailable.",14f))}
  root.addView(label("VULKAN COLOR + TRIANGLE VISIBILITY TEST",18f,true))
  presentationStatus=label("Waiting for Android surface…",14f);root.addView(presentationStatus)
  val surfaceView=SurfaceView(this).apply { holder.addCallback(this@MainActivity); setZOrderOnTop(false) }
  root.addView(surfaceView,LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT,dp(220)))
  root.addView(label("MAGENTA clear background + bright green shader triangle · acquire wait at color-output stage · FIFO presentation",12f))
  root.addView(label("RUNTIME READINESS",18f,true))
  val readiness=RuntimeReadiness()
  RuntimeCapability.values().forEach{root.addView(label("${it.name}: ${if(readiness.isImplemented(it))"implemented" else "not implemented"}",13f))}
  root.addView(label("Visual diagnostic: the surface should show a magenta background with a bright green triangle. If it remains black, the presentation status includes the swapchain format and acquire-wait stage for diagnosis. Tegra command translation and Switch game execution are not implemented.",14f))
  setContentView(ScrollView(this).apply{addView(root)})
 }
 override fun surfaceCreated(holder: SurfaceHolder) { startPresentation(holder.surface, holder.surfaceFrame.width(), holder.surfaceFrame.height()) }
 override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) { if(width>0&&height>0) startPresentation(holder.surface,width,height) }
 override fun surfaceDestroyed(holder: SurfaceHolder) { presentationRunning=false; presentationThread?.join(1500); presentationThread=null }
 private fun startPresentation(surface: Surface,width:Int,height:Int) {
  if(!surface.isValid||width<=0||height<=0||presentationRunning)return
  presentationRunning=true
  val thermal=if(android.os.Build.VERSION.SDK_INT>=29) (getSystemService(POWER_SERVICE) as PowerManager).currentThermalStatus else PowerManager.THERMAL_STATUS_NONE
  val frames=if(thermal>=PowerManager.THERMAL_STATUS_SEVERE)30 else if(thermal>=PowerManager.THERMAL_STATUS_MODERATE)60 else 120
  presentationStatus.text="Starting Vulkan Android surface · thermal status $thermal · target $frames frames…"
  presentationThread=thread(name="Peanuts-Vulkan-Present") {
   val report=try { JSONObject(NativeVulkanProbe.present(surface,width,height,frames)) } catch(_:Exception){JSONObject("{\"ok\":false,\"stage\":\"presentationException\"}")}
   runOnUiThread {
    presentationStatus.text=if(report.optBoolean("ok")) "PASS · ${report.optInt("framesPresented")} frames presented · ${report.optInt("width")} × ${report.optInt("height")} · ${report.optInt("swapchainImages")} swapchain images · ${"%.2f".format(report.optDouble("averageCpuFrameMs"))} ms/frame · FIFO"
    else "NOT PASSED · ${report.optString("stage")} · VkResult ${report.optInt("vkResult")}"
    presentationStatus.setTextColor(if(report.optBoolean("ok"))0xFF80D8A0.toInt() else 0xFFFFC078.toInt())
    presentationRunning=false
   }
  }
 }
 override fun onDestroy(){presentationRunning=false;super.onDestroy()}
}
