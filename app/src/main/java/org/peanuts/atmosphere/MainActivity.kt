package org.peanuts.atmosphere
import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Bundle
import android.os.PowerManager
import android.os.Handler
import android.os.Looper
import android.graphics.Typeface
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.widget.Button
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
 private lateinit var liveStats: TextView
 private var vulkanDiagnosticJson: String = ""
 @Volatile private var presentationRunning=false
 @Volatile private var selectedMinutes=5
 @Volatile private var selectedPresentMode=0 // 0=FIFO, 1=MAILBOX
 @Volatile private var selectedImageCount=0 // 0=automatic, otherwise requested count
 @Volatile private var maxThermalStatus=PowerManager.THERMAL_STATUS_NONE
 private var activeSurface:Surface?=null
 private var surfaceWidth=0
 private var surfaceHeight=0
 private val monitor=Handler(Looper.getMainLooper())
 private var durationStopper: Runnable?=null
 private val monitorTask=object:Runnable{
  override fun run(){
   if(!presentationRunning)return
   try{
    val stats=JSONObject(NativeVulkanProbe.surfaceStats())
    val pm=getSystemService(POWER_SERVICE) as PowerManager
    val thermal=if(android.os.Build.VERSION.SDK_INT>=29)pm.currentThermalStatus else PowerManager.THERMAL_STATUS_NONE
    maxThermalStatus=maxOf(maxThermalStatus,thermal)
    val label=when(thermal){PowerManager.THERMAL_STATUS_NONE->"normal";PowerManager.THERMAL_STATUS_LIGHT->"light";PowerManager.THERMAL_STATUS_MODERATE->"moderate";PowerManager.THERMAL_STATUS_SEVERE->"severe";PowerManager.THERMAL_STATUS_CRITICAL->"critical";PowerManager.THERMAL_STATUS_EMERGENCY->"emergency";else->"shutdown"}
    liveStats.text="Elapsed: ${stats.optLong("elapsedMs")/1000}s / ${selectedMinutes*60}s\nFrames: ${stats.optLong("framesPresented")} · Vulkan errors: ${stats.optLong("vkErrors")}\nThermal: $label · max: $maxThermalStatus · VkResult: ${stats.optInt("lastVkResult")}"
    if(thermal>=PowerManager.THERMAL_STATUS_SEVERE){presentationStatus.text="Severe thermal status. Stopping safely.";NativeVulkanProbe.stopSurface()}
   }catch(_:Exception){liveStats.text="Live diagnostics unavailable."}
   monitor.postDelayed(this,1000)
  }
 }
 override fun onCreate(savedInstanceState:Bundle?){
  super.onCreate(savedInstanceState)
  val density=resources.displayMetrics.density
  fun dp(v:Int)=(v*density).toInt()
  fun label(v:String,size:Float,bold:Boolean=false)=TextView(this).apply{text=v;textSize=size;setTextColor(0xFFECEFF4.toInt());if(bold)setTypeface(typeface,Typeface.BOLD);setPadding(dp(4),dp(7),dp(4),dp(7))}
  val root=LinearLayout(this).apply{orientation=LinearLayout.VERTICAL;setPadding(dp(24),dp(20),dp(24),dp(20));setBackgroundColor(0xFF101318.toInt())}
  val host=AndroidHostProfile.collect(this)
  root.addView(label("PEANUTS ATMOSPHERE",25f,true))
  root.addView(label("Android compatibility runtime · ${BuildConfig.VERSION_NAME} (code ${BuildConfig.VERSION_CODE})",14f))
  root.addView(label("HOST DEVICE",18f,true))
  root.addView(label("${host.manufacturer} / ${host.model} · Android ${host.androidRelease} (API ${host.apiLevel})",14f))
  root.addView(label("ABI: ${host.supportedAbis.joinToString()} · Memory class: ${host.memoryClassMb} MB",14f))
  root.addView(label("VULKAN DEVICE",18f,true))
  try{
   val report=JSONObject(NativeVulkanProbe.run())
   if(!report.optBoolean("ok"))root.addView(label("GPU query failed: ${report.optString("stage")}",14f))
   else{
    root.addView(label("Loader ${report.optString("loaderVersion")} · ${report.optInt("deviceCount")} physical device(s)",14f))
    val devices=report.optJSONArray("devices")
    if(devices!=null&&devices.length()>0){val gpu=devices.getJSONObject(0);root.addView(label(gpu.optString("name"),20f,true));root.addView(label("Vendor 0x${gpu.optInt("vendorId").toString(16)} · Device 0x${gpu.optInt("deviceId").toString(16)} · Vulkan ${gpu.optString("apiVersion")}",13f))}
   }
  }catch(_:Exception){root.addView(label("GPU report could not be parsed.",14f))}
  var offscreenPass = false
  var resourcePass = false
  var texturePass = false
  var decoderPass = false
  root.addView(label("OFFSCREEN RENDER TEST",18f,true))
  try{
   val r=JSONObject(NativeVulkanProbe.render())
   offscreenPass=r.optBoolean("ok")
   vulkanDiagnosticJson=r.toString(2)
   root.addView(label(if(r.optBoolean("ok"))"PASS · ${r.optString("width")} × ${r.optString("height")} · ${r.optInt("coloredPixels")} colored pixels · fence passed" else "NOT PASSED · ${r.optString("stage")}",14f))
   root.addView(label("GPU: ${r.optString("deviceName","not reported")} · vendor 0x${r.optInt("vendorId").toString(16)} · device 0x${r.optInt("deviceId").toString(16)}",13f))
   root.addView(label("Vulkan API raw: ${r.optLong("apiVersion")} · driver raw: ${r.optLong("driverVersion")} · queue family: ${r.optInt("queueFamilyIndex")} · queue flags: ${r.optInt("queueFlags")}",13f))
   root.addView(label("RGBA8 color attachment: ${r.optBoolean("formatR8G8B8A8ColorAttachment")} · transfer source: ${r.optBoolean("formatTransferSource")} · sampler anisotropy: ${r.optBoolean("samplerAnisotropy")}",13f))
   root.addView(label("Submit-to-fence wall time: ${r.optLong("fenceWaitNanoseconds")} ns · readback checksum: ${r.optString("checksum")}",13f))
   root.addView(label("Indexed draw: ${r.optString("drawMode","not reported")} · recorded ${r.optBoolean("drawRecorded")} · index count ${r.optInt("indexCount")}",13f))
   root.addView(label("Draw command source: ${r.optString("commandSource","not reported")} · ${r.optInt("commandPackets")} packets · ${r.optInt("commandMethodWrites")} method writes",13f))
   root.addView(Button(this).apply{text="COPY VULKAN DIAGNOSTIC JSON";setOnClickListener{
    val clipboard=getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
    clipboard.setPrimaryClip(ClipData.newPlainText("Peanuts Atmosphere Vulkan diagnostic",vulkanDiagnosticJson))
    presentationStatus.text="Vulkan diagnostic JSON copied to clipboard."
   }})
   root.addView(label("Full diagnostic JSON is available through the copy button. Fence timing is host-observed submit-to-completion wall time, not an isolated GPU timestamp.",12f))
  }catch(_:Exception){root.addView(label("Offscreen render report unavailable.",14f))}
  root.addView(label("VULKAN RESOURCE VALIDATION",18f,true))
  try {
   val resource=JSONObject(NativeVulkanProbe.validateResourcePath())
   resourcePass=resource.optBoolean("ok")
   if(resource.optBoolean("ok")) {
    root.addView(label("PASS · staging upload ${resource.optInt("uploadBytes")} bytes · ${resource.optInt("textureWidth")} × ${resource.optInt("textureHeight")} texture",14f))
    root.addView(label("Staging allocation ${resource.optLong("stagingAllocationBytes")} B · texture allocation ${resource.optLong("textureAllocationBytes")} B",13f))
    root.addView(label("Tracked allocation ${resource.optLong("trackedAllocationBytes")} B · reported Vulkan heaps ${resource.optLong("reportedHeapBytes")} B",13f))
    root.addView(label("Descriptor sets: ${resource.optInt("descriptorSetsAllocated")} · descriptor updated: ${resource.optBoolean("descriptorUpdated")} · layout: ${resource.optString("textureLayout")} · fence: ${resource.optString("fence")}",13f))
   } else root.addView(label("NOT PASSED · ${resource.optString("stage")} · VkResult ${resource.optInt("vkResult")}",14f))
  } catch(_:Exception) { root.addView(label("Resource validation report unavailable.",14f)) }
  root.addView(label("GPU TEXTURE SAMPLING PIPELINE",18f,true))
  try {
   val sampled=JSONObject(NativeVulkanProbe.validateTextureSamplingReport())
   texturePass=sampled.optBoolean("ok")
   root.addView(label(if(sampled.optBoolean("ok")) "PASS · sampled pixels ${sampled.optInt("verifiedPixels")}/${sampled.optInt("totalPixels")} · checksum ${sampled.optString("checksum")}" else "NOT PASSED · ${sampled.optString("stage")} · VkResult ${sampled.optInt("vkResult")}",14f))
   root.addView(label("Upload ${sampled.optInt("uploadBytes")} B · graphics draw calls ${sampled.optInt("drawCalls")} · descriptor sampling ${sampled.optBoolean("descriptorSampled")}",13f))
  } catch(_:Exception) { root.addView(label("Texture sampling report unavailable.",14f)) }
  root.addView(label("MAXWELL PUSHBUFFER DECODER",18f,true))
  try {
   val decoded=JSONObject(NativeVulkanProbe.decodeMaxwellPushbuffer())
   decoderPass=decoded.optBoolean("ok")
   root.addView(label(if(decoded.optBoolean("ok")) "PASS · ${decoded.optInt("packets")} packets · ${decoded.optInt("methodWrites")} method writes" else "NOT PASSED · ${decoded.optString("error")}",14f))
   root.addView(label("Synthetic decoder self-test only · submitted to GPU: ${decoded.optBoolean("submittedToGpu")}",13f))
  } catch(_:Exception) { root.addView(label("Maxwell decoder report unavailable.",14f)) }
  root.addView(label("MAXWELL MAPPED COMMAND INGESTION",18f,true))
  try {
   val mapped=JSONObject(if(NativeVulkanProbe.isLoaded) NativeVulkanProbe.validateMappedMaxwellCommandStream() else "{}")
   root.addView(label(if(mapped.optBoolean("ok")) "PASS · guest GPU VA allocation → ${mapped.optInt("packets")} packets → ${mapped.optInt("methodWrites")} writes → Maxwell B197 state" else "NOT PASSED · ${mapped.optString("error")}",14f))
   root.addView(label("Bounded synthetic allocation-backed ingestion · GPU submission: ${mapped.optBoolean("gpuSubmission")}",13f))
  } catch(_:Exception) { root.addView(label("Mapped command-ingestion diagnostic unavailable.",14f)) }
  root.addView(label("MAXWELL REGISTER STATE",18f,true))
  try {
   val state=JSONObject(if(NativeVulkanProbe.isLoaded) NativeVulkanProbe.validateMaxwellRegisterState() else "{\"ok\":false}")
   root.addView(label(if(state.optBoolean("ok")) "PASS · ${state.optInt("registers")} registers · ${state.optInt("writes")} writes" else "NOT PASSED · ${state.optString("error")}",14f))
   root.addView(label("Generic method-write storage only · GPU submission: ${state.optBoolean("gpuSubmission")}",13f))
  } catch(_:Exception) { root.addView(label("Register-state diagnostic unavailable.",14f)) }
  root.addView(label("MAXWELL DISPATCH ROUTING SELF-TEST",18f,true))
  try {
   val dispatch=JSONObject(if(NativeVulkanProbe.isLoaded) NativeVulkanProbe.validateMaxwellMethodDispatch() else "{\"ok\":false}")
   root.addView(label(if(dispatch.optBoolean("ok")) "PASS · ${dispatch.optInt("writes")} writes · ${dispatch.optInt("matched")} matched · ${dispatch.optInt("unhandled")} unhandled" else "NOT PASSED · ${dispatch.optString("error")}",14f))
   root.addView(label("Synthetic routing fixture · 2 labels bound; 4 intentionally unmatched · ${dispatch.optInt("registers")} generic registers · GPU submission: ${dispatch.optBoolean("gpuSubmission")}",13f))
  } catch(_:Exception) { root.addView(label("Method-dispatch diagnostic unavailable.",14f)) }
  root.addView(label("SUSTAINED VULKAN TRIANGLE TEST",18f,true))
  presentationStatus=label("Ready · choose duration and start.",14f);root.addView(presentationStatus)
  val view=SurfaceView(this).apply{holder.addCallback(this@MainActivity);setZOrderOnTop(false)}
  root.addView(view,LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT,dp(220)))
  val durations=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  listOf(5,15,30,60).forEach{min->durations.addView(Button(this).apply{text="${min}m";setOnClickListener{selectedMinutes=min;presentationStatus.text="Selected ${min}-minute test."}},LinearLayout.LayoutParams(0,dp(48),1f))}
  root.addView(durations)
  root.addView(label("PRESENT MODE EXPERIMENT",16f,true))
  val modes=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  listOf("FIFO (DEFAULT)","MAILBOX").forEachIndexed{index,name->modes.addView(Button(this).apply{text=name;setOnClickListener{selectedPresentMode=index;presentationStatus.text="Selected $name; unsupported MAILBOX safely falls back to FIFO."}},LinearLayout.LayoutParams(0,dp(48),1f))}
  root.addView(modes)
  root.addView(label("SWAPCHAIN IMAGE COUNT · AUTO OR REQUEST 3 / 4 / 5",14f,true))
  val imageCounts=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  listOf(0,3,4,5).forEach{count->imageCounts.addView(Button(this).apply{text=if(count==0)"AUTO" else count.toString();setOnClickListener{selectedImageCount=count;presentationStatus.text="Selected image count ${if(count==0)"automatic" else count}. Surface limits may clamp the request."}},LinearLayout.LayoutParams(0,dp(48),1f))}
  root.addView(imageCounts)
  val actions=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  actions.addView(Button(this).apply{text="START TEST";setOnClickListener{startTest()}},LinearLayout.LayoutParams(0,dp(52),1f))
  actions.addView(Button(this).apply{text="STOP";setOnClickListener{if(presentationRunning){presentationStatus.text="Stopping…";NativeVulkanProbe.stopSurface()}}},LinearLayout.LayoutParams(0,dp(52),1f))
  root.addView(actions)
  liveStats=label("Elapsed: 0s · Frames: 0 · Vulkan errors: 0 · Thermal: —",14f);root.addView(liveStats)
  root.addView(label("Continuous GPU rendering for the selected duration. Thermal status and counters update every second. Keep the app in the foreground; stop if the device becomes uncomfortably hot.",13f))
  val devicePass = buildSet {
   if(offscreenPass) add(RuntimeCapability.VULKAN_HOST_RENDERING)
   if(resourcePass && texturePass) add(RuntimeCapability.VULKAN_RESOURCE_PIPELINE)
   if(decoderPass) add(RuntimeCapability.MAXWELL_DECODER_DIAGNOSTICS)
  }
  val syntheticFixturePass = offscreenPass
  val readiness=RuntimeReadiness(
   passedOnDevice=devicePass,
   ciTestedOnly=setOf(RuntimeCapability.TEGRA_ADDRESS_SPACE_MODEL, RuntimeCapability.GPU_BUFFER_RANGE_VALIDATION, RuntimeCapability.MAXWELL_DRAW_STATE_VALIDATION, RuntimeCapability.VULKAN_DRAW_DESCRIPTION_PREPARATION),
   syntheticOnDevice=if(syntheticFixturePass) setOf(RuntimeCapability.TEGRA_ADDRESS_SPACE_MODEL, RuntimeCapability.GPU_BUFFER_RANGE_VALIDATION, RuntimeCapability.MAXWELL_DRAW_STATE_VALIDATION, RuntimeCapability.VULKAN_DRAW_DESCRIPTION_PREPARATION) else emptySet(),
   partial=setOf(RuntimeCapability.MAXWELL_GPU_COMMAND_EXECUTION)
  )
  root.addView(label("ON-DEVICE GUEST-DRAW INTEGRATION",18f,true))
  root.addView(label(if(offscreenPass) "PASS · Maxwell-derived synthetic guest draw description → guest vertex/index buffers → cached Vulkan buffers → vkCmdDrawIndexed → readback fence" else "NOT PASSED · guest draw bridge is part of the offscreen render test",14f))
  root.addView(label("Buffer-cache reuse is exercised by reacquiring both guest buffers in the same diagnostic run. This validates the bridge and indexed-draw path with a synthetic fixture, not arbitrary game memory or live Switch commands.",13f))
  root.addView(label("RUNTIME READINESS",18f,true))
  root.addView(label("STATUS KEY · PASS = on-device diagnostic · CI-TESTED = host-native model tests · CI-TESTED + PASS = host CI coverage plus bounded synthetic on-device fixture · PARTIAL = diagnostic foundation",12f))
  RuntimeCapability.values().forEach{root.addView(label("${it.name}: ${readiness.statusLabel(it)}",13f))}
  root.addView(label("Vulkan host rendering, resource operations, and the synthetic guest-buffer indexed-draw integration are tested on this Android device. The four GPU-model rows are host-native CI models additionally exercised by this bounded synthetic device fixture; this does not validate arbitrary guest memory or live Switch commands. Hardware GMMU translation, Horizon services, guest CPU execution, game loading and Switch game execution are not implemented.",14f))
  setContentView(ScrollView(this).apply{addView(root)})
 }
 private fun startTest(){
  val surface=activeSurface
  if(presentationRunning){presentationStatus.text="Test already running.";return}
  if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){presentationStatus.text="Surface not ready. Wait and try again.";return}
  maxThermalStatus=PowerManager.THERMAL_STATUS_NONE
  presentationRunning=true
  presentationStatus.text="Running ${selectedMinutes}-minute Vulkan stress test…"
  monitor.post(monitorTask)
  durationStopper=Runnable{if(presentationRunning){presentationStatus.text="Requested duration reached · stopping Vulkan renderer…";NativeVulkanProbe.stopSurface()}}
  monitor.postDelayed(durationStopper!!,selectedMinutes*60*1000L)
  thread(name="Peanuts-Vulkan-Stress"){
   val report=try{JSONObject(NativeVulkanProbe.present(surface,surfaceWidth,surfaceHeight,selectedMinutes*60,selectedPresentMode,selectedImageCount))}catch(_:Exception){JSONObject("{\"ok\":false,\"stage\":\"stressTestException\"}")}
   runOnUiThread{
    presentationRunning=false;monitor.removeCallbacks(monitorTask);durationStopper?.let{monitor.removeCallbacks(it)};durationStopper=null
    val durationReached=report.optLong("elapsedMs")>=selectedMinutes*60*1000L-1000L
    if(report.optBoolean("ok"))presentationStatus.text="${if(durationReached)"PASS · duration reached" else if(report.optBoolean("stopped"))"STOPPED by user" else "PASS"} · ${report.optLong("framesPresented")} frames · ${"%.2f".format(report.optDouble("averageFrameIntervalMs"))} ms/frame wall interval · ${report.optLong("vkErrors")} Vulkan errors"
    else presentationStatus.text="FAILED · ${report.optString("stage")} · VkResult ${report.optInt("vkResult")}"
    val supportedModes=report.optJSONArray("supportedPresentModes")?.let{array->(0 until array.length()).joinToString(", "){array.optString(it)}}?:"unknown"
    liveStats.text="Swapchain: ${report.optString("presentMode","FIFO")} (requested ${report.optString("requestedPresentMode","FIFO")}, supported ${report.optBoolean("presentModeSupported")}, fallback ${report.optBoolean("presentModeFallback")}) · images ${report.optInt("swapchainImages")} (user requested ${report.optInt("userRequestedImageCount")}, Vk request ${report.optInt("requestedImageCount")}, clamped ${report.optBoolean("imageCountClamped")}, surface min/max ${report.optInt("surfaceMinImageCount")}/${report.optInt("surfaceMaxImageCount")}) · frame slots ${report.optInt("frameSlots")}\nSupported present modes: $supportedModes\nElapsed: ${report.optLong("elapsedMs")/1000}s · Frames: ${report.optLong("framesPresented")} · Vulkan errors: ${report.optLong("vkErrors")}\nFrame interval P50/P95/P99: ${"%.2f".format(report.optDouble("frameIntervalP50Ms"))}/${"%.2f".format(report.optDouble("frameIntervalP95Ms"))}/${"%.2f".format(report.optDouble("frameIntervalP99Ms"))} ms · max ${"%.2f".format(report.optDouble("frameIntervalMaxMs"))} ms\n>16.67 ms: ${report.optLong("framesOver16_67Ms")} · >33.33 ms: ${report.optLong("framesOver33_33Ms")}\nCPU record+submit P50/P95/P99: ${"%.3f".format(report.optDouble("cpuRecordSubmitP50Ms"))}/${"%.3f".format(report.optDouble("cpuRecordSubmitP95Ms"))}/${"%.3f".format(report.optDouble("cpuRecordSubmitP99Ms"))} ms · max thermal status: $maxThermalStatus\nGPU execution P50/P95/P99: ${"%.3f".format(report.optDouble("gpuExecutionP50Ms"))}/${"%.3f".format(report.optDouble("gpuExecutionP95Ms"))}/${"%.3f".format(report.optDouble("gpuExecutionP99Ms"))} ms · max ${"%.3f".format(report.optDouble("gpuExecutionMaxMs"))} ms · samples ${report.optInt("gpuTimestampSamples")} · timestamps ${if(report.optBoolean("gpuTimestampSupported"))"supported" else "unavailable"}\nFence wait P50/P95/P99: ${"%.3f".format(report.optDouble("fenceWaitP50Ms"))}/${"%.3f".format(report.optDouble("fenceWaitP95Ms"))}/${"%.3f".format(report.optDouble("fenceWaitP99Ms"))} ms\nImage acquire P50/P95/P99: ${"%.3f".format(report.optDouble("imageAcquireP50Ms"))}/${"%.3f".format(report.optDouble("imageAcquireP95Ms"))}/${"%.3f".format(report.optDouble("imageAcquireP99Ms"))} ms\nPresent call P50/P95/P99: ${"%.3f".format(report.optDouble("presentCallP50Ms"))}/${"%.3f".format(report.optDouble("presentCallP95Ms"))}/${"%.3f".format(report.optDouble("presentCallP99Ms"))} ms"
   }
  }
 }
 override fun surfaceCreated(holder:SurfaceHolder){activeSurface=holder.surface;surfaceWidth=holder.surfaceFrame.width();surfaceHeight=holder.surfaceFrame.height()}
 override fun surfaceChanged(holder:SurfaceHolder,format:Int,width:Int,height:Int){activeSurface=holder.surface;surfaceWidth=width;surfaceHeight=height}
 override fun surfaceDestroyed(holder:SurfaceHolder){activeSurface=null;surfaceWidth=0;surfaceHeight=0;if(presentationRunning)NativeVulkanProbe.stopSurface()}
 override fun onDestroy(){if(presentationRunning)NativeVulkanProbe.stopSurface();monitor.removeCallbacks(monitorTask);durationStopper?.let{monitor.removeCallbacks(it)};super.onDestroy()}
}
