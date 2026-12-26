package org.peanuts.atmosphere
import android.app.Activity
import android.app.ActivityManager
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.os.BatteryManager
import android.os.Bundle
import android.os.PowerManager
import android.os.Handler
import android.os.Looper
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.provider.Settings
import android.net.Uri
import android.graphics.Typeface
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.hardware.input.InputManager
import android.widget.FrameLayout
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import java.io.ByteArrayOutputStream
import org.json.JSONObject
import org.json.JSONArray
import android.text.Editable
import android.text.TextWatcher
import org.peanuts.atmosphere.graphics.NativeVulkanProbe
import org.peanuts.atmosphere.presentation.PresentModeBenchmarkPlan
import org.peanuts.atmosphere.runtime.AndroidHostProfile
import org.peanuts.atmosphere.runtime.AndroidCpuAffinity
import org.peanuts.atmosphere.runtime.OperationGeneration
import org.peanuts.atmosphere.runtime.RuntimeCapability
import org.peanuts.atmosphere.runtime.RuntimeReadiness
import org.peanuts.atmosphere.ui.GameLibraryItem
import org.peanuts.atmosphere.ui.GameUpdateOption
import org.peanuts.atmosphere.ui.GameLibraryStore
import org.peanuts.atmosphere.ui.SwitchHomeActions
import org.peanuts.atmosphere.ui.SwitchHomeState
import org.peanuts.atmosphere.ui.SwitchHomeView
import kotlin.concurrent.thread
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.UUID

class MainActivity : Activity(), SurfaceHolder.Callback {
 private var switchHomeView: SwitchHomeView? = null
 private var switchDeviceSummary: String = ""
 private val switchRefreshPending = AtomicBoolean(false)
 private val zstdRecompressionScheduled = AtomicBoolean(false)
 private var switchDisplaySize: String = ""
 @Volatile private var gameLibraryTreeUri: Uri? = null
 @Volatile private var updateLibraryTreeUri: Uri? = null
 @Volatile private var selectedUpdatePackageUri: Uri? = null
 @Volatile private var selectedDlcPackageUris: List<String> = emptyList()
 @Volatile private var dlcLibraryTreeUri: Uri? = null
 @Volatile private var selectedModFolderUri: Uri? = null
 @Volatile private var selectedModFolderTitleId: String = ""
 @Volatile private var pendingModFolderTitleId: String = ""
 @Volatile private var selectedCheatFileUri: Uri? = null
 @Volatile private var selectedCheatFileTitleId: String = ""
 @Volatile private var pendingCheatFileTitleId: String = ""
 @Volatile private var gameFolderLabel: String = ""
 @Volatile private var folderGames: List<GameLibraryItem> = emptyList()
 @Volatile private var selectedPackageDisplayName: String = ""
 @Volatile private var selectedPackageSizeBytes: Long = 0L
 @Volatile private var audioMutedPref: Boolean = false
 @Volatile private var touchControlsPref: Boolean = true
 @Volatile private var exportLogStatus: String = ""
 @Volatile private var latestSettingsTestSummary: String = ""
 @Volatile private var updatesDlcSummary: String = "No updates or DLC detected yet."
 private var lastMainHatX: Int = 0
 private var lastMainHatY: Int = 0
 private lateinit var presentationStatus: TextView
 private lateinit var externalElfStatus: TextView
 private lateinit var elfLifecycleStatus: TextView
 private lateinit var elfLifecycleButton: Button
 private lateinit var saveBuiltInElfLifecycleButton: Button
 private lateinit var elfRobustnessStatus: TextView
 private lateinit var processStateStatus: TextView
 private lateinit var processorReuseStatus: TextView
 private lateinit var memoryFaultStatus: TextView
 private lateinit var memoryTransferStatus: TextView
 private lateinit var memoryAllocationStatus: TextView
 private lateinit var memoryIsolationStatus: TextView
 private lateinit var memoryIntegrationStatus: TextView
 private lateinit var guestThreadsStatus: TextView
 private lateinit var synchronizationStatus: TextView
 private lateinit var exclusiveMonitorStatus: TextView
 private lateinit var cpuMemoryHorizonSuiteStatus: TextView
 @Volatile private var cpuMemoryHorizonSuiteRunning=false
 @Volatile private var latestCpuMemoryHorizonSuiteJson=""
 @Volatile private var lastSelectedElfBytes: ByteArray? = null
 @Volatile private var collectingUnifiedTestInputs=false
 @Volatile private var skipSavedKeysForUnifiedRun=false
 @Volatile private var skipSavedPackageForUnifiedRun=false
 @Volatile private var unifiedSuiteCancelRequested=false
 @Volatile private var latestUnifiedDiagnosticJson=""
 private lateinit var unifiedStatus:TextView
 private lateinit var unifiedInputStatus:TextView
 private lateinit var unifiedRunButton:Button
 private lateinit var unifiedFilesButton:Button
 private lateinit var unifiedExportButton:Button
 private lateinit var unifiedCancelButton:Button
 @Volatile private var latestBuiltInElfLifecycleJson: String = ""
 @Volatile private var selectedPackageUri: Uri? = null
 @Volatile private var selectedPackageFormat: String = "unknown"
 private val packageSelectionGeneration=OperationGeneration()
 private val ncaDecryptRequestGeneration=OperationGeneration()
 @Volatile private var contentVerificationCancelFlag:AtomicBoolean?=null
 private lateinit var cancelContentVerificationButton:Button
 @Volatile private var packageRestorePermissionLost=false
 @Volatile private var selectedHeaderKeysUri: Uri? = null
 @Volatile private var selectedTitleKeysUri: Uri? = null
 @Volatile private var selectedTurnipLibraryName: String = ""
 @Volatile private var headerKeysRestorePermissionLost=false
 @Volatile private var authenticatedTitleSessionHandle=0L
 @Volatile private var activeTitleSessionTitleId:String=""
 @Volatile private var authenticatedTitleSessionStopRequested=false
 @Volatile private var authenticatedTitleSessionWorker:Thread?=null
 private var titleInputManager:InputManager?=null
 private val titleInputDeviceListener=object:InputManager.InputDeviceListener{
  override fun onInputDeviceAdded(deviceId:Int){}
  override fun onInputDeviceChanged(deviceId:Int){}
  override fun onInputDeviceRemoved(deviceId:Int){
   val handle=authenticatedTitleSessionHandle
   if(handle>0L&&NativeVulkanProbe.isLoaded){
    runCatching{NativeVulkanProbe.removeAuthenticatedTitleHidInputDevice(handle,deviceId)}
   }
  }
 }
 private lateinit var authenticatedTitleSessionStatus:TextView
 private lateinit var authenticatedTitleSessionStartButton:Button
 private lateinit var authenticatedTitleSessionStopButton:Button
 private lateinit var titleKeysSelectionStatus:TextView
 private lateinit var turnipDriverStatus:TextView
 private lateinit var packageSelectionStatus: TextView
 private lateinit var headerKeysSelectionStatus: TextView
 private lateinit var liveStats: TextView
 private var vulkanDiagnosticJson: String = ""
 private var latestBenchmarkJson: String = ""
 private lateinit var saveBenchmarkButton: Button
 private var latestRetirementJson: String = ""
 private lateinit var saveRetirementButton: Button
 private var latestInFlightSurfaceDestroyJson: String = ""
 private lateinit var saveInFlightSurfaceDestroyButton: Button
 private var latestActivityLifecycleJson: String = ""
 private lateinit var saveActivityLifecycleButton: Button
 private lateinit var activityDestructionNegativeStatus:TextView
 private lateinit var saveActivityDestructionNegativeButton:Button
 private var latestActivityDestructionNegativeJson:String=""
 private lateinit var phase093hStatus:TextView
 private lateinit var phase093hStartButton:Button
 private lateinit var phase093hArmButton:Button
 private lateinit var savePhase093hButton:Button
 private var latestPhase093hJson:String=""
 private val phase093hActivityInstanceToken=UUID.randomUUID().toString()
 @Volatile private var phase093hProcessDeathArmed=false
 @Volatile private var phase093hAuditWorkerStarted=false
 @Volatile private var phase093hAuditWorkerReturned=false
 private var phase093hAuditWorker:Thread?=null
 private var phase093hAuditLatch:CountDownLatch?=null
 @Volatile private var phase093gNegativeTestActive=false
 @Volatile private var phase093gLatchesReleasedByOnDestroy=false
 @Volatile private var phase093gRecreateRequestedAtEpochMs=0L
 @Volatile private var phase093gOnDestroyObservedAtEpochMs=0L
 @Volatile private var phase093gLatchesReleasedAtEpochMs=0L
 @Volatile private var phase093gChangingConfigurationsAtDestroy=false
 private var phase093gReportPollAttempts=0
 private val phase093gReportPoll=object:Runnable{
  override fun run(){
   val prefs=getSharedPreferences(PHASE093G_PREFS,MODE_PRIVATE)
   val reportJson=prefs.getString(PHASE093G_REPORT_KEY,"").orEmpty()
   if(reportJson.isNotBlank()){
    applyActivityDestructionNegativeReport(reportJson)
   }else if(prefs.getBoolean(PHASE093G_PENDING_KEY,false)&&phase093gReportPollAttempts<100){
    phase093gReportPollAttempts++
    monitor.postDelayed(this,100L)
   }else{
    activityDestructionNegativeStatus.text=if(prefs.getBoolean(PHASE093G_PENDING_KEY,false))
     "Negative-control report is still pending. Do not start another diagnostic."
     else "No Activity-destruction negative-control report is available."
   }
  }
 }
 @Volatile private var automationRunning=false
 @Volatile private var fullDiagnosticSuiteRunning=false
 @Volatile private var latestFullDiagnosticSuiteJson=""
 @Volatile private var automationCancelRequested=false
 @Volatile private var presentationRunning=false
 @Volatile private var selectedMinutes=5
 @Volatile private var selectedPresentMode=0 // 0=FIFO, 1=MAILBOX
 @Volatile private var selectedImageCount=0 // 0=automatic, otherwise requested count
 @Volatile private var selectedRefreshRateHz=60
 private var preferredDisplayModeId=0
 private var supportedRefreshRatesHz:List<Float> = emptyList()
 @Volatile private var maxThermalStatus=PowerManager.THERMAL_STATUS_NONE
 @Volatile private var activeSurface:Surface?=null
 @Volatile private var surfaceWidth=0
 @Volatile private var surfaceHeight=0
 @Volatile private var surfaceView:SurfaceView?=null
 private lateinit var surfaceContainer:FrameLayout
 @Volatile private var surfaceLifecycleStressRunning=false
 @Volatile private var expectedSurfaceCreatedHolder:SurfaceHolder?=null
 @Volatile private var expectedSurfaceCreatedLatch:CountDownLatch?=null
 @Volatile private var expectedSurfaceDestroyedHolder:SurfaceHolder?=null
 @Volatile private var expectedSurfaceDestroyedLatch:CountDownLatch?=null
 @Volatile private var phase093eActive=false
 @Volatile private var phase093eRendererActive=false
 @Volatile private var phase093eStopRequestedBySurfaceDestroyed=false
 @Volatile private var phase091jRunning=false
 @Volatile private var phase091jAwaitingBackground=false
 @Volatile private var phase091jInBackground=false
 @Volatile private var phase091jPauseEvents=0
 @Volatile private var phase091jStopEvents=0
 @Volatile private var phase091jStartEvents=0
 @Volatile private var phase091jResumeEvents=0
 @Volatile private var phase091jSurfaceGeneration=0
 @Volatile private var phase091jSurfaceDestroyedDuringPause=0
 @Volatile private var phase091jActivityDestroyedDuringTest=false
 @Volatile private var phase091jLifecycleSequence=0
 @Volatile private var phase091jPauseSequence=0
 @Volatile private var phase091jStopSequence=0
 @Volatile private var phase091jStartSequence=0
 @Volatile private var phase091jResumeSequence=0
 @Volatile private var phase091jPauseLatch:CountDownLatch?=null
 @Volatile private var phase091jStopLatch:CountDownLatch?=null
 @Volatile private var phase091jStartLatch:CountDownLatch?=null
 @Volatile private var phase091jResumeLatch:CountDownLatch?=null
 @Volatile private var phase091kActive=false
 @Volatile private var phase091kPendingRecreate=false
 @Volatile private var phase091kAwaitingSurface=false
 @Volatile private var phase091kSessionRunning=false
 @Volatile private var phase091kCurrentActivityRestored=false
 @Volatile private var phase091kStartCountedThisActivity=false
 @Volatile private var phase091kResumeCountedThisActivity=false
 @Volatile private var phase091kSurfaceCreatedThisActivity=false
 @Volatile private var phase091kSurfaceChangedThisActivity=false
 @Volatile private var phase091kBootstrapFailure=""
 @Volatile private var phase091kProcessId=0
 @Volatile private var phase091kRecreateRequests=0
 @Volatile private var phase091kRecreatedActivities=0
 @Volatile private var phase091kPauseCallbacks=0
 @Volatile private var phase091kStopCallbacks=0
 @Volatile private var phase091kDestroyCallbacks=0
 @Volatile private var phase091kStartCallbacks=0
 @Volatile private var phase091kResumeCallbacks=0
 @Volatile private var phase091kSurfaceCreatedCallbacks=0
 @Volatile private var phase091kSurfaceChangedCallbacks=0
 @Volatile private var phase091kSessionsCompleted=0
 @Volatile private var phase091kPresentRequests=0L
 @Volatile private var phase091kVkErrors=0L
 @Volatile private var phase091kBaselineInstancesCreated=0L
 @Volatile private var phase091kBaselineInstancesDestroyed=0L
 @Volatile private var phase091kBaselineDevicesCreated=0L
 @Volatile private var phase091kBaselineDevicesDestroyed=0L
 @Volatile private var phase091kBaselineWindowsAcquired=0L
 @Volatile private var phase091kBaselineWindowsReleased=0L
 @Volatile private var phase091kBaselineCleanupFailures=0L
 @Volatile private var phase091kStatus:TextView?=null
 @Volatile private var phase091kButton:Button?=null
 @Volatile private var phase091lActive=false
 @Volatile private var phase091lStage="IDLE"
 @Volatile private var phase091lRunId=""
 @Volatile private var phase091lProcessDeaths=0
 @Volatile private var phase091lSessionsCompleted=0
 @Volatile private var phase091lTotalPresentRequests=0L
 @Volatile private var phase091lTotalVkErrors=0L
 @Volatile private var phase091lLastPid=0
 @Volatile private var phase091lLastToken=""
 @Volatile private var phase091lCurrentPid=0
 @Volatile private var phase091lCurrentToken=""
 @Volatile private var phase091lSurfaceCreatedThisProcess=false
 @Volatile private var phase091lSurfaceChangedThisProcess=false
 @Volatile private var phase091lAwaitingSurface=false
 @Volatile private var phase091lCurrentBaseline=JSONObject()
 @Volatile private var phase091lSessionRecords=JSONArray()
 @Volatile private var phase091lBootstrapFailure=""
 @Volatile private var phase091lStartedAtEpochMs=0L
 @Volatile private var phase091lAppInfoSettingsOpened=false
 @Volatile private var phase091lAppInfoOpenedCount=0
 @Volatile private var latestPhase091lJson=""
 @Volatile private var phase091lStatus:TextView?=null
 @Volatile private var phase091lStartButton:Button?=null
 @Volatile private var phase091lArmButton:Button?=null
 @Volatile private var phase091lAppInfoButton:Button?=null
 @Volatile private var phase091lSaveButton:Button?=null

 @Volatile private var phase091mActive=false
 @Volatile private var phase091mStage="IDLE"
 @Volatile private var phase091mAwaitingSurface=false
 @Volatile private var phase091mSurfaceCreated=false
 @Volatile private var phase091mSurfaceChanged=false
 @Volatile private var phase091mKillIssued=false
 @Volatile private var phase091mRunId=""
 @Volatile private var phase091mOldPid=0
 @Volatile private var phase091mOldToken=""
 @Volatile private var phase091mPresentRequestsAtKill=0L
 @Volatile private var phase091mPendingAtKill=0L
 @Volatile private var phase091mRecoveryBaseline=JSONObject()
 @Volatile private var phase091mBootstrapFailure=""
 @Volatile private var phase091mStartedAtEpochMs=0L
 @Volatile private var phase091mFenceSampleAgeAtCheckpointMs=-1L
 @Volatile private var phase091mRecoveryPid=0
 @Volatile private var phase091mRecoveryToken=""
 @Volatile private var phase091mExitInfo=JSONObject()
 @Volatile private var latestPhase091mJson=""
 @Volatile private var phase091mStatus:TextView?=null
 @Volatile private var phase091mStartButton:Button?=null
 @Volatile private var phase091mSaveButton:Button?=null
 private val phase091mSurfaceTimeout=Runnable{
  if(phase091mActive&&phase091mAwaitingSurface)failPhase091m("surfaceReadyTimeout","No valid SurfaceView callbacks arrived after the in-flight process kill.")
 }
 private val phase091lSurfaceTimeout=Runnable{
  if(phase091lActive&&phase091lAwaitingSurface)failPhase091l("surfaceReadyTimeout","No valid SurfaceView surface arrived after the new process launch.")
 }
 private val phase091kSurfaceTimeout=Runnable{
  if(phase091kActive&&phase091kAwaitingSurface)failPhase091k("surfaceReadyTimeout","No valid SurfaceView surface arrived after Activity recreation.")
 }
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
    liveStats.text="Elapsed: ${stats.optLong("elapsedMs")/1000}s / ${if(automationRunning) "automated run" else "${selectedMinutes*60}s"}\nPresent requests: ${stats.optLong("presentRequestsSubmitted")} · Vulkan errors: ${stats.optLong("vkErrors")}\nThermal: $label · max: $maxThermalStatus · VkResult: ${stats.optInt("lastVkResult")}"
    if(thermal>=PowerManager.THERMAL_STATUS_SEVERE){
     presentationStatus.text="Severe thermal status. Stopping safely."
     if(phase091lActive)cancelPhase091l()
     else if(phase091kActive)cancelPhase091k()
     else if(phase091jRunning)cancelPhase091j()
     else{automationCancelRequested=true;NativeVulkanProbe.stopSurface()}
    }
   }catch(_:Exception){liveStats.text="Live diagnostics unavailable."}
   monitor.postDelayed(this,1000)
  }
 }

 private fun runCpuMemoryHorizonRegressionSuite(
  runButton:Button,
  saveButton:Button,
  copyButton:Button,
  status:TextView
 ){
  if(cpuMemoryHorizonSuiteRunning)return
  if(fullDiagnosticSuiteRunning||automationRunning||presentationRunning||surfaceLifecycleStressRunning||
     phase091jRunning||phase091kActive||phase091lActive||phase091mActive||phase093eActive||
     phase093gNegativeTestActive||phase093hProcessDeathArmed){
   status.text="Cannot start while another diagnostic, presentation or lifecycle test is active."
   return
  }
  if(!NativeVulkanProbe.isLoaded){
   status.text="FAILED · native runtime library is not loaded: ${NativeVulkanProbe.loadFailure ?: "no loader error captured"}. No tests were started."
   return
  }
  val battery=getSystemService(BATTERY_SERVICE) as? BatteryManager
  val batteryPercent=battery?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)?:-1
  val charging=battery?.isCharging==true
  if(batteryPercent in 0..19&&!charging){
   status.text="Paused · battery is "+batteryPercent+"%. Charge or connect power before running this suite."
   return
  }

  // These tests share native CPU/process/service registries and guest-memory
  // budgets. They execute sequentially to avoid cross-test interference.
  val checks:List<Pair<String,()->String>> = listOf(
   "Phase 0.63A · production guest CPU smoke" to {NativeVulkanProbe.guestRuntimeSmokeReport()},
   "Phase 0.63A · built-in controlled ELF lifecycle · 100 cycles" to {NativeVulkanProbe.runGuestElfLifecycleBuiltIn()},
   "Phase 0.65 · ELF loader invalid-input robustness" to {NativeVulkanProbe.runGuestElfLoaderRobustness()},
   "Phase 0.73 · process-state robustness · 64 cycles" to {NativeVulkanProbe.runGuestProcessStateRobustness()},
   "Phase 0.74 · processor-slot reuse · 128 cycles" to {NativeVulkanProbe.runGuestProcessorSlotReuse()},
   "Phase 0.75 · guest memory fault diagnostics" to {NativeVulkanProbe.runGuestMemoryFaultDiagnostics()},
   "Phase 0.76 · cross-region memory atomicity" to {NativeVulkanProbe.runGuestMemoryTransferAtomicity()},
   "Phase 0.77 · memory allocation recovery · 64 cycles" to {NativeVulkanProbe.runGuestMemoryAllocationRecovery()},
   "Guest memory isolation · 64 cycles" to {NativeVulkanProbe.runGuestMemoryIsolation()},
   "ELF guest-process memory integration" to {NativeVulkanProbe.runGuestProcessMemoryIntegration()},
   "Phase 3.21 · Rust persistent process/thread/memory lifecycle" to {NativeVulkanProbe.runRustGuestProcessRuntimeSmokeTest()},
   "Phase 1.03 · cooperative round-robin scheduler · 3 threads" to {NativeVulkanProbe.runCooperativeGuestThreads()},
   "Guest synchronization · mutex, condition and atomics" to {NativeVulkanProbe.runCooperativeSynchronization()},
   "ARM64 exclusive monitor · LDAXR/STLXR" to {NativeVulkanProbe.runA64ExclusiveMonitorTest()},
   "Phase 0.99 · A57 exclusive reservation granule audit" to {NativeVulkanProbe.runA64ExclusiveReservationAudit()},
   "Phase 1.00 · A64 memory barrier audit" to {NativeVulkanProbe.runA64BarrierAudit()},
   "Phase 1.02 · A64 barrier option matrix" to {NativeVulkanProbe.runA64BarrierOptionMatrixAudit()},
   "Phase 0.80 · verified ExitThread SVC integration" to {NativeVulkanProbe.runGuestSvcIntegration()},
   "Phase 1.04 · scheduler and SVC handoff" to {NativeVulkanProbe.runGuestSvcRobustness()},
   "Phase 1.05 · block, wake and re-admission" to {NativeVulkanProbe.runGuestSchedulerBlockWake()},
   "Phase 1.06 · synchronization-driven scheduler handoff" to {NativeVulkanProbe.runGuestSchedulerSyncHandoff()},
   "Phase 1.70 · multi-thread service IPC and TLS lifecycle" to {NativeVulkanProbe.runGuestServiceIpcIntegration()},
   "Phase 1.75 · production executor service IPC device regression" to {NativeVulkanProbe.runGuestServiceIpcProductionRegression()}
  )

  cpuMemoryHorizonSuiteRunning=true
  latestCpuMemoryHorizonSuiteJson=""
  runButton.isEnabled=false
  saveButton.isEnabled=false
  copyButton.isEnabled=false
  status.text="Starting CPU + memory + Horizon regression suite · "+checks.size+" sequential tests. Keep the app open; severe thermal status stops remaining tests."

  thread(name="Peanuts-CPU-Memory-Horizon-Suite"){
   val startedAt=System.currentTimeMillis()
   val results=JSONArray()
   var passed=0
   var failed=0
   var skippedForThermal=0
   var stoppedForThermal=false
   var peakThermalStatus=PowerManager.THERMAL_STATUS_NONE
   var runnerError=""
   try{
    for(index in checks.indices){
     if(stoppedForThermal){
      results.put(JSONObject()
       .put("name",checks[index].first)
       .put("status","SKIPPED_THERMAL")
       .put("elapsedMs",0)
       .put("report",JSONObject().put("ok",false).put("detail","Skipped after Android reported severe thermal status.")))
      skippedForThermal++
      continue
     }
     val check=checks[index]
     runOnUiThread{
      status.text="CPU + MEMORY + HORIZON · "+(index+1)+"/"+checks.size+
       "\n"+check.first+"\nPassed: "+passed+" · Failed: "+failed+" · Keep the app in the foreground."
     }
     val testStartedAt=System.currentTimeMillis()
     val result=try{JSONObject(check.second.invoke())}
     catch(error:Throwable){
      JSONObject().put("ok",false).put("stage","test-exception")
       .put("detail",error.message?:error.javaClass.simpleName)
       .put("exceptionClass",error.javaClass.name)
     }
     val ok=result.optBoolean("ok",false)
     results.put(JSONObject()
      .put("name",check.first)
      .put("status",if(ok)"PASS" else "FAIL")
      .put("elapsedMs",System.currentTimeMillis()-testStartedAt)
      .put("report",result))
     if(ok)passed++ else failed++

     val powerManager=getSystemService(POWER_SERVICE) as? PowerManager
     val thermal=if(android.os.Build.VERSION.SDK_INT>=29)
      powerManager?.currentThermalStatus?:PowerManager.THERMAL_STATUS_NONE
     else PowerManager.THERMAL_STATUS_NONE
     peakThermalStatus=maxOf(peakThermalStatus,thermal)
     if(thermal>=PowerManager.THERMAL_STATUS_SEVERE)stoppedForThermal=true
     try{Thread.sleep(125L)}catch(_:InterruptedException){
      Thread.currentThread().interrupt()
      runnerError="Suite worker interrupted between tests."
      stoppedForThermal=true
     }
    }
   }catch(error:Throwable){
    runnerError=error.message?:error.javaClass.simpleName
   }

   val finishedAt=System.currentTimeMillis()
   val notIncluded=JSONArray()
    .put("Vulkan rendering, Maxwell graphics submission and buffer-cache rendering checks; use the separate full device diagnostics suite.")
    .put("NSP/XCI selection, NCA header decryption and package inspection; these require selected documents.")
    .put("Activity recreation, force-stop/process-death and live SurfaceView interruption tests; these require separate user-driven lifecycle runs.")
    .put("Dynamic linking, NRO/NSO, complete Horizon ABI and commercial game execution; not established by this suite.")
   val complete=failed==0&&skippedForThermal==0&&runnerError.isBlank()&&passed==checks.size
   val report=JSONObject()
    .put("schema","peanuts-atmosphere-cpu-memory-horizon-regression-v1")
    .put("suite","CPU + memory + Horizon regression suite")
    .put("executionMode","sequential")
    .put("failurePolicy","Continue after individual failures for diagnostics; skip remaining tests after severe thermal status; do not overlap another lifecycle or presentation diagnostic.")
    .put("startedAtEpochMs",startedAt)
    .put("finishedAtEpochMs",finishedAt)
    .put("durationMs",finishedAt-startedAt)
    .put("appVersion",BuildConfig.VERSION_NAME)
    .put("appVersionCode",BuildConfig.VERSION_CODE)
    .put("deviceManufacturer",android.os.Build.MANUFACTURER)
    .put("deviceModel",android.os.Build.MODEL)
    .put("device",android.os.Build.DEVICE)
    .put("androidRelease",android.os.Build.VERSION.RELEASE.orEmpty())
    .put("apiLevel",android.os.Build.VERSION.SDK_INT)
    .put("supportedAbis",JSONArray(android.os.Build.SUPPORTED_ABIS.toList()))
    .put("batteryPercentAtStart",batteryPercent)
    .put("chargingAtStart",charging)
    .put("peakThermalStatus",peakThermalStatus)
    .put("totalTests",checks.size)
    .put("testsRecorded",results.length())
    .put("passed",passed)
    .put("failed",failed)
    .put("skippedForThermal",skippedForThermal)
    .put("stoppedForThermal",stoppedForThermal)
    .put("runnerError",runnerError)
    .put("ok",complete)
    .put("notIncluded",notIncluded)
    .put("results",results)

   val summary=StringBuilder()
    .append(if(complete)"COMPLETE · " else "FINISHED WITH ISSUES · ")
    .append(passed).append(" passed · ")
    .append(failed).append(" failed · ")
    .append(skippedForThermal).append(" skipped · ")
    .append(checks.size).append(" tests")
   if(stoppedForThermal)summary.append("\nStopped safely at severe thermal status.")
   if(runnerError.isNotBlank())summary.append("\nRunner error: ").append(runnerError)
   for(index in 0 until results.length()){
    val item=results.optJSONObject(index)?:continue
    summary.append("\n").append(item.optString("status")).append(" · ").append(item.optString("name"))
    val detail=item.optJSONObject("report")?.optString("detail").orEmpty()
    if(item.optString("status")=="FAIL"&&detail.isNotBlank())summary.append(" · ").append(detail)
   }
   runOnUiThread{
    latestCpuMemoryHorizonSuiteJson=report.toString(2)
    status.text=summary.toString()
    saveButton.isEnabled=true
    copyButton.isEnabled=true
    runButton.isEnabled=true
    cpuMemoryHorizonSuiteRunning=false
   }
  }
 }

 private fun runCompleteDiagnosticSuite(
  runButton:Button,
  status:TextView,
  exportButton:Button
 ) {
  if(fullDiagnosticSuiteRunning||cpuMemoryHorizonSuiteRunning)return
  if(presentationRunning||surfaceLifecycleStressRunning||phase091jRunning||
     phase091kActive||phase091lActive||phase091mActive||phase093eActive||
     phase093gNegativeTestActive||phase093hProcessDeathArmed){
   status.text="Cannot start while a presentation or lifecycle diagnostic is active."
   return
  }
  val hostMemoryInfo=ActivityManager.MemoryInfo()
  (getSystemService(ACTIVITY_SERVICE) as? ActivityManager)?.getMemoryInfo(hostMemoryInfo)
  val hostProfile=AndroidHostProfile.collect(this)
  val packageUri=selectedPackageUri
  val keysUri=selectedHeaderKeysUri
  val titleKeysUri=selectedTitleKeysUri
  val turnipActive=selectedTurnipLibraryName.isNotBlank()

  fullDiagnosticSuiteRunning=true
  unifiedSuiteCancelRequested=false
  latestFullDiagnosticSuiteJson=""
  latestUnifiedDiagnosticJson=""
  runButton.isEnabled=false
  exportButton.isEnabled=false
  unifiedCancelButton.visibility=android.view.View.GONE
  status.text="Running Gameplay Readiness Check (All-in-One)…"

  thread(name="Peanuts-Gameplay-Readiness-Check"){
   val startedAt=System.currentTimeMillis()
   val stages=JSONArray()
   var allRequiredPassed=true
   var runnerError=""

   fun runSubcheck(name:String,fn:()->String):JSONObject{
    val t0=System.currentTimeMillis()
    val raw=try{JSONObject(fn())}catch(error:Throwable){
     JSONObject().put("ok",false).put("stage","exception")
      .put("detail",error.message?:error.javaClass.simpleName)
    }
    return JSONObject()
     .put("name",name)
     .put("ok",raw.optBoolean("ok",false))
     .put("elapsedMs",System.currentTimeMillis()-t0)
     .put("report",raw)
   }

   fun recordStage(stageName:String,stageStart:Long,ok:Boolean,statusLabel:String,detail:String,subchecks:JSONArray){
    stages.put(JSONObject()
     .put("name",stageName)
     .put("status",statusLabel)
     .put("ok",ok)
     .put("elapsedMs",System.currentTimeMillis()-stageStart)
     .put("detail",detail)
     .put("checks",subchecks))
    if(statusLabel=="FAIL"||statusLabel=="BLOCKED")allRequiredPassed=false
   }

   try{
    if(!NativeVulkanProbe.isLoaded){
     val detail=NativeVulkanProbe.loadFailure?:"Native library loader failed without a captured message."
     recordStage("Rust Core & Dynarmic CPU",startedAt,false,"BLOCKED",detail,JSONArray())
     recordStage("Kernel & Memory",startedAt,false,"BLOCKED",detail,JSONArray())
     recordStage("Vulkan GPU (Adreno/Turnip)",startedAt,false,"BLOCKED",detail,JSONArray())
     recordStage("Title & Crypto Pipeline",startedAt,false,"BLOCKED",detail,JSONArray())
    }else{
     // Stage 1: Rust Core & Dynarmic CPU (ABI + A64 exec + SVC dispatch)
     runOnUiThread{status.text="Gameplay Readiness Check (1/4) · Rust Core & Dynarmic CPU…"}
     run{
      val s0=System.currentTimeMillis()
      val subs=JSONArray()
      val abi=runSubcheck("Rust Core ABI self-check"){NativeVulkanProbe.getRustCoreStatus()}
      val cpu=runSubcheck("Dynarmic A64 execution smoke"){NativeVulkanProbe.guestRuntimeSmokeReport()}
      val svc=runSubcheck("SVC dispatch (ExitThread / SendSyncRequest)"){NativeVulkanProbe.runGuestSvcIntegration()}
      subs.put(abi).put(cpu).put(svc)
      val ok=abi.optBoolean("ok")&&cpu.optBoolean("ok")&&svc.optBoolean("ok")
      val failDetail=listOf(abi,cpu,svc).firstOrNull{!it.optBoolean("ok")}
       ?.let{it.optString("name")+": "+it.optJSONObject("report")?.optString("detail",it.optJSONObject("report")?.optString("error","failed").orEmpty()).orEmpty()}
       ?:"ABI, A64 execution, and SVC dispatch passed."
      recordStage("Rust Core & Dynarmic CPU",s0,ok,if(ok)"PASS" else "FAIL",failDetail,subs)
     }

     // Stage 2: Kernel & Memory (guest RX/RW/stack + threads + sync/IPC)
     runOnUiThread{status.text="Gameplay Readiness Check (2/4) · Kernel & Memory…"}
     run{
      val s0=System.currentTimeMillis()
      val subs=JSONArray()
      val mem=runSubcheck("Guest address space (RX/RW/stack)"){NativeVulkanProbe.runGuestProcessMemoryIntegration()}
      val thr=runSubcheck("Cooperative thread handoff"){NativeVulkanProbe.runCooperativeGuestThreads()}
      val ipc=runSubcheck("Sync & IPC lifecycle"){NativeVulkanProbe.runGuestServiceIpcIntegration()}
      subs.put(mem).put(thr).put(ipc)
      val ok=mem.optBoolean("ok")&&thr.optBoolean("ok")&&ipc.optBoolean("ok")
      val failDetail=listOf(mem,thr,ipc).firstOrNull{!it.optBoolean("ok")}
       ?.let{it.optString("name")+": "+it.optJSONObject("report")?.optString("detail",it.optJSONObject("report")?.optString("error","failed").orEmpty()).orEmpty()}
       ?:"Guest memory mapping, threads, and sync/IPC lifecycle passed."
      recordStage("Kernel & Memory",s0,ok,if(ok)"PASS" else "FAIL",failDetail,subs)
     }

     // Stage 3: Vulkan GPU (Adreno/Turnip)
     runOnUiThread{status.text="Gameplay Readiness Check (3/4) · Vulkan GPU (Adreno/Turnip)…"}
     run{
      val s0=System.currentTimeMillis()
      val subs=JSONArray()
      val dev=if(turnipActive){
       runSubcheck("Turnip device & queue init"){
        val activeDir=java.io.File(filesDir,"turnip/active").absolutePath
        NativeVulkanProbe.queryCustomTurnip(activeDir,applicationInfo.nativeLibraryDir)
       }
      }else{
       runSubcheck("Vulkan device & queue init"){NativeVulkanProbe.run()}
      }
      val rp=runSubcheck("Offscreen render pass"){NativeVulkanProbe.render()}
      val tex=runSubcheck("Texture sampling"){NativeVulkanProbe.validateTextureSamplingReport()}
      val lease=runSubcheck("Indexed draw, buffer lease & fence retirement"){NativeVulkanProbe.runGuestBufferRendererLifecycleTest()}
      subs.put(dev).put(rp).put(tex).put(lease)
      val ok=dev.optBoolean("ok")&&rp.optBoolean("ok")&&tex.optBoolean("ok")&&lease.optBoolean("ok")
      val driverLabel=if(turnipActive)"Turnip ($selectedTurnipLibraryName)" else "System Vulkan"
      val failDetail=listOf(dev,rp,tex,lease).firstOrNull{!it.optBoolean("ok")}
       ?.let{it.optString("name")+": "+it.optJSONObject("report")?.optString("detail",it.optJSONObject("report")?.optString("error","failed").orEmpty()).orEmpty()}
       ?:"$driverLabel device, offscreen pass, indexed draw, texture sampling, and fence retirement passed."
      recordStage("Vulkan GPU (Adreno/Turnip)",s0,ok,if(ok)"PASS" else "FAIL",failDetail,subs)
     }

     // Stage 4: Title & Crypto Pipeline (fast header-only; NO multi-GB SHA-256 hashing)
     runOnUiThread{status.text="Gameplay Readiness Check (4/4) · Title & Crypto Pipeline…"}
     run{
      val s0=System.currentTimeMillis()
      val subs=JSONArray()
      if(packageUri==null||keysUri==null){
       val reason=when{
        packageUri==null&&keysUri==null->"Skipped · select a game and prod.keys in Settings to verify title boot readiness."
        packageUri==null->"Skipped · select a game package in Settings."
        else->"Skipped · select prod.keys in Settings."
       }
       recordStage("Title & Crypto Pipeline",s0,true,"SKIPPED",reason,subs)
      }else{
       val pkg=runSubcheck("PFS0/HFS0 package parse"){
        contentResolver.openFileDescriptor(packageUri,"r")?.use{descriptor->
         NativeVulkanProbe.validateSwitchPackageFileDescriptor(descriptor.fd)
        }?:JSONObject().put("ok",false).put("detail","Could not open selected game package.").toString()
       }
       subs.put(pkg)
       val fmt=normalizePackageFormat(pkg.optJSONObject("report")?.optString("format","unknown").orEmpty())
       if(!pkg.optBoolean("ok")){
        recordStage("Title & Crypto Pipeline",s0,false,"FAIL",
         pkg.optJSONObject("report")?.optString("detail","Package parse failed.").orEmpty(),subs)
       }else{
        val prodBytes=try{readBoundedKeyDocument(keysUri,1024*1024)}catch(_:Throwable){null}
        val titleBytes=if(titleKeysUri!=null)try{readBoundedKeyDocument(titleKeysUri,1024*1024)}catch(_:Throwable){null}else null
        val titleCheck=if(prodBytes==null){
         runSubcheck("CNMT + Program NCA + rights-ID key + ExeFS readiness"){
          JSONObject().put("ok",false).put("detail","Could not read prod.keys bytes.").toString()
         }
        }else{
         runSubcheck("CNMT + Program NCA + rights-ID key + ExeFS readiness"){
          contentResolver.openFileDescriptor(packageUri,"r")?.use{pkgFd->
           if(fmt=="XCI"){
            NativeVulkanProbe.verifyTitleReadinessFromXci(pkgFd.fd,prodBytes,titleBytes)
           }else{
            NativeVulkanProbe.verifyTitleReadinessFromPfs0(pkgFd.fd,prodBytes,titleBytes)
           }
          }?:JSONObject().put("ok",false).put("detail","Could not open selected game package.").toString()
         }
        }
        subs.put(titleCheck)
        val ok=titleCheck.optBoolean("ok")
        val detail=titleCheck.optJSONObject("report")?.optString("detail")
         ?.takeIf{it.isNotBlank()}
         ?:if(ok) "Authenticated CNMT, Program NCA, rights-ID/key unwrap and ExeFS main.npdm/main readiness passed without full-payload hashing."
          else titleCheck.optJSONObject("report")?.optString("detail","Title readiness failed.").orEmpty()
        recordStage("Title & Crypto Pipeline",s0,ok,if(ok)"PASS" else "FAIL",detail,subs)
       }
      }
     }
    }
   }catch(error:Throwable){
    runnerError=error.message?:error.javaClass.simpleName
    allRequiredPassed=false
   }

   val finishedAt=System.currentTimeMillis()
   val durationMs=finishedAt-startedAt
   val stageCount=stages.length()
   var passed=0
   var failed=0
   var skipped=0
   for(i in 0 until stageCount){
    when(stages.optJSONObject(i)?.optString("status")){
     "PASS"->passed++
     "SKIPPED"->skipped++
     else->failed++
    }
   }
   val ok=allRequiredPassed&&runnerError.isBlank()
   val report=JSONObject()
    .put("schema","peanuts-atmosphere-gameplay-readiness-v1")
    .put("testName","Gameplay Readiness Check (All-in-One)")
    .put("startedAtEpochMs",startedAt)
    .put("finishedAtEpochMs",finishedAt)
    .put("durationMs",durationMs)
    .put("appVersion",BuildConfig.VERSION_NAME)
    .put("appVersionCode",BuildConfig.VERSION_CODE)
    .put("deviceManufacturer",android.os.Build.MANUFACTURER)
    .put("deviceModel",android.os.Build.MODEL)
    .put("device",android.os.Build.DEVICE)
    .put("androidRelease",android.os.Build.VERSION.RELEASE.orEmpty())
    .put("apiLevel",android.os.Build.VERSION.SDK_INT)
    .put("systemAvailableMemoryBytes",hostMemoryInfo.availMem)
    .put("systemTotalMemoryBytes",hostMemoryInfo.totalMem)
    .put("appMemoryClassMb",hostProfile.memoryClassMb)
    .put("nativeLibraryLoaded",NativeVulkanProbe.isLoaded)
    .put("packageSelected",packageUri!=null)
    .put("prodKeysSelected",keysUri!=null)
    .put("titleKeysSelected",titleKeysUri!=null)
    .put("turnipDriverActive",turnipActive)
    .put("passedStages",passed)
    .put("failedStages",failed)
    .put("skippedStages",skipped)
    .put("runnerError",runnerError)
    .put("ok",ok)
    .put("stages",stages)

   val summary=StringBuilder()
    .append("Gameplay Readiness Check (All-in-One) · ")
    .append(if(ok)"READY" else "FAILED")
    .append(" · ").append(durationMs).append(" ms")
    .append(" · ").append(passed).append(" pass, ").append(failed).append(" fail, ").append(skipped).append(" skipped")
   if(runnerError.isNotBlank())summary.append("\nRunner error: ").append(runnerError)
   for(i in 0 until stageCount){
    val st=stages.optJSONObject(i)?:continue
    summary.append("\n").append(st.optString("status")).append(" · ")
     .append(st.optString("name")).append(" (").append(st.optLong("elapsedMs")).append(" ms)")
    val detail=st.optString("detail")
    if(detail.isNotBlank())summary.append("\n  ").append(detail)
   }
   PeanutsLogStore.info("Gameplay Readiness Check finished: ${summary.lines().firstOrNull().orEmpty()}")
   runOnUiThread{
    latestFullDiagnosticSuiteJson=report.toString(2)
    latestUnifiedDiagnosticJson=latestFullDiagnosticSuiteJson
    latestSettingsTestSummary=summary.toString()
    status.text=summary.toString()
    exportButton.isEnabled=true
    runButton.isEnabled=true
    fullDiagnosticSuiteRunning=false
    refreshSwitchHome()
   }
  }
 }

 private fun beginUnifiedInputSelection(){
  collectingUnifiedTestInputs=true
  skipSavedKeysForUnifiedRun=false
  skipSavedPackageForUnifiedRun=false
  lastSelectedElfBytes=null
  unifiedInputStatus.text="Choose an NSP/XCI package first. Next you can select your own prod.keys and an optional homebrew ARM64 ELF."
  val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE)
   type="*/*"
   addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
  }
  try{startActivityForResult(picker,9061)}
  catch(error:Throwable){
   collectingUnifiedTestInputs=false
   unifiedInputStatus.text="Could not open package picker · "+(error.message?:error.javaClass.simpleName)
  }
 }

 private fun launchUnifiedKeysPicker(){
  val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE)
   type="*/*"
   addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
  }
  try{startActivityForResult(picker,9062)}
  catch(error:Throwable){
   unifiedInputStatus.text="Package selected. Could not open prod.keys picker · "+(error.message?:error.javaClass.simpleName)
   launchUnifiedElfPicker()
  }
 }

 private fun launchUnifiedElfPicker(){
  val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE)
   type="*/*"
   addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
  }
  try{startActivityForResult(picker,9060)}
  catch(error:Throwable){
   collectingUnifiedTestInputs=false
   finishUnifiedInputSelection()
  }
 }

 private fun finishUnifiedInputSelection(){
  collectingUnifiedTestInputs=false
  unifiedInputStatus.text="Inputs ready · NSP/XCI: "+(if(skipSavedPackageForUnifiedRun)"rejected for this run" else if(selectedPackageUri!=null)"selected" else "not selected")+
   " · prod.keys: "+(if(skipSavedKeysForUnifiedRun)"skipped for this run" else if(selectedHeaderKeysUri!=null)"selected" else "not selected")+
   " · ARM64 ELF: "+(if(lastSelectedElfBytes!=null)"selected" else "not selected")+
   ". Run the suite; unprovided inputs will be explicitly marked skipped."
 }

 private fun exportUnifiedDiagnosticReport(){
  if(latestUnifiedDiagnosticJson.isBlank()){
   unifiedStatus.text="No results yet. Run the test suite first."
   return
  }
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE)
   type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-unified-test-results-v1.json")
   addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
  }
  try{startActivityForResult(intent,9065)}
  catch(error:Throwable){
   unifiedStatus.text="Could not open result-file destination · "+(error.message?:error.javaClass.simpleName)
  }
 }

 private fun forwardTitleTouchEvent(view:SurfaceView,event:MotionEvent):Boolean{
  val handle=authenticatedTitleSessionHandle
  if(handle<=0L||!NativeVulkanProbe.isLoaded)return false
  val width=view.width
  val height=view.height
  if(width<=0||height<=0)return false
  fun updatePointer(index:Int,active:Boolean){
   runCatching{
    NativeVulkanProbe.updateAuthenticatedTitleHidTouch(
     handle,event.getPointerId(index),event.getX(index),event.getY(index),width,height,active)
   }
  }
  when(event.actionMasked){
   MotionEvent.ACTION_DOWN,MotionEvent.ACTION_POINTER_DOWN,MotionEvent.ACTION_MOVE->{
    for(index in 0 until event.pointerCount)updatePointer(index,true)
   }
   MotionEvent.ACTION_UP,MotionEvent.ACTION_POINTER_UP->{
    for(index in 0 until event.pointerCount)updatePointer(index,index!=event.actionIndex)
   }
   MotionEvent.ACTION_CANCEL->{
    runCatching{NativeVulkanProbe.clearAuthenticatedTitleHidTouches(handle)}
   }
   else->return false
  }
  return true
 }

 override fun dispatchKeyEvent(event:KeyEvent):Boolean{
  val handle=authenticatedTitleSessionHandle
  if(handle<=0L&&switchHomeView?.handleKeyEvent(event)==true)return true
  val source=event.source
  val isInputSource=
   (source and InputDevice.SOURCE_GAMEPAD)==InputDevice.SOURCE_GAMEPAD||
   (source and InputDevice.SOURCE_DPAD)==InputDevice.SOURCE_DPAD||
   (source and InputDevice.SOURCE_KEYBOARD)==InputDevice.SOURCE_KEYBOARD
  if(handle>0L&&isInputSource&&NativeVulkanProbe.isLoaded&&
    (event.action==KeyEvent.ACTION_DOWN||event.action==KeyEvent.ACTION_UP)){
   runCatching{
    NativeVulkanProbe.updateAuthenticatedTitleHidKey(
     handle,event.deviceId,event.keyCode,event.action==KeyEvent.ACTION_DOWN)
   }
  }
  return super.dispatchKeyEvent(event)
 }

 override fun dispatchGenericMotionEvent(event:MotionEvent):Boolean{
  val handle=authenticatedTitleSessionHandle
  val source=event.source
  val isControllerSource=
   (source and InputDevice.SOURCE_JOYSTICK)==InputDevice.SOURCE_JOYSTICK||
   (source and InputDevice.SOURCE_GAMEPAD)==InputDevice.SOURCE_GAMEPAD
  if(handle>0L&&isControllerSource&&NativeVulkanProbe.isLoaded&&
    event.actionMasked==MotionEvent.ACTION_MOVE){
   runCatching{
    val device=event.device
    fun selectedRange(primary:Int,fallback:Int):Pair<Int,InputDevice.MotionRange?>{
     val primaryRange=device?.getMotionRange(primary,event.source)
     return if(primaryRange!=null)primary to primaryRange
      else fallback to device?.getMotionRange(fallback,event.source)
    }
    fun stickAxis(primary:Int,fallback:Int):Float{
     val (axis,range)=selectedRange(primary,fallback)
     val raw=event.getAxisValue(axis).coerceIn(-1f,1f)
     val deadzone=(range?.flat?:0f).coerceIn(0f,0.95f)
     val magnitude=kotlin.math.abs(raw)
     return if(magnitude<=deadzone)0f
      else (if(raw<0f)-1f else 1f)*((magnitude-deadzone)/(1f-deadzone))
    }
    fun triggerAxis(primary:Int,fallback:Int):Float{
     val (axis,range)=selectedRange(primary,fallback)
     val raw=event.getAxisValue(axis)
     val minimum=range?.min?:0f
     val maximum=range?.max?:1f
     return if(!raw.isFinite()||maximum<=minimum)0f
      else ((raw-minimum)/(maximum-minimum)).coerceIn(0f,1f)
    }
    val hasRx=device?.getMotionRange(MotionEvent.AXIS_RX,event.source)!=null
    val hasRy=device?.getMotionRange(MotionEvent.AXIS_RY,event.source)!=null
    val rStickX=if(hasRx)stickAxis(MotionEvent.AXIS_RX,MotionEvent.AXIS_RX) else stickAxis(MotionEvent.AXIS_Z,MotionEvent.AXIS_Z)
    val rStickY=if(hasRy)stickAxis(MotionEvent.AXIS_RY,MotionEvent.AXIS_RY) else stickAxis(MotionEvent.AXIS_RZ,MotionEvent.AXIS_RZ)
    NativeVulkanProbe.updateAuthenticatedTitleHidAxes(
     handle,event.deviceId,
     stickAxis(MotionEvent.AXIS_X,MotionEvent.AXIS_X),
     stickAxis(MotionEvent.AXIS_Y,MotionEvent.AXIS_Y),
     rStickX,rStickY,
     triggerAxis(MotionEvent.AXIS_LTRIGGER,MotionEvent.AXIS_BRAKE),
     triggerAxis(MotionEvent.AXIS_RTRIGGER,MotionEvent.AXIS_GAS))
    val hx=when{event.getAxisValue(MotionEvent.AXIS_HAT_X)<-0.5f->-1;event.getAxisValue(MotionEvent.AXIS_HAT_X)>0.5f->1;else->0}
    val hy=when{event.getAxisValue(MotionEvent.AXIS_HAT_Y)<-0.5f->-1;event.getAxisValue(MotionEvent.AXIS_HAT_Y)>0.5f->1;else->0}
    if(hx!=lastMainHatX){
     if(lastMainHatX==-1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_LEFT,false)
     if(lastMainHatX==1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_RIGHT,false)
     if(hx==-1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_LEFT,true)
     if(hx==1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_RIGHT,true)
     lastMainHatX=hx
    }
    if(hy!=lastMainHatY){
     if(lastMainHatY==-1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_UP,false)
     if(lastMainHatY==1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_DOWN,false)
     if(hy==-1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_UP,true)
     if(hy==1)NativeVulkanProbe.updateAuthenticatedTitleHidKey(handle,event.deviceId,KeyEvent.KEYCODE_DPAD_DOWN,true)
     lastMainHatY=hy
    }
   }
   return true
  }
  return super.dispatchGenericMotionEvent(event)
 }

 override fun onCreate(savedInstanceState:Bundle?){
  super.onCreate(savedInstanceState)
  requestHighRefreshRateForUi()
  PeanutsLogStore.installCrashHandler(this)
  PeanutsLogStore.info("MainActivity.onCreate (Android ${android.os.Build.VERSION.RELEASE} API ${android.os.Build.VERSION.SDK_INT}, ${android.os.Build.MANUFACTURER} ${android.os.Build.MODEL})")
  val gamePrefs=getSharedPreferences(PeanutsGameActivity.PREFS_GAME_UI,MODE_PRIVATE)
  audioMutedPref=gamePrefs.getBoolean(PeanutsGameActivity.KEY_AUDIO_MUTED,false)
  touchControlsPref=gamePrefs.getBoolean(PeanutsGameActivity.KEY_TOUCH_CONTROLS,true)
  switchDisplaySize="${resources.displayMetrics.widthPixels}x${resources.displayMetrics.heightPixels}"
  if(android.os.Build.VERSION.SDK_INT>=android.os.Build.VERSION_CODES.P){
   runCatching{
    window.attributes=window.attributes.apply{
     layoutInDisplayCutoutMode=android.view.WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
    }
   }
  }
  titleInputManager=getSystemService(Context.INPUT_SERVICE) as? InputManager
  titleInputManager?.registerInputDeviceListener(titleInputDeviceListener,null)
  restorePhase091kState(savedInstanceState)
  restorePhase091lCheckpoint()
  restorePhase091mCheckpoint()
  val packagePrefs=getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE)
  val savedPackageUri=packagePrefs.getString(PACKAGE_SELECTION_URI_KEY,null)
  selectedPackageUri=savedPackageUri?.let{saved->
   val uri=Uri.parse(saved)
   val hasPersistedRead=contentResolver.persistedUriPermissions.any{
    it.uri==uri&&it.isReadPermission
   }
   if(hasPersistedRead)uri else{
    packagePrefs.edit().remove(PACKAGE_SELECTION_URI_KEY).apply()
    packageRestorePermissionLost=true
    null
   }
  }
  selectedHeaderKeysUri=packagePrefs.getString(HEADER_KEY_URI_KEY,null)?.let{saved->
   val uri=Uri.parse(saved)
   val hasPersistedRead=contentResolver.persistedUriPermissions.any{
    it.uri==uri&&it.isReadPermission
   }
   if(hasPersistedRead)uri else{
    packagePrefs.edit().remove(HEADER_KEY_URI_KEY).apply()
    headerKeysRestorePermissionLost=true
    null
   }
  }
  selectedTitleKeysUri=packagePrefs.getString(TITLE_KEY_URI_KEY,null)?.let{saved->
   val uri=Uri.parse(saved)
   if(contentResolver.persistedUriPermissions.any{it.uri==uri&&it.isReadPermission})uri else{
    packagePrefs.edit().remove(TITLE_KEY_URI_KEY).apply()
    null
   }
  }
  gameLibraryTreeUri=packagePrefs.getString(GAME_FOLDER_URI_KEY,null)?.let{saved->
   val uri=Uri.parse(saved)
   if(contentResolver.persistedUriPermissions.any{it.uri==uri&&it.isReadPermission})uri else{
    packagePrefs.edit().remove(GAME_FOLDER_URI_KEY).apply()
    null
   }
  }
  updateLibraryTreeUri=restoreLibraryTreeUri(packagePrefs,UPDATE_FOLDER_URI_KEY)
  dlcLibraryTreeUri=restoreLibraryTreeUri(packagePrefs,DLC_FOLDER_URI_KEY)
  // The private cache is only a fast, non-launchable presentation snapshot.
  // Tree permissions remain authoritative and the scanner re-verifies CNMT.
  if(gameLibraryTreeUri!=null||updateLibraryTreeUri!=null||dlcLibraryTreeUri!=null){
   folderGames=GameLibraryStore.load(applicationContext)
  }else{
   folderGames=emptyList()
   GameLibraryStore.clear(applicationContext)
  }
  selectedPackageUri?.let{uri->
   val meta=queryDocumentMeta(uri)
   selectedPackageDisplayName=meta.first
   selectedPackageSizeBytes=meta.second
   revalidateRestoredPackageAsync(uri)
  }
  if(gameLibraryTreeUri!=null||updateLibraryTreeUri!=null||dlcLibraryTreeUri!=null)scanGameLibraryFoldersAsync()
  selectedTurnipLibraryName=packagePrefs.getString(TURNIP_LIB_NAME_KEY,"").orEmpty()
  val activeDisplay = runCatching {
   if (android.os.Build.VERSION.SDK_INT >= 30) display
   else @Suppress("DEPRECATION") windowManager.defaultDisplay
  }.getOrNull()
  selectedRefreshRateHz=runCatching{activeDisplay?.refreshRate?.toInt()?:60}.getOrDefault(60).coerceAtLeast(1)
  supportedRefreshRatesHz=runCatching{activeDisplay?.supportedModes?.map{it.refreshRate}?.distinct()?.sorted()}.getOrNull().orEmpty()
  val density=resources.displayMetrics.density
  fun dp(v:Int)=(v*density).toInt()
  fun label(v:String,size:Float,bold:Boolean=false)=TextView(this).apply{text=v;textSize=size;setTextColor(0xFFECEFF4.toInt());if(bold)setTypeface(typeface,Typeface.BOLD);setPadding(dp(4),dp(7),dp(4),dp(7))}
  val root=LinearLayout(this).apply{orientation=LinearLayout.VERTICAL;setPadding(dp(24),dp(20),dp(24),dp(20));setBackgroundColor(0xFF101318.toInt())}
  val host=AndroidHostProfile.collect(this)
  root.addView(label("PEANUTS ATMOSPHERE",25f,true))
  root.addView(label("Android compatibility runtime · ${BuildConfig.VERSION_NAME} (code ${BuildConfig.VERSION_CODE})",14f))
  root.addView(label("HOST DEVICE",18f,true))
  root.addView(label("${host.manufacturer} / ${host.model} · Android ${host.androidRelease} (API ${host.apiLevel})",14f))
  root.addView(label("ABI: ${host.supportedAbis.joinToString()} · Java app heap class: ${host.memoryClassMb} MiB (large heap: ${host.largeMemoryClassMb} MiB)",14f))
  val mib=1024L*1024L
  val guestMemoryPlan=runCatching{
   if(NativeVulkanProbe.isLoaded) JSONObject(NativeVulkanProbe.planGuestMemory(
    host.totalMemoryBytes,host.availableMemoryBytes,host.memoryThresholdBytes,host.lowMemory,host.lowRamDevice))
   else JSONObject()
  }.getOrNull()
  val guestMemorySummary=when{
   guestMemoryPlan==null->"Rust memory planner unavailable"
   !guestMemoryPlan.optBoolean("ok")->"guest budget unavailable · "+guestMemoryPlan.optString("error","invalidMemorySample")
   else->"Guest resident backing: "+guestMemoryPlan.optLong("guestResidentBackingBudgetBytes",guestMemoryPlan.optLong("guestMemoryBudgetBytes"))/mib+" MiB · Switch ApplicationPool cap: "+guestMemoryPlan.optLong("switchApplicationPoolBytes",guestMemoryPlan.optLong("absoluteCapBytes"))/mib+" MiB · Android host reserve: "+guestMemoryPlan.optLong("hostReserveBytes")/mib+" MiB"
  }
  root.addView(label(
   "RAM: "+host.totalMemoryBytes/mib+" MiB total · "+host.availableMemoryBytes/mib+" MiB available · "+guestMemorySummary+" · Android low-memory: "+host.lowMemory+" · low-RAM device: "+host.lowRamDevice+" · low-memory threshold: "+host.memoryThresholdBytes/mib+" MiB. Rust policy only; no memory preallocated.",
   13f))


  root.addView(label("ARCHIVED DIAGNOSTICS",18f,true))
  root.addView(label("Legacy diagnostic controls are retired. Use Gameplay Readiness Check (All-in-One) from Settings.",13f))
  cpuMemoryHorizonSuiteStatus=label("Ready · CPU + memory + Horizon regression suite has not been run yet.",13f)
  root.addView(cpuMemoryHorizonSuiteStatus)
  val cpuMemoryHorizonSaveButton=Button(this).apply {
   text="SAVE CONSOLIDATED CPU + MEMORY + HORIZON JSON"
   isEnabled=false
   setOnClickListener {
    if(latestCpuMemoryHorizonSuiteJson.isBlank()){
     cpuMemoryHorizonSuiteStatus.text="No completed CPU + memory + Horizon report is available."
     return@setOnClickListener
    }
    val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="application/json"
     putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-cpu-memory-horizon-regression-v1.json")
     addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
    }
    try{startActivityForResult(intent,9064)}
    catch(error:Throwable){cpuMemoryHorizonSuiteStatus.text="Could not open JSON save location · "+(error.message?:error.javaClass.simpleName)}
   }
  }
  val cpuMemoryHorizonCopyButton=Button(this).apply {
   text="COPY CONSOLIDATED CPU + MEMORY + HORIZON JSON"
   isEnabled=false
   setOnClickListener {
    if(latestCpuMemoryHorizonSuiteJson.isBlank()){
     cpuMemoryHorizonSuiteStatus.text="No completed CPU + memory + Horizon report is available."
    }else{
     val clipboard=getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
     clipboard.setPrimaryClip(ClipData.newPlainText("Peanuts Atmosphere CPU + memory + Horizon report",latestCpuMemoryHorizonSuiteJson))
     cpuMemoryHorizonSuiteStatus.text=cpuMemoryHorizonSuiteStatus.text.toString()+"\nConsolidated JSON report copied to clipboard."
    }
   }
  }
  root.addView(label("GAMEPLAY READINESS CHECK",18f,true))
  root.addView(label("All legacy 49 diagnostic checks have been consolidated into the single fast Gameplay Readiness Check (All-in-One) button in Settings.",13f))

  root.addView(label("PACKAGE INSPECTION · NSP / XCI",20f,true))
  root.addView(label("Select an NSP or XCI. NSP files are inspected as PFS0. XCI files validate the CardHeader magic, root HFS0 digest, secure-partition HFS0 and declared secure-entry hashes. This does not verify the RSA CardHeader signature, decrypt NCAs or launch a title.",13f))
  root.addView(Button(this).apply {
   text="SELECT NSP / XCI PACKAGE · INSPECT"
   setOnClickListener {
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
    }
    startActivityForResult(picker,9061)
   }
  })
  val permissionTestPending=packagePrefs.getBoolean(PACKAGE_PERMISSION_TEST_KEY,false)
  if(permissionTestPending){
   packagePrefs.edit().remove(PACKAGE_PERMISSION_TEST_KEY).apply()
  }
  packageSelectionStatus=label(
   if(permissionTestPending&&packageRestorePermissionLost)
    "PASS · persisted document permission was revoked; stale saved package selection was detected and cleared. Select the NSP/XCI again to restore access."
   else if(packageRestorePermissionLost)
    "Previous package access expired or was revoked. Select the NSP/XCI again."
   else
    "No package selected. Choose an NSP or XCI for container inspection.",
   13f)
  root.addView(packageSelectionStatus)
  val ncaPrefixStatus=label("Phase 0.97 · encrypted NCA header-region read not run yet. This reads 0xC00 bytes (3 KiB) and does not decrypt or launch a title.",13f)
  root.addView(ncaPrefixStatus)
  root.addView(Button(this).apply {
   text="PHASE 0.97 · READ ENCRYPTED NCA HEADER REGION"
   setOnClickListener {
    val uri=selectedPackageUri
    if(uri==null){
     ncaPrefixStatus.text="Select an NSP or XCI package and pass container inspection first."
     return@setOnClickListener
    }
    isEnabled=false
    val button=this
    ncaPrefixStatus.text="Reading the fixed 0xC00-byte encrypted NCA header region through the persisted document descriptor…"
    runNcaHeaderRegionRead(uri,ncaPrefixStatus,button)
   }
  })

  root.addView(label("PHASE 2.06 · NCA HEADER DECRYPTION",18f,true))
  root.addView(label("Select your own prod.keys document. Only the 32-byte header_key entry is used, in memory, for the selected package's first NCA. The app does not save or export key bytes. This validates NCA2/NCA3 header decryption and structural fields only; RSA signature verification, section integrity, CNMT, rights, ExeFS and title launch remain separate work.",13f))
  headerKeysSelectionStatus=label(
   if(headerKeysRestorePermissionLost)
    "Saved prod.keys access expired or was revoked. Select the file again."
   else if(selectedHeaderKeysUri!=null)
    "Previously selected prod.keys document restored."
   else
    "No prod.keys selected. Choose your own prod.keys document to enable Phase 2.06.",
   13f)
  root.addView(headerKeysSelectionStatus)
  root.addView(label("AUTHENTICATED NSP / XCI TITLE SESSION",18f,true))
  root.addView(label("Loads NSP/PFS0 or XCI/HFS0 through Rust metadata-NCA/CNMT verification, Program NCA authentication, NPDM and NSO loading. Guest Vulkan presentation and complete Horizon compatibility remain separate work.",13f))
  authenticatedTitleSessionStatus=label("No title session active. Select an NSP package and prod.keys.",13f)
  root.addView(authenticatedTitleSessionStatus)
  authenticatedTitleSessionStartButton=Button(this).apply {
   text="START AUTHENTICATED NSP · CPU SESSION"
   setOnClickListener { startAuthenticatedTitleSession() }
  }
  root.addView(authenticatedTitleSessionStartButton)
  authenticatedTitleSessionStopButton=Button(this).apply {
   text="STOP AND RELEASE TITLE SESSION"
   isEnabled=false
   setOnClickListener { requestStopAuthenticatedTitleSession() }
  }
  root.addView(authenticatedTitleSessionStopButton)
  titleKeysSelectionStatus=label("No optional title.keys selected.",13f)
  root.addView(titleKeysSelectionStatus)
  root.addView(Button(this).apply {
   text="SELECT TITLE.KEYS (OPTIONAL)"
   setOnClickListener {
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }
    startActivityForResult(picker,9067)
   }
  })
  turnipDriverStatus=label(
   if(selectedTurnipLibraryName.isNotBlank())"Restoring Turnip driver ($selectedTurnipLibraryName)…"
   else "Vulkan driver: Android system default (Adreno 810). Select a Mesa Turnip .zip or .so to override for the Rust shell.",
   13f)
  root.addView(turnipDriverStatus)
  root.addView(Button(this).apply {
   text="SELECT TURNIP DRIVER (.ZIP / .SO)"
   setOnClickListener {
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }
    startActivityForResult(picker,9066)
   }
  })
  root.addView(Button(this).apply {
   text="USE SYSTEM VULKAN DRIVER"
   setOnClickListener { clearCustomTurnipSelection() }
  })
  root.addView(Button(this).apply {
   text="LAUNCH NSP IN RUST SHELL (VULKAN + AAUDIO)"
   setOnClickListener { launchAuthenticatedTitleInRustShell() }
  })
  root.addView(Button(this).apply {
   text="OPEN RUST SHELL (BRING-UP)"
   setOnClickListener {
    startActivity(Intent(this@MainActivity,android.app.NativeActivity::class.java))
   }
  })
  if(selectedTurnipLibraryName.isNotBlank()){
   restoreSavedTurnipDriver(selectedTurnipLibraryName)
  }
  root.addView(Button(this).apply {
   text="SELECT PROD.KEYS · HEADER KEY ONLY"
   setOnClickListener {
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
    }
    startActivityForResult(picker,9062)
   }
  })
  val ncaDecryptStatus=label("Phase 2.06 · encrypted NCA header decryption not run yet.",13f)
  root.addView(ncaDecryptStatus)
  root.addView(Button(this).apply {
   text="PHASE 2.06 · DECRYPT FIRST NCA HEADER"
   setOnClickListener {
    val packageUri=selectedPackageUri
    val keysUri=selectedHeaderKeysUri
    if(packageUri==null){
     ncaDecryptStatus.text="Select an NSP or XCI package and pass container inspection first."
     return@setOnClickListener
    }
    if(keysUri==null){
     ncaDecryptStatus.text="Select your prod.keys document first. No key bytes are stored by the app."
     return@setOnClickListener
    }
    isEnabled=false
    val button=this
    ncaDecryptStatus.text="Reading only header_key and the bounded 0xC00-byte NCA header region; decrypting sectors and validating structural main-header fields…"
    runNcaHeaderDecryption(packageUri,keysUri,ncaDecryptStatus,button,false)
   }
  })
  root.addView(Button(this).apply {
   text="VERIFY ALL CNMT CONTENT · STREAMING SHA-256"
   setOnClickListener {
    val packageUri=selectedPackageUri
    val keysUri=selectedHeaderKeysUri
    if(packageUri==null){
     ncaDecryptStatus.text="Select and inspect an NSP/XCI package first."
     return@setOnClickListener
    }
    if(keysUri==null){
     ncaDecryptStatus.text="Select your prod.keys document first. Key bytes are used only in memory."
     return@setOnClickListener
    }
    isEnabled=false
    val button=this
    ncaDecryptStatus.text="Verifying every CNMT-referenced NCA entry with bounded 1 MiB streaming reads. This may take time for large packages…"
    runNcaHeaderDecryption(packageUri,keysUri,ncaDecryptStatus,button,true)
   }
  })
  root.addView(Button(this).apply {
   text="CANCEL CONTENT VERIFICATION"
   isEnabled=false
   cancelContentVerificationButton=this
   setOnClickListener {
    contentVerificationCancelFlag?.set(true)
    isEnabled=false
    ncaDecryptStatus.text="Cancellation requested. Finishing the current bounded read, then releasing the package safely…"
   }
  })
  selectedPackageUri?.let{
   packageSelectionStatus.text="Restored package · it will be checked during the unified test run."
  }
  root.addView(Button(this).apply {
   text="TEST DOCUMENT PERMISSION REVOCATION + RECOVERY"
   setOnClickListener {
    val uri=selectedPackageUri
    if(uri==null){
     packageSelectionStatus.text="Select an NSP first, then run the permission-recovery test."
     return@setOnClickListener
    }
    val hasGrant=contentResolver.persistedUriPermissions.any{it.uri==uri&&it.isReadPermission}
    if(!hasGrant){
     packageSelectionStatus.text="No persisted read permission to revoke. Re-select the NSP and allow persistent access first."
     return@setOnClickListener
    }
    try {
     contentResolver.releasePersistableUriPermission(uri,Intent.FLAG_GRANT_READ_URI_PERMISSION)
     getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
      .putBoolean(PACKAGE_PERMISSION_TEST_KEY,true).apply()
     packageSelectionStatus.text="Persisted permission revoked. Restarting Activity to verify stale-selection recovery…"
     recreate()
    } catch(error:SecurityException) {
     packageSelectionStatus.text="Permission-revocation test could not revoke access · "+(error.message?: "SecurityException")
    }
   }
  })
  val cpuSmokeStatus=label("Isolated ARM64 CPU smoke app is a separate APK. Install it before launching this test.",13f)
  root.addView(Button(this).apply {
   text="OPEN ISOLATED ARM64 CPU SMOKE TEST"
   setOnClickListener {
    val launchIntent=packageManager.getLaunchIntentForPackage("org.peanuts.atmosphere.cpusmoke")
    if(launchIntent==null){
     cpuSmokeStatus.text="CPU smoke app is not installed. Install peanuts-atmosphere-a64-device-smoke APK from the latest successful workflow, then tap here again."
    }else{
     cpuSmokeStatus.text="Launching isolated Dynarmic ARM64 device test…"
     startActivity(launchIntent)
    }
   }
  })
  root.addView(cpuSmokeStatus)
  root.addView(label("PHASE 0.63A · PRODUCTION GUEST CPU RUNTIME",18f,true))
  val guestSmokeStatus=label("Native guest-runtime smoke test deferred until the screen is visible.",14f)
  root.addView(guestSmokeStatus)
  root.addView(Button(this).apply {
   text="RUN NATIVE STARTUP DIAGNOSTIC"
   setOnClickListener {
    isEnabled=false
    guestSmokeStatus.text="Running native guest-runtime smoke test…"
    thread(name="Peanuts-Guest-Smoke") {
     val result=try { JSONObject(NativeVulkanProbe.guestRuntimeSmokeReport()) }
      catch(error:Throwable) { JSONObject().put("ok",false).put("stage","guestRuntimeSmoke").put("detail",error.message?:error.javaClass.simpleName) }
     runOnUiThread {
      guestSmokeStatus.text=if(result.optBoolean("ok"))
       "PASS · native guest runtime · X0=${result.optLong("guestResult")} · PC=0x${result.optLong("guestPc").toString(16)}"
      else "FAILED · ${result.optString("stage")} · ${result.optString("detail")}"
      isEnabled=true
     }
    }
   }
  })
  root.addView(label("Dynarmic A64 is linked into peanuts_vulkan. Two source-defined Horizon SVCs (ExitThread 0x0A and ExitProcess 0x07) are mapped to bounded terminal outcomes; no commercial game loader or live Switch execution.",12f))
   val svcIntegrationStatus=label("Phase 0.80 verified Horizon ExitThread integration test not run yet.",13f)
   root.addView(Button(this).apply {
    text="PHASE 0.80 · RUN VERIFIED EXITTHREAD SVC INTEGRATION"
    setOnClickListener {
     isEnabled=false
     val button=this
     svcIntegrationStatus.text="Running controlled ELF through process executor and verified ExitThread SVC…"
     thread(name="Peanuts-SVC-Integration") {
      val report=try{JSONObject(NativeVulkanProbe.runGuestSvcIntegration())}
       catch(error:Throwable){JSONObject().put("ok",false).put("stage","svcIntegrationJNI").put("detail",error.message?:error.javaClass.simpleName)}
      runOnUiThread {
       svcIntegrationStatus.text=if(report.optBoolean("ok"))
        "PASS · ELF loaded · Dynarmic executed X0="+report.optLong("guestResult")+" · Horizon ExitThread (0x0A) dispatched · thread exited · process stopped"
       else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
       button.isEnabled=true
      }
     }
    }
   })
   root.addView(svcIntegrationStatus)
   root.addView(label("Integration diagnostic only: the controlled static ELF invokes the source-verified Horizon ExitThread SVC (0x0A). Unknown Horizon calls remain unsupported; this is not a complete Horizon ABI or parallel scheduler.",12f))
   val svcRobustnessStatus=label("Phase 1.04 scheduler-mediated SVC handoff audit not run yet.",13f)
   root.addView(Button(this).apply {
    text="PHASE 1.04 · RUN SCHEDULER + SVC HANDOFF AUDIT"
    setOnClickListener {
     isEnabled=false
     val button=this
     svcRobustnessStatus.text="Testing scheduler-selected ExitThread, handled-service requeue, ExitProcess queue cancellation and unknown-SVC fault handling…"
     thread(name="Peanuts-Phase-1.04-Scheduler-SVC") {
      val report=try{JSONObject(NativeVulkanProbe.runGuestSvcRobustness())}
       catch(error:Throwable){JSONObject().put("ok",false).put("stage","schedulerSvcJNI").put("detail",error.message?:error.javaClass.simpleName)}
      runOnUiThread {
       svcRobustnessStatus.text=if(report.optBoolean("ok"))
        "PASS · "+report.optInt("schedulerServiceHandoffs")+" scheduler SVC handoffs · "+report.optInt("exitCyclesCompleted")+"/"+report.optInt("exitCyclesRequested")+" ExitThread cycles · handled service requeued once · ExitProcess cleared queue and released JIT slots · unknown SVC faulted without resuming · duplicate dispatch blocked"
       else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("exitCyclesCompleted")+"/"+report.optInt("exitCyclesRequested")+" cycles"
       button.isEnabled=true
      }
     }
    }
   })
   root.addView(svcRobustnessStatus)
   root.addView(label("Phase 1.04 routes the controlled SVC audit through the FIFO scheduler and real GuestProcessExecutor. A synchronous Handled service is requeued only while its thread remains Ready; ExitThread is not requeued; ExitProcess empties the queue; unsupported SVCs fault closed. This remains single-host-thread cooperative execution, not a full Horizon scheduler or commercial game runtime.",12f))

   val schedulerWakeStatus=label("Phase 1.05 blocked-thread wakeup/re-admission audit not run yet.",13f)
   root.addView(Button(this).apply {
    text="PHASE 1.05 · RUN BLOCK / WAKE / RE-ADMISSION AUDIT"
    setOnClickListener {
     isEnabled=false
     val button=this
     schedulerWakeStatus.text="Testing one blocked thread while a peer runs, condition wakeup, one-time ready-queue admission, context restore and process exit while blocked…"
     thread(name="Peanuts-Phase-1.05-Blocked-Wakeup") {
      val report=try{JSONObject(NativeVulkanProbe.runGuestSchedulerBlockWake())}
       catch(error:Throwable){JSONObject().put("ok",false).put("stage","schedulerBlockWakeJNI").put("detail",error.message?:error.javaClass.simpleName)}
      runOnUiThread {
       schedulerWakeStatus.text=if(report.optBoolean("ok"))
        "PASS · peer progressed while thread blocked · condition wake re-admitted one thread · duplicate wake rejected · guest context preserved across resume · ExitProcess retired blocked and Ready threads and cleared queue"
       else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
       button.isEnabled=true
      }
     }
    }
   })
   root.addView(schedulerWakeStatus)
   root.addView(label("Phase 1.05 exercises a controlled Blocked service result, condition-domain wake event, scheduler-owned Blocked → Ready queue admission, duplicate-wakeup rejection and saved-context continuation. It also terminates a process with one blocked and one Ready peer. This is not Horizon WaitSynchronization ABI or kernel wait-queue implementation.",12f))

   val schedulerSyncStatus=label("Phase 1.06 synchronization-driven scheduler wakeup audit not run yet.",13f)
   root.addView(Button(this).apply {
    text="PHASE 1.06 · RUN SYNC-DRIVEN SCHEDULER HANDOFF AUDIT"
    setOnClickListener {
     isEnabled=false
     val button=this
     schedulerSyncStatus.text="Testing FIFO mutex handoff, condition signal with mutex reacquisition, one-time wake admission and owner-exit cleanup…"
     thread(name="Peanuts-Phase-1.06-Sync-Wakeup") {
      val report=try{JSONObject(NativeVulkanProbe.runGuestSchedulerSyncHandoff())}
       catch(error:Throwable){JSONObject().put("ok",false).put("stage","schedulerSyncHandoffJNI").put("detail",error.message?:error.javaClass.simpleName)}
      runOnUiThread {
       schedulerSyncStatus.text=if(report.optBoolean("ok"))
        "PASS · FIFO mutex owner exit woke next waiter · condition signal waited for mutex reacquisition · duplicate wake rejected · blocked guest contexts resumed · thread exit retired locks and wait state"
       else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
       button.isEnabled=true
      }
     }
    }
   })
   root.addView(schedulerSyncStatus)
   root.addView(label("Phase 1.06 connects CooperativeSyncDomain wake results to scheduler admission. It checks FIFO mutex transfer on owner exit and condition signal that remains blocked until mutex reacquisition; thread termination removes owned locks and stale waiter entries. This remains a serialized cooperative diagnostic, not Horizon WaitSynchronization ABI or a full Horizon scheduler.",12f))

   val exclusiveReservationAuditStatus=label("Phase 0.99 Tegra A57 reservation-granule audit not run yet.",13f)
   root.addView(Button(this).apply {
    text="PHASE 0.99 · RUN TEGRA A57 RESERVATION GRANULE AUDIT"
    setOnClickListener {
     isEnabled=false
     val button=this
     exclusiveReservationAuditStatus.text="Testing same-granule address conflicts, independent 64-byte granules, global ordinary-store invalidation, processor-slot reuse and atomic compare-write widths…"
     thread(name="Peanuts-Phase-0.99-A57-Reservation-Granule") {
      val report=try{JSONObject(NativeVulkanProbe.runA64ExclusiveReservationAudit())}
       catch(error:Throwable){JSONObject().put("ok",false).put("stage","a57ReservationGranuleJNI").put("detail",error.message?:error.javaClass.simpleName)}
      runOnUiThread {
       exclusiveReservationAuditStatus.text=if(report.optBoolean("ok"))
        "PASS · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · "+report.optInt("reservationGranuleBytes")+"-byte Cortex-A57 ERG · same-granule conflict · separate-granule independence · global store invalidation · slot cleanup · compare-write width matrix"
       else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
       button.isEnabled=true
      }
     }
    }
   })
   root.addView(exclusiveReservationAuditStatus)
   root.addView(label("Phase 0.99 applies the Cortex-A57 CTR_EL0.ERG=4 reservation granule (16 words / 64 bytes) to the pinned Dynarmic monitor. It tests two addresses in the same granule as conflicting and addresses in separate granules as independent. Virtual-to-physical aliases, full ARM memory ordering, Horizon scheduler semantics and parallel guest execution remain unimplemented; no Switch game compatibility is implied.",12f))

   val a64BarrierAuditStatus=label("Phase 1.00 A64 DMB/DSB/ISB barrier audit not run yet.",13f)
   root.addView(Button(this).apply {
    text="PHASE 1.00 · RUN A64 MEMORY BARRIER AUDIT"
    setOnClickListener {
     isEnabled=false
     val button=this
     a64BarrierAuditStatus.text="Executing a controlled STR → DMB ISH → LDR → DSB SY → ISB → SVC fixture and checking ISB dispatch…"
     thread(name="Peanuts-Phase-1.00-A64-Barrier-Audit") {
      val report=try{JSONObject(NativeVulkanProbe.runA64BarrierAudit())}
       catch(error:Throwable){JSONObject().put("ok",false).put("stage","a64BarrierAuditJNI").put("detail",error.message?:error.javaClass.simpleName)}
      runOnUiThread {
       a64BarrierAuditStatus.text=if(report.optBoolean("ok"))
        "PASS · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · DMB ISH · DSB SY · ISB callback · post-ISB dispatch · memory round trip"
       else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
       button.isEnabled=true
      }
     }
    }
   })
   root.addView(a64BarrierAuditStatus)
   root.addView(label("Phase 1.00 verifies Dynarmic's bounded A64 barrier decode/lowering and ISB dispatch callback. The current backend emits full-system DMB/DSB operations regardless of the guest CRm option. This is a single-thread instruction-path audit, not a litmus proof of ARM memory ordering, cache/TLB coherency, Horizon synchronization or parallel guest execution.",12f))

   val barrierOptionMatrixStatus=label("Phase 1.02 A64 barrier CRm forwarding audit not run yet.",13f)
   root.addView(Button(this).apply {
    text="PHASE 1.02 · RUN A64 BARRIER CRm FORWARDING AUDIT"
    setOnClickListener {
     isEnabled=false
     val button=this
     barrierOptionMatrixStatus.text="Executing the 12 architecturally defined DMB options and 12 DSB options; host IR regression separately checks all 16 raw CRm nibble values…"
     thread(name="Peanuts-Phase-1.02-Barrier-Crm-Forwarding") {
      val report=try{JSONObject(NativeVulkanProbe.runA64BarrierOptionMatrixAudit())}
       catch(error:Throwable){JSONObject().put("ok",false).put("stage","a64BarrierOptionMatrixJNI").put("detail",error.message?:error.javaClass.simpleName)}
      runOnUiThread {
       barrierOptionMatrixStatus.text=if(report.optBoolean("ok"))
        "PASS · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · 12 standard DMB options · 12 standard DSB options · 24 post-barrier continuations · raw 4-bit CRm preserved in host IR"
       else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
       button.isEnabled=true
      }
     }
    }
   })
   root.addView(barrierOptionMatrixStatus)
   root.addView(label("Phase 1.02 carries raw 4-bit CRm through A64 IR (all 16 nibble values are checked by the host IR-emitter test). Device and host execution fixtures run only the 12 architecturally defined DMB/DSB standard options. DSB SSBB/PSSBB alias semantics and reserved-encoding behavior are not claimed. The x64 backend retains stronger host fences. This does not prove multi-core ARM memory ordering, Horizon synchronization or parallel guest execution.",12f))
   root.addView(label("PHASE 0.65 · EXTERNAL STATIC ELF EXECUTION",18f,true))
  externalElfStatus=label("Select a static ELF64 little-endian AArch64 ET_EXEC file to test the external loader.",13f)
  root.addView(Button(this).apply {
   text="SELECT AARCH64 ELF FILE"
   setOnClickListener {
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="application/octet-stream"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }
    startActivityForResult(picker,9060)
   }
  })
  root.addView(externalElfStatus)
  elfLifecycleButton=Button(this).apply {
   text="RUN ELF LIFECYCLE TEST · 100 CYCLES"
   setOnClickListener {
    val bytes=lastSelectedElfBytes
    if(bytes==null){elfLifecycleStatus.text="Select an ELF file first.";return@setOnClickListener}
    elfLifecycleStatus.text="Running 100 isolated load/execute/stop/reset cycles…"
    elfLifecycleButton.isEnabled=false
    thread(name="Peanuts-ELF-Lifecycle"){
     val report=try{JSONObject(NativeVulkanProbe.runGuestElfLifecycle(bytes))}catch(error:Exception){JSONObject().put("ok",false).put("detail",error.message?: "JNI call failed")}
     runOnUiThread{
      elfLifecycleStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · X0 "+report.optLong("firstGuestResultX0")+" → "+report.optLong("lastGuestResultX0")+" · fresh memory and reset verified"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" completed"
      elfLifecycleButton.isEnabled=true
     }
    }
   }
  }
  root.addView(elfLifecycleButton)
  elfLifecycleStatus=label("Select an ELF file, then run the repeated lifecycle test.",13f)
  root.addView(elfLifecycleStatus)
  root.addView(Button(this).apply {
   text="RUN BUILT-IN CONTROLLED ELF · 100 CYCLES"
   setOnClickListener {
    isEnabled=false
    latestBuiltInElfLifecycleJson=""
    saveBuiltInElfLifecycleButton.isEnabled=false
    val button=this
    val startedAtEpochMs=System.currentTimeMillis()
    elfLifecycleStatus.text="Running the built-in controlled static AArch64 ELF through 100 fresh load/execute/stop/reset cycles…"
    thread(name="Peanuts-Builtin-ELF-Lifecycle") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestElfLifecycleBuiltIn())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","builtInElfLifecycleJNI").put("detail",error.message?:error.javaClass.simpleName)}
     report.put("schema","peanuts-atmosphere-built-in-elf-lifecycle-v1")
      .put("testPhase","0.63A")
      .put("testName","builtInControlledElfLifecycle")
      .put("fixture","built-in-static-aarch64-et-exec")
      .put("appVersion",BuildConfig.VERSION_NAME)
      .put("appVersionCode",BuildConfig.VERSION_CODE)
      .put("deviceManufacturer",android.os.Build.MANUFACTURER)
      .put("deviceModel",android.os.Build.MODEL)
      .put("androidRelease",android.os.Build.VERSION.RELEASE.orEmpty())
      .put("apiLevel",android.os.Build.VERSION.SDK_INT)
      .put("supportedAbis",JSONArray(android.os.Build.SUPPORTED_ABIS.toList()))
      .put("startedAtEpochMs",startedAtEpochMs)
      .put("completedAtEpochMs",System.currentTimeMillis())
     runOnUiThread {
      latestBuiltInElfLifecycleJson=report.toString(2)
      saveBuiltInElfLifecycleButton.isEnabled=true
      elfLifecycleStatus.text=if(report.optBoolean("ok"))
       "PASS · built-in fixture · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · X0 "+report.optLong("firstGuestResultX0")+" → "+report.optLong("lastGuestResultX0")+" · fresh memory and reset verified · JSON ready to save"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" completed · JSON ready to save"
      button.isEnabled=true
     }
    }
   }
  })
  saveBuiltInElfLifecycleButton=Button(this).apply {
   text="SAVE BUILT-IN ELF LIFECYCLE JSON REPORT"
   isEnabled=false
   setOnClickListener {
    if(latestBuiltInElfLifecycleJson.isBlank()){
     elfLifecycleStatus.text="No built-in ELF lifecycle report is available yet."
     return@setOnClickListener
    }
    val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="application/json"
     putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-built-in-elf-lifecycle-v1.json")
     addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
    }
    try{
     startActivityForResult(intent,9063)
    }catch(error:Throwable){
     elfLifecycleStatus.text="Could not open JSON save location · "+(error.message?:error.javaClass.simpleName)
    }
   }
  }
  root.addView(saveBuiltInElfLifecycleButton)
  root.addView(label("Built-in fixture executes MOVZ X0,#42 then SVC #0 as a diagnostic stop boundary. This validates the bounded static ELF loader and executor lifecycle only; it does not add Horizon SVC services or commercial game support.",12f))
  root.addView(label("Phase 0.67 repeats the selected static ELF in fresh isolated guest address spaces. This remains a diagnostic ET_EXEC test, not a Horizon process or game launcher.",12f))
  root.addView(Button(this).apply {
   text="RUN ELF LOADER ROBUSTNESS TEST · INVALID INPUTS"
   setOnClickListener {
    isEnabled=false
    val button=this
    elfRobustnessStatus.text="Checking malformed ELF rejection, W^X policy, bounds and failed-load cleanup…"
    thread(name="Peanuts-ELF-Robustness") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestElfLoaderRobustness())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","loaderRobustnessJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      elfRobustnessStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" rejection checks · W^X enforced · out-of-bounds rejected · failed loads left memory empty"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
      button.isEnabled=true
     }
    }
   }
  })
  elfRobustnessStatus=label("ELF loader robustness test not run yet.",13f)
  root.addView(elfRobustnessStatus)
  root.addView(label("Diagnostic invalid-input suite only: malformed header, out-of-bounds PT_LOAD, W+X PT_LOAD and unsupported dynamic ELF. Each rejected load must leave the guest address space empty.",12f))
  root.addView(Button(this).apply {
   text="PHASE 0.73 · RUN PROCESS STATE ROBUSTNESS · 64 CYCLES"
   setOnClickListener {
    isEnabled=false
    val button=this
    processStateStatus.text="Testing process state transitions, independent sessions, stop and fault recovery…"
    thread(name="Peanuts-Process-State") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestProcessStateRobustness())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","processStateJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      processStateStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · independent processes · stop/fault/reset verified"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
      button.isEnabled=true
     }
    }
   }
  })
  processStateStatus=label("Phase 0.73 process-state robustness test not run yet.",13f)
  root.addView(processStateStatus)
  root.addView(label("64 repeated host-side process-session cycles. Exercises lifecycle bookkeeping and fault preservation only; not guest exception delivery, parallel execution, or Horizon scheduling.",12f))
  root.addView(Button(this).apply {
   text="PHASE 0.74 · TEST PROCESSOR SLOT REUSE · 128 CYCLES"
   setOnClickListener {
    isEnabled=false
    val button=this
    processorReuseStatus.text="Testing guest CPU adapter creation, termination and exclusive-monitor slot reuse…"
    thread(name="Peanuts-Processor-Slot-Reuse") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestProcessorSlotReuse())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","processorReuseJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      processorReuseStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · processor slots recycled · exclusive state cleared"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles"
      button.isEnabled=true
     }
    }
   }
  })
  processorReuseStatus=label("Phase 0.74 processor-slot reuse test not run yet.",13f)
  root.addView(processorReuseStatus)
  root.addView(label("Verifies that terminated guest CPU adapters release their Dynarmic exclusive-monitor processor slots for reuse. This is adapter resource lifecycle validation, not parallel guest scheduling.",12f))
  root.addView(Button(this).apply {
   text="PHASE 0.75 · RUN GUEST MEMORY FAULT TEST · 3 CASES"
   setOnClickListener {
    isEnabled=false
    val button=this
    memoryFaultStatus.text="Running real Dynarmic guest read, write and execute-permission fault cases…"
    thread(name="Peanuts-Memory-Fault-Diagnostics") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestMemoryFaultDiagnostics())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","memoryFaultJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      memoryFaultStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("casesPassed")+"/"+report.optInt("casesRequested")+" cases · fault PC/address preserved · process fault terminal"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("casesPassed")+"/"+report.optInt("casesRequested")+" cases"
      button.isEnabled=true
     }
    }
   }
  })
  memoryFaultStatus=label("Phase 0.75 guest memory-fault diagnostics not run yet.",13f)
  root.addView(memoryFaultStatus)
  root.addView(label("Executes real guest instructions that trigger unmapped read, unmapped write and non-executable-page faults. Checks fault address/PC preservation and terminal process state. Diagnostic fault reporting only; no Horizon exception delivery or recovery ABI.",12f))

  root.addView(Button(this).apply {
   text="PHASE 0.76 · TEST CROSS-REGION MEMORY ATOMICITY"
   setOnClickListener {
    isEnabled=false
    val button=this
    memoryTransferStatus.text="Testing adjacent guest regions, permission failures and partial-transfer prevention…"
    thread(name="Peanuts-Memory-Transfer-Atomicity") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestMemoryTransferAtomicity())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","memoryTransferJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      memoryTransferStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · rejected reads/writes caused no partial transfer"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
      button.isEnabled=true
     }
    }
   }
  })
  memoryTransferStatus=label("Phase 0.76 cross-region memory atomicity test not run yet.",13f)
  root.addView(memoryTransferStatus)
  root.addView(label("Checks reads and writes spanning adjacent guest mappings. A permission failure in the second region must not partially modify the first region or the caller's read buffer. This validates host-backed guest address-space transfer semantics, not Horizon page tables.",12f))

  root.addView(Button(this).apply {
   text="PHASE 0.77 · TEST MEMORY ALLOCATION RECOVERY · 64 CYCLES"
   setOnClickListener {
    isEnabled=false
    val button=this
    memoryAllocationStatus.text="Testing deterministic guest-memory budget exhaustion and recovery…"
    thread(name="Peanuts-Memory-Allocation-Recovery") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestMemoryAllocationRecovery())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","memoryAllocationJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      memoryAllocationStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · budget release and reallocation verified"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
      button.isEnabled=true
     }
    }
   }
  })
  memoryAllocationStatus=label("Phase 0.77 guest-memory allocation recovery test not run yet.",13f)
  root.addView(memoryAllocationStatus)
  root.addView(label("64 deterministic cycles using a 16-byte guest-memory budget. Verifies budget exhaustion rejection, preservation of existing data, budget release, zero-filled reallocation and overflow rejection. Does not force real Android out-of-memory conditions.",12f))

  root.addView(Button(this).apply {
   text="RUN GUEST MEMORY ISOLATION TEST · 64 CYCLES"
   setOnClickListener {
    memoryIsolationStatus.text="Running 64 independent address-space tests…"
    isEnabled=false
    val button=this
    thread(name="Peanuts-Memory-Isolation") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestMemoryIsolation())}
      catch(error:Exception){JSONObject().put("ok",false).put("detail",error.message?: "JNI call failed")}
     runOnUiThread {
      memoryIsolationStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · same guest VA isolated · cross-process writes blocked · cleanup verified · peak mapped "+report.optLong("peakCombinedMappedBytes")+" bytes"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")+" · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" completed"
      button.isEnabled=true
     }
    }
   }
  })
  memoryIsolationStatus=label("Guest memory isolation test not run yet.",13f)
  root.addView(memoryIsolationStatus)
  root.addView(label("This validates separate host-backed guest address-space objects and permission/bounds handling. It is not a hardware security boundary or Horizon/Tegra page-table implementation.",12f))

  root.addView(Button(this).apply {
   text="RUN ELF GUEST-PROCESS MEMORY INTEGRATION TEST"
   setOnClickListener {
    isEnabled=false
    val button=this
    memoryIntegrationStatus.text="Loading a two-segment ELF into GuestProcessExecutor and checking RX/RW/BSS/stack…"
    thread(name="Peanuts-Guest-Memory-Integration") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestProcessMemoryIntegration())}
      catch(error:Exception){JSONObject().put("ok",false).put("detail",error.message?: "JNI call failed")}
     runOnUiThread {
      memoryIntegrationStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("segmentCount")+" PT_LOAD segments · RX/RW permissions · BSS zero-fill · RW/NX stack · guest execution X0="+report.optLong("guestResultX0")+" · reset verified"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  memoryIntegrationStatus=label("ELF-to-guest-process memory integration test not run yet.",13f)
  root.addView(memoryIntegrationStatus)
  root.addView(label("This controlled two-segment ET_EXEC fixture is loaded into GuestProcessExecutor. It checks executable/read-only code, writable/non-executable data, zero-filled BSS, a writable/non-executable stack, and execution through the process-owned address space.",12f))

  root.addView(Button(this).apply {
   text="PHASE 1.03 · RUN COOPERATIVE ROUND-ROBIN SCHEDULER TEST · 3 THREADS"
   setOnClickListener {
    isEnabled=false
    val button=this
    guestThreadsStatus.text="Running the FIFO ready queue with bounded AArch64 slices and checking shared process memory…"
    thread(name="Peanuts-Cooperative-Round-Robin") {
     val report=try{JSONObject(NativeVulkanProbe.runCooperativeGuestThreads())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","guestSchedulerJNI").put("detail",error.message?: error.javaClass.simpleName)}
     runOnUiThread {
      guestThreadsStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("threadCount")+" threads · "+report.optInt("schedulerSlices")+" round-robin slices · order "+(report.optJSONArray("scheduleOrder")?.toString() ?: "[]")+" · shared read X0="+report.optLong("readerX0")+" · contexts isolated · clean teardown · cooperative only"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  guestThreadsStatus=label("Phase 1.03 cooperative round-robin scheduler test not run yet.",13f)
  root.addView(guestThreadsStatus)
  root.addView(label("Phase 1.03 uses a deterministic FIFO ready queue to select one bounded guest slice at a time. Slice-budget exhaustion and the diagnostic SVC #0 yield rotate to the queue tail; other SVCs return to the service boundary. This remains single-host-thread cooperative scheduling, not Horizon priorities, preemption, affinity, timer interrupts or parallel guest execution.",12f))

  val guestServiceIpcStatus=label("Phase 1.70 process-owned service SVC 0x22 integration test not run yet.",13f)
  root.addView(Button(this).apply {
   text="PHASE 1.70 · RUN MULTI-THREAD SERVICE SVC 0x22 + TLS LIFECYCLE"
   setOnClickListener {
    isEnabled=false
    val button=this
    guestServiceIpcStatus.text="Running 8 cycles of three guest threads: process-owned session lookup, SVC 0x22 request/reply, scheduler handoff, ExitThread and TLS/JIT/slot/handle retirement…"
    thread(name="Peanuts-Phase-1.70-Service-Thread-Lifecycle") {
     val report=try{JSONObject(NativeVulkanProbe.runGuestServiceIpcIntegration())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","guestServiceIpcJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      guestServiceIpcStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · "+report.optInt("threadsCreated")+" guest threads · "+report.optInt("serviceRequests")+" SVC 0x22 requests · "+report.optInt("schedulerHandoffs")+" handoffs · TLS/JIT/slots/handles retired every cycle · service session closed"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(guestServiceIpcStatus)
  root.addView(label("Phase 1.70 wires the source-verified SVC 0x22 adapter into a process-owned service-session handle table and the existing FIFO scheduler. This is transport-neutral request/reply only; HIPC/TIPC framing, domain objects and named-port discovery remain unsupported.",12f))

  root.addView(Button(this).apply {
   text="RUN GUEST SYNCHRONIZATION TEST · MUTEX / CONDITION / ATOMIC"
   setOnClickListener {
    isEnabled=false
    val button=this
    synchronizationStatus.text="Testing mutex contention, condition wait/signal, deadlock detection and guest-memory atomics…"
    thread(name="Peanuts-Cooperative-Synchronization") {
     val report=try{JSONObject(NativeVulkanProbe.runCooperativeSynchronization())}
      catch(error:Exception){JSONObject().put("ok",false).put("detail",error.message?: "JNI call failed")}
     runOnUiThread {
      synchronizationStatus.text=if(report.optBoolean("ok"))
       "PASS · mutex checks "+report.optInt("mutexChecks")+" · condition checks "+report.optInt("conditionChecks")+" · atomic checks "+report.optInt("atomicChecks")+" · 32/64-bit serialized operations · no Horizon ABI"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  synchronizationStatus=label("Guest synchronization test not run yet.",13f)
  root.addView(synchronizationStatus)
  root.addView(label("Cooperative model only: FIFO mutex handoff, condition wait/reacquire, wait-cycle detection, and serialized aligned 32/64-bit guest-memory operations. No LDAXR/STXR emulation or Horizon WaitSynchronization ABI.",12f))

  root.addView(Button(this).apply {
   text="RUN ARM64 EXCLUSIVE MONITOR TEST · LDAXR / STLXR"
   setOnClickListener {
    isEnabled=false
    val button=this
    exclusiveMonitorStatus.text="Running two-core LDAXR/STLXR reservation, invalidation and retry checks…"
    thread(name="Peanuts-A64-Exclusive-Monitor") {
     val report=try{JSONObject(NativeVulkanProbe.runA64ExclusiveMonitorTest())}
      catch(error:Exception){JSONObject().put("ok",false).put("detail",error.message?: "JNI call failed")}
     runOnUiThread {
      exclusiveMonitorStatus.text=if(report.optBoolean("ok"))
       "PASS · LDAXR loaded "+report.optLong("loadedValue")+" · competing store caused STLXR failure status "+report.optLong("failedStoreStatus")+" · uncontended STLXR status "+report.optLong("successfulStoreStatus")+" · final value "+report.optLong("finalValue")+" · shared Dynarmic monitor"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  exclusiveMonitorStatus=label("ARM64 exclusive-monitor test not run yet.",13f)
  root.addView(exclusiveMonitorStatus)
  root.addView(label("Uses the pinned Dynarmic ExclusiveMonitor shared by two guest cores. Cooperative test only; ordinary guest stores conservatively clear all reservations. This is not yet a complete ARM memory-model or parallel-core implementation.",12f))
    root.addView(label("External ELF test accepts bounded static ET_EXEC images only (maximum 32 MiB). It does not support PIE/ET_DYN, dynamic linking, NRO/NSO, Horizon metadata, Horizon SVC/IPC, or commercial game loading. SVC #0 is only a diagnostic stop boundary.",12f))
  var offscreenPass = false
  var resourcePass = false
  var texturePass = false
  var decoderPass = false
  // Previous eager diagnostic section retained only as unreachable reference code.
  // Native calls must not run while the first Activity screen is being constructed.
  if (false) {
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
 
  }
  root.addView(label("VULKAN DEVICE & NATIVE DIAGNOSTICS",18f,true))
  val nativeDiagnosticStatus=label("Not run · native diagnostics are opt-in.",14f)
  root.addView(nativeDiagnosticStatus)
  root.addView(Button(this).apply {
   text="RUN VULKAN & MAXWELL DEVICE DIAGNOSTICS"
   setOnClickListener {
    isEnabled=false
    val button=this
    nativeDiagnosticStatus.text="Running diagnostics in background…"
    thread(name="Peanuts-Native-Diagnostics") {
     val stages=listOf(
      "GPU inventory" to { NativeVulkanProbe.run() },
      "Offscreen Vulkan render" to { NativeVulkanProbe.render() },
      "Vulkan resources" to { NativeVulkanProbe.validateResourcePath() },
      "Texture sampling" to { NativeVulkanProbe.validateTextureSamplingReport() },
      "Maxwell decoder" to { NativeVulkanProbe.decodeMaxwellPushbuffer() },
      "Mapped Maxwell stream" to { NativeVulkanProbe.validateMappedMaxwellCommandStream() },
      "Maxwell register state" to { NativeVulkanProbe.validateMaxwellRegisterState() },
      "Maxwell dispatch" to { NativeVulkanProbe.validateMaxwellMethodDispatch() }
     )
     val results=stages.map { (name,run) ->
      try { name to JSONObject(run()) }
      catch(error:Throwable) { name to JSONObject().put("ok",false).put("detail",error.message?:error.javaClass.simpleName) }
     }
     runOnUiThread {
      nativeDiagnosticStatus.text=results.joinToString("\n") { (name,json) ->
       val ok=json.optBoolean("ok")
       val detail=if(!ok) "FAILED · "+json.optString("stage",json.optString("detail","native diagnostic failed")) else when(name) {
        "Offscreen Vulkan render" -> if(json.optBoolean("submissionReservedBeforeQueueSubmit") &&
          json.optBoolean("preparedSerialCollectionRejected") && json.optBoolean("unusedReservationCancelled") &&
          json.optBoolean("submissionCommittedAfterQueueAccept"))
          "PASS · pre-submit reserve · pending-serial guard · cancel · commit · fence retirement"
         else "FAILED · submission transaction checks incomplete"
        "Vulkan resources" -> if(json.optBoolean("submissionPreparedBeforeQueueSubmit") &&
          json.optBoolean("submissionCommittedAfterQueueAccept") && json.optBoolean("submissionFenceCollected"))
          "PASS · texture upload reserved before submit · committed after acceptance · fence collected"
         else "FAILED · texture submission transaction checks incomplete"
        else -> "PASS"
       }
       "$name: $detail"
      }
      button.isEnabled=true
     }
    }
   }
  })
  val resourceLifetimeStressStatus=label("Phase 0.91E resource-lifetime stress test not run yet.",14f)
  root.addView(Button(this).apply {
   text="PHASE 0.91E · RUN VULKAN RESOURCE LIFETIME STRESS · 32 CYCLES"
   setOnClickListener {
    isEnabled=false
    val button=this
    resourceLifetimeStressStatus.text="Creating resource groups, submitting bounded Vulkan work and checking fence-gated release…"
    thread(name="Peanuts-Resource-Lifetime-Stress") {
     val report=try{JSONObject(NativeVulkanProbe.runDeviceResourceLifetimeStressTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","resourceLifetimeStressJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      resourceLifetimeStressStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · "+report.optInt("queueSubmissions")+" submissions · seven resource groups retained/released"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail","native stress test failed")+" · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" cycles · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(resourceLifetimeStressStatus)
  root.addView(label("32 bounded cycles on the device. Each cycle clears an 8 × 8 Vulkan image and fills a 256-byte buffer, releases caller leases before fence completion, then verifies release after collection. Also checks reset guards, invalid-handle rejection and cross-manager lease isolation. Diagnostic only; no OOM fault injection or Switch game workload.",12f))
  val concurrentResourceStressStatus=label("Phase 0.91F concurrent resource-lifetime stress test not run yet.",14f)
  root.addView(Button(this).apply {
   text="PHASE 0.91F · RUN CONCURRENT VULKAN RESOURCE STRESS"
   setOnClickListener {
    isEnabled=false
    val button=this
    concurrentResourceStressStatus.text="Testing multiple in-flight submissions, exact fence retirement, partial rollback and teardown…"
    thread(name="Peanuts-Concurrent-Resource-Stress") {
     val report=try{JSONObject(NativeVulkanProbe.runConcurrentResourceLifetimeStressTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","concurrentResourceStressJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      val mode=if(report.optBoolean("independentQueueCompletion")) "independent queues" else "single-queue fallback"
      concurrentResourceStressStatus.text=if(report.optBoolean("ok"))
       "PASS · "+report.optInt("cyclesCompleted")+"/"+report.optInt("cyclesRequested")+" submissions · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks · "+mode+" · "+report.optInt("partialConstructionRollbackStages")+" rollback stages"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail","native concurrent stress failed")+" · VkResult "+report.optInt("vkResult")+" · independent queues "+report.optBoolean("independentQueueCompletion")+" · "+report.optInt("checksPassed")+"/"+report.optInt("checksRequested")+" checks"
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(concurrentResourceStressStatus)
  root.addView(label("Runs three overlapping submissions with seven resource groups each. Uses a semaphore gate and a second Vulkan queue for true out-of-order completion when available; otherwise exercises reverse fence collection on one queue. Injects deterministic rollback after each ownership-adoption stage and checks manager reuse and teardown guards. No real OOM or device-loss injection; diagnostic workload only.",12f))
  root.addView(label("SUSTAINED VULKAN TRIANGLE TEST",18f,true))
  presentationStatus=label("Ready · choose duration and start.",14f);root.addView(presentationStatus)
  surfaceContainer=FrameLayout(this)
  val view=createPresentationSurfaceView()
  surfaceContainer.addView(view,FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT,FrameLayout.LayoutParams.MATCH_PARENT))
  root.addView(surfaceContainer,LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT,dp(220)))
  val durations=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  listOf(5,15,30,60).forEach{min->durations.addView(Button(this).apply{text="${min}m";setOnClickListener{selectedMinutes=min;presentationStatus.text="Selected ${min}-minute test."}},LinearLayout.LayoutParams(0,dp(48),1f))}
  root.addView(durations)
  root.addView(label("HOST DISPLAY REFRESH · SYSTEM-CURRENT MODE",14f,true))
  root.addView(label("The runtime keeps Android on its current system display mode. It does not target 90/120 FPS or unlock game FPS. Guest title cadence remains authoritative; host refresh is only the presentation clock.",12f))
  root.addView(label("Native guest-cadence scheduling tests are not connected to live game execution. The triangle test is an uncapped host-render diagnostic, not a game-FPS benchmark.",12f))
  root.addView(label("Android display refresh is left at the system-current mode; the runtime does not request 60 / 90 / 120 Hz targets.",12f))
  root.addView(label("PHASE 0.93 · COUNTERBALANCED PRESENT-MODE COMPARISON",16f,true))
  val modes=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  listOf("FIFO (DEFAULT)","MAILBOX").forEachIndexed{index,name->modes.addView(Button(this).apply{text=name;setOnClickListener{selectedPresentMode=index;presentationStatus.text="Selected $name; unsupported MAILBOX safely falls back to FIFO."}},LinearLayout.LayoutParams(0,dp(48),1f))}
  root.addView(modes)
  root.addView(label("SWAPCHAIN IMAGE COUNT · AUTO OR REQUEST 3 / 4 / 5",14f,true))
  val imageCounts=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  listOf(0,3,4,5).forEach{count->imageCounts.addView(Button(this).apply{text=if(count==0)"AUTO" else count.toString();setOnClickListener{selectedImageCount=count;presentationStatus.text="Selected image count ${if(count==0)"automatic" else count}. Surface limits may clamp the request."}},LinearLayout.LayoutParams(0,dp(48),1f))}
  root.addView(imageCounts)
  val actions=LinearLayout(this).apply{orientation=LinearLayout.HORIZONTAL}
  actions.addView(Button(this).apply{text="START TEST";setOnClickListener{startTest()}},LinearLayout.LayoutParams(0,dp(52),1f))
  actions.addView(Button(this).apply{text="STOP";setOnClickListener{
   if(phase091lActive)cancelPhase091l()
   else if(phase091kActive)cancelPhase091k()
   else if(phase091jRunning)cancelPhase091j()
   else if(presentationRunning){automationCancelRequested=true;presentationStatus.text="Stopping safely…";NativeVulkanProbe.stopSurface()}
  }},LinearLayout.LayoutParams(0,dp(52),1f))
  root.addView(actions)
  val surfaceLifecycleStatus=label("Phase 0.91H surface lifecycle stress test not run yet.",13f)
  root.addView(Button(this).apply {
   text="PHASE 0.91H · RUN SWAPCHAIN / SURFACE LIFECYCLE STRESS"
   setOnClickListener {
    val surface=activeSurface
    if(presentationRunning){surfaceLifecycleStatus.text="Another Vulkan surface test is already running.";return@setOnClickListener}
    if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){surfaceLifecycleStatus.text="Surface not ready. Wait and try again.";return@setOnClickListener}
    isEnabled=false
    val button=this
    presentationRunning=true
    automationRunning=false
    automationCancelRequested=false
    maxThermalStatus=currentThermalStatus()
    surfaceLifecycleStatus.text="Running 8-second lifecycle test · two swapchain recreations · one VkSurfaceKHR reacquisition · pending-frame teardown…"
    monitor.post(monitorTask)
    thread(name="Peanuts-Surface-Lifecycle-Stress") {
     val report=try{
      JSONObject(NativeVulkanProbe.renderSurfaceLifecycleStress(
       surface,surfaceWidth,surfaceHeight,8,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))
     }catch(error:Throwable){
      JSONObject().put("ok",false).put("stage","surfaceLifecycleStressJNI").put("detail",error.message?:error.javaClass.simpleName)
     }
     runOnUiThread {
      presentationRunning=false
      monitor.removeCallbacks(monitorTask)
      val forcedSwapchains=report.optInt("forcedSwapchainRecreations")
      val forcedSurfaces=report.optInt("forcedSurfaceRecreations")
      val teardownPending=report.optLong("rendererTeardownPendingSubmissions")
      val teardownRetired=report.optLong("rendererTeardownRetiredSubmissions")
      surfaceLifecycleStatus.text=if(report.optBoolean("ok") &&
       report.optInt("lifecycleCyclesCompleted")==3 &&
       forcedSwapchains==2 && forcedSurfaces==1 &&
       teardownPending>0L && teardownRetired==teardownPending)
       "PASS · "+report.optInt("lifecycleCyclesCompleted")+"/3 lifecycle cycles · "+forcedSwapchains+" swapchain rebuilds · "+forcedSurfaces+" surface reacquisition · "+report.optLong("pendingSubmissionsAtRecreation")+" pending submissions retired during recreation · "+teardownRetired+"/"+teardownPending+" teardown submissions retired after device idle · "+report.optLong("unsignalledFencesAtShutdown")+" fences still unsignalled"
      else
       "FAILED · "+report.optString("stage","lifecycle assertions")+
       " · VkResult "+report.optInt("vkResult")+
       " · cycles "+report.optInt("lifecycleCyclesCompleted")+"/3"+
       " · swapchains "+forcedSwapchains+"/2 · surfaces "+forcedSurfaces+"/1"+
       " · shutdown pending "+report.optLong("rendererTeardownPendingSubmissions")+
       " · retired "+report.optLong("rendererTeardownRetiredSubmissions")
      presentationStatus.text=if(report.optBoolean("ok"))
       "Phase 0.91H · "+report.optLong("presentRequestsSubmitted")+" successful present requests · "+report.optInt("vkErrors")+" Vulkan errors"
       else "Phase 0.91H failed · "+report.optString("stage")+" · VkResult "+report.optInt("vkResult")
      liveStats.text="Swapchain recreations: "+report.optLong("swapchainRecreations")+
       " · resize events observed: "+report.optLong("resizeEventsObserved")+
       " · out-of-date recoveries: "+report.optLong("outOfDateRecoveries")+
       " · driver surface-lost recoveries: "+report.optLong("surfaceLostRecoveries")+
       " · device-idle retirements during recreation: "+report.optLong("recreationDeviceIdleRetirements")+
       " · unsignalled fences at recreation: "+report.optLong("unsignalledFencesAtRecreation")+
       " · shutdown retirements: "+report.optLong("surfaceResourceSubmissionDeviceIdleRetirements")+
       " · unsignalled fences at shutdown: "+report.optLong("unsignalledFencesAtShutdown")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(surfaceLifecycleStatus)
  root.addView(label("The test forces two oldSwapchain-based rebuilds and one controlled VkSurfaceKHR destroy/recreate on the current Android Surface while frame submissions may still be pending. It observes actual ANativeWindow size changes if Android delivers them; this app is locked to landscape, so resizeEventsObserved may remain zero during the short test. It also includes recovery for driver-reported OUT_OF_DATE and SURFACE_LOST results. A controlled surface recreation is not a claim that VK_ERROR_SURFACE_LOST was injected.",12f))
  root.addView(label("PHASE 0.93D · FIFO PRESENTATION-TIMING RETIREMENT VERIFICATION",16f,true))
  val presentationTimingRetirementStatus=label("Phase 0.93D targeted FIFO swapchain-retirement test not run yet.",13f)
  val presentationTimingRetirementButton=Button(this).apply {
   text="PHASE 0.93D · RUN FIFO TIMING RETIREMENT TEST"
   setOnClickListener { startPresentationTimingRetirementTest(this,presentationTimingRetirementStatus) }
  }
  root.addView(presentationTimingRetirementButton)
  saveRetirementButton=Button(this).apply {
   text="SAVE RETIREMENT TEST JSON"
   isEnabled=false
   setOnClickListener { savePresentationTimingRetirementReport() }
  }
  root.addView(saveRetirementButton)
  root.addView(presentationTimingRetirementStatus)
  root.addView(label("Runs an 8-second FIFO-only Vulkan triangle diagnostic with three forced lifecycle recreations: two oldSwapchain rebuilds and one VkSurfaceKHR reacquisition. It defers ordinary timing polls for only the final 50 ms before each retirement to keep the pending batch within the driver timing-history window. Where supported, it also waits for the final present ID using VK_KHR_present_wait before collecting presentation records. The test requires all three retirement drains to complete with no outstanding FIFO records, then verifies every tracked submission fence is signalled after vkDeviceWaitIdle. A fence still in flight before the wait is reported separately and is not a failure by itself. Host diagnostic only; not a live guest-game benchmark.",12f))
  root.addView(label("PHASE 0.91I · REAL ANDROID SURFACEVIEW DESTRUCTION / RECREATION",16f,true))
  val surfaceViewLifecycleStatus=label("Phase 0.91I SurfaceView destruction/recreation stress test not run yet.",13f)
  val surfaceViewLifecycleButton=Button(this).apply {
   text="PHASE 0.91I · RUN SURFACEVIEW RECREATION STRESS"
   setOnClickListener { startSurfaceViewLifecycleStress(this,surfaceViewLifecycleStatus) }
  }
  root.addView(surfaceViewLifecycleButton)
  root.addView(surfaceViewLifecycleStatus)
  root.addView(label("Runs three bounded cycles against the real Android SurfaceView: render and fully shut down the native Vulkan session, remove the old SurfaceView and wait for surfaceDestroyed, attach a new SurfaceView and wait for a valid surfaceCreated/surfaceChanged callback, then render on the replacement surface. No overlapping native renderer sessions. This tests view/native-window lifecycle replacement, not Activity process death or commercial game execution.",12f))
   root.addView(label("PHASE 0.93E · IN-FLIGHT SURFACEVIEW DESTRUCTION / NATIVE STOP / RECOVERY",16f,true))
   val inFlightSurfaceDestroyStatus=label("Phase 0.93E in-flight SurfaceView destruction test not run yet.",13f)
   val inFlightSurfaceDestroyButton=Button(this).apply {
    text="PHASE 0.93E · RUN IN-FLIGHT SURFACE DESTROY TEST"
    setOnClickListener { startInFlightSurfaceDestroyStress(this,inFlightSurfaceDestroyStatus) }
   }
   root.addView(inFlightSurfaceDestroyButton)
   root.addView(inFlightSurfaceDestroyStatus)
   saveInFlightSurfaceDestroyButton=Button(this).apply {
    text="SAVE IN-FLIGHT SURFACE DESTROY JSON"
    isEnabled=false
    setOnClickListener { saveInFlightSurfaceDestroyReport() }
   }
   root.addView(saveInFlightSurfaceDestroyButton)
   root.addView(label("Unlike Phase 0.91I, this test removes the current SurfaceView only after the native renderer has submitted real FIFO presentation requests. The actual surfaceDestroyed callback must request native shutdown; the renderer must return, wait for device idle, release its ANativeWindow, and leave zero active Vulkan handles before a replacement SurfaceView is attached. Three in-flight destruction cycles are followed by a normal render on the final replacement. This is a host renderer lifecycle diagnostic, not a guest-game compatibility test.",12f))
  root.addView(label("PHASE 0.93F · ACTIVITY BACKGROUND / FOREGROUND AND VULKAN RECOVERY",16f,true))
  val activityLifecycleStatus=label("Phase 0.93F Activity pause/resume lifecycle test not run yet.",13f)
  val activityLifecycleButton=Button(this).apply {
   text="PHASE 0.93F · RUN ACTIVITY PAUSE / RESUME STRESS"
   setOnClickListener { startActivityLifecycleStress(this,activityLifecycleStatus) }
  }
  root.addView(activityLifecycleButton)
  root.addView(activityLifecycleStatus)
  saveActivityLifecycleButton=Button(this).apply {
   text="SAVE ACTIVITY LIFECYCLE JSON"
   isEnabled=false
   setOnClickListener { saveActivityLifecycleReport() }
  }
  root.addView(saveActivityLifecycleButton)
  root.addView(label("Three user-assisted Home/return cycles. Each cycle requires the ordered onPause → onStop → onStart → onResume callbacks. The test records whether Android retained the existing Surface or delivered a real surfaceDestroyed/surfaceCreated pair, then starts a fresh Vulkan session and verifies native instance/device/window cleanup before continuing. Activity recreation and process death are separate tests.",12f))
  root.addView(label("PHASE 0.93G · ACTIVITY-DESTROYED LATCH NEGATIVE CONTROL",16f,true))
  activityDestructionNegativeStatus=label("Phase 0.93G Activity-destruction negative control not run yet.",13f)
  val activityDestructionNegativeButton=Button(this).apply{
   text="PHASE 0.93G · RUN ACTIVITY-DESTROY GUARD TEST"
   setOnClickListener{startActivityDestructionNegativeControl(this,activityDestructionNegativeStatus)}
  }
  root.addView(activityDestructionNegativeButton)
  root.addView(activityDestructionNegativeStatus)
  saveActivityDestructionNegativeButton=Button(this).apply{
   text="SAVE ACTIVITY-DESTROY NEGATIVE JSON"
   isEnabled=false
   setOnClickListener{saveActivityDestructionNegativeReport()}
  }
  root.addView(saveActivityDestructionNegativeButton)
  root.addView(label("This is an intentional negative control. It arms the Phase 0.93F lifecycle latches, requests Activity.recreate(), and lets the real onDestroy callback release the outstanding waiters. PASS means the report proves the waiters woke but missing onStart/onResume callbacks and the destroyed/cancelled state correctly prevent the interrupted audit from passing. The Activity will visibly recreate; its result is persisted across that recreation. Run only when no other lifecycle or Vulkan diagnostic is active.",12f))
  root.addView(label("PHASE 0.93H · PROCESS-DEATH LIFECYCLE-AUDIT INTERRUPTION",16f,true))
  val phase093hStatusView=label("Phase 0.93H lifecycle process-death audit not run yet.",13f)
  phase093hStatus=phase093hStatusView
  phase093hStartButton=Button(this).apply{
   text="PHASE 0.93H · RUN ACTIVITY-RECREATION CONTROL"
   setOnClickListener{startPhase093hActivityRecreationControl(this)}
  }
  phase093hArmButton=Button(this).apply{
   text="PHASE 0.93H · ARM PROCESS DEATH & TERMINATE"
   isEnabled=false
   setOnClickListener{armPhase093hProcessDeath(this)}
  }
  savePhase093hButton=Button(this).apply{
   text="SAVE PHASE 0.93H JSON"
   isEnabled=false
   setOnClickListener{savePhase093hReport()}
  }
  root.addView(phase093hStartButton)
  root.addView(phase093hArmButton)
  root.addView(phase093hStatusView)
  root.addView(savePhase093hButton)
  root.addView(label("The first action persists a checkpoint and calls Activity.recreate(). The control must return with the same process-instance token but a different Activity-instance token. Then arm process death: the app commits an AUDIT_IN_PROGRESS checkpoint, commits a final kill-request marker, and terminates its own process with Android killProcess(). Relaunch Peanuts Atmosphere manually from its app icon. The new process must recover the checkpoint, prove its process token changed, and reject the unfinished audit. Do not clear app storage or uninstall. No onDestroy callback is required or accepted as proof of process death. Run only when no other lifecycle or Vulkan diagnostic is active.",12f))
  root.addView(label("PHASE 0.91K · FRAMEWORK ACTIVITY RECREATION AND VULKAN RECOVERY",16f,true))
  val activityRecreationStatus=label("Phase 0.91K Activity recreation stress test not run yet.",13f)
  val activityRecreationButton=Button(this).apply {
   text="PHASE 0.91K · RUN ACTIVITY RECREATION STRESS"
   setOnClickListener { startPhase091k(this,activityRecreationStatus) }
  }
  phase091kStatus=activityRecreationStatus
  phase091kButton=activityRecreationButton
  if(phase091kActive)activityRecreationButton.isEnabled=false
  root.addView(activityRecreationButton)
  root.addView(activityRecreationStatus)
  root.addView(label("Runs one initial Vulkan session followed by three explicit Android Activity.recreate() cycles. Each new Activity instance must restore the same-process test checkpoint, receive onStart/onResume and fresh SurfaceView callbacks, then render successfully. It verifies process identity, saved state, Activity destroy/create, renderer recovery and balanced Vulkan/ANativeWindow lifetimes. This is a controlled framework recreation test, not proof that orientation/screenSize triggered a configuration change; the manifest handles those changes. Process-death and relaunch recovery are excluded and remain Phase 0.91L.",12f))
  root.addView(label("PHASE 0.91L · PROCESS-DEATH / COLD-RELAUNCH RECOVERY",16f,true))
  val processDeathStatus=label("Phase 0.91L process-death and relaunch test not run yet.",13f)
  val processDeathStartButton=Button(this).apply {
   text="PHASE 0.91L · START PROCESS-DEATH RECOVERY TEST"
   setOnClickListener { startPhase091l(this,processDeathStatus) }
  }
  val processDeathArmButton=Button(this).apply {
   text="ARM NEXT BACKGROUND PROCESS DEATH"
   isEnabled=false
   setOnClickListener { armPhase091lBackgroundKill() }
  }
  val processDeathAppInfoButton=Button(this).apply {
   text="OPEN APP INFO · FORCE STOP"
   isEnabled=false
   setOnClickListener { openPhase091lAppInfo() }
  }
  phase091lStatus=processDeathStatus
  phase091lStartButton=processDeathStartButton
  phase091lArmButton=processDeathArmButton
  phase091lAppInfoButton=processDeathAppInfoButton
  if(phase091lActive){
   processDeathStartButton.isEnabled=false
   processDeathArmButton.isEnabled=phase091lStage=="SESSION_COMPLETE_AWAITING_ARM"
   processDeathAppInfoButton.isEnabled=phase091lStage=="READY_FOR_BACKGROUND_KILL"
  }
  root.addView(processDeathStartButton)
  root.addView(processDeathArmButton)
  root.addView(processDeathAppInfoButton)
  root.addView(processDeathStatus)
  val processDeathSaveButton=Button(this).apply {
   text="SAVE PHASE 0.91L JSON"
   isEnabled=false
   setOnClickListener { savePhase091lReport() }
  }
  phase091lSaveButton=processDeathSaveButton
  root.addView(processDeathSaveButton)
  val savedPhase091lReport=phase091lPreferences().getString(PHASE091L_REPORT_KEY,"").orEmpty()
  if(savedPhase091lReport.isNotBlank()){
   latestPhase091lJson=savedPhase091lReport
   processDeathSaveButton.isEnabled=true
  }
  root.addView(label("Four one-second Vulkan sessions across four separate Android process instances. After each of the first three sessions, arm the durable checkpoint, tap OPEN APP INFO (this backgrounds Peanuts Atmosphere), press Android Force stop in App Info, then relaunch Peanuts Atmosphere from its app icon. The next process must have a different in-memory process token, a clean native counter set, new SurfaceView callbacks, and a successful Vulkan session. Do not clear storage or uninstall. This verifies cold-process recovery and the operator's App Info handoff; the app cannot directly observe the Android Force stop tap, so follow the procedure exactly. It does not claim low-memory-killer behavior, recovery after app-data deletion, or recovery while renderer work was still in flight.",12f))

  root.addView(label("PHASE 0.91M · IN-FLIGHT VULKAN PROCESS-KILL / COLD-RECOVERY",16f,true))
  val inFlightRecoveryStatus=label("Phase 0.91M in-flight Vulkan recovery test not run yet.",13f)
  val inFlightRecoveryButton=Button(this).apply {
   text="PHASE 0.91M · RUN IN-FLIGHT PROCESS-KILL TEST"
   setOnClickListener { startPhase091m(this,inFlightRecoveryStatus) }
  }
  phase091mStatus=inFlightRecoveryStatus
  phase091mStartButton=inFlightRecoveryButton
  if(phase091mActive)inFlightRecoveryButton.isEnabled=false
  root.addView(inFlightRecoveryButton)
  root.addView(inFlightRecoveryStatus)
  val inFlightRecoverySaveButton=Button(this).apply {
   text="SAVE PHASE 0.91M JSON"
   isEnabled=false
   setOnClickListener { savePhase091mReport() }
  }
  phase091mSaveButton=inFlightRecoverySaveButton
  root.addView(inFlightRecoverySaveButton)
  val savedPhase091mReport=phase091mPreferences().getString(PHASE091M_REPORT_KEY,"").orEmpty()
  if(savedPhase091mReport.isNotBlank()){
   latestPhase091mJson=savedPhase091mReport
   inFlightRecoverySaveButton.isEnabled=true
  }
  if(phase091mActive){inFlightRecoveryStatus.text="IN-FLIGHT PROCESS-KILL CHECKPOINT RESTORED · waiting for a fresh SurfaceView before Vulkan recovery…";monitor.postDelayed(phase091mSurfaceTimeout,10000L)}
  else if(phase091mBootstrapFailure.isNotEmpty())inFlightRecoveryStatus.text="FAILED · "+phase091mBootstrapFailure
  else if(savedPhase091mReport.isNotBlank())inFlightRecoveryStatus.text="Previous Phase 0.91M report available. Save it or start a new run."
  root.addView(label("The recovery process also checks Android's historical exit record for the previous PID and requires the OS-reported SIGKILL reason/status. The JSON records the exit entry, in-flight fence sample age, new process identity, fresh SurfaceView callbacks, and balanced recovery handles. SIGKILL history corroborates the signal; it does not identify the sender on its own. This does not prove physical display scanout, that the GPU was executing at the exact signal instant, or Switch game compatibility.",12f))
  root.addView(Button(this).apply{text="COMPARE PRESENT MODES · FIFO / MAILBOX · CURRENT REFRESH";setOnClickListener{requestAutomatedBenchmark()}},LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT,dp(54)))
  saveBenchmarkButton=Button(this).apply{text="SAVE BENCHMARK JSON";isEnabled=false;setOnClickListener{saveBenchmarkReport()}}
  root.addView(saveBenchmarkButton,LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT,dp(50)))
  liveStats=label("Elapsed: 0s · Present requests: 0 · Vulkan errors: 0 · Thermal: —",14f);root.addView(liveStats)
  root.addView(label("Present-mode comparison: FIFO and MAILBOX use the same configured guest-native FPS target and AUTO swapchain image count. Enter the game FPS being investigated; this benchmark setting is not live guest telemetry. The runtime keeps the system-current Android display refresh and never switches refresh-rate targets. Phase 0.93 runs two counterbalanced rounds (FIFO → MAILBOX, then MAILBOX → FIFO), with 30 seconds per configuration and a 10-second cool-down between runs. Timing coverage and collection errors are reported explicitly. Severe thermal status aborts the sequence.",13f))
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
  val guestDrawIntegrationStatus=label(if(offscreenPass) "PASS · Maxwell-derived synthetic guest draw description → guest vertex/index buffers → cached Vulkan buffers → vkCmdDrawIndexed → readback fence" else "NOT RUN · run Phase 0.90 to exercise the on-device guest-draw bridge",14f)
  root.addView(guestDrawIntegrationStatus)
  root.addView(label("Buffer-cache reuse is exercised by reacquiring both guest buffers in the same diagnostic run. This validates the bridge and indexed-draw path with a synthetic fixture, not arbitrary game memory or live Switch commands.",13f))
  root.addView(label("PHASE 0.83 · REAL VULKAN BUFFER-CACHE LIFECYCLE",18f,true))
  val guestBufferCacheStatus=label("Device-side revision replacement and fence-retirement test not run yet.",13f)
  root.addView(Button(this).apply {
   text="RUN PHASE 0.83 · BUFFER CACHE LIFECYCLE"
   setOnClickListener {
    isEnabled=false
    val button=this
    guestBufferCacheStatus.text="Uploading guest buffers, submitting GPU use, replacing revision and checking fence retirement…"
    thread(name="Peanuts-Buffer-Cache-Device") {
     val result=try{JSONObject(NativeVulkanProbe.runGuestBufferCacheDeviceTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","bufferCacheDeviceJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      guestBufferCacheStatus.text=if(result.optBoolean("ok"))
       "PASS · "+result.optString("deviceName")+" · upload/cache hit/revision replacement verified · old buffer retained before fence and released after fence"
      else "FAILED · "+result.optString("stage")+" · "+result.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(guestBufferCacheStatus)
  root.addView(label("Uses a real Vulkan transfer submission against the old cached buffer. The old resource must remain retired until its submission fence completes; the updated revision must upload independently.",12f))
  root.addView(label("PHASE 0.84 · MULTI-SUBMISSION CACHE STRESS",18f,true))
  val cacheStressStatus=label("Multi-allocation stress and serial-ordered retirement test not run yet.",13f)
  root.addView(Button(this).apply {
   text="RUN PHASE 0.84 · CACHE STRESS"
   setOnClickListener {
    isEnabled=false
    val button=this
    cacheStressStatus.text="Allocating guest buffers, queuing three transfer submissions, churning revisions and checking serial-based cleanup…"
    thread(name="Peanuts-Buffer-Cache-Stress") {
     val result=try{JSONObject(NativeVulkanProbe.runGuestBufferCacheStressTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","bufferCacheStressJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      cacheStressStatus.text=if(result.optBoolean("ok"))
       "PASS · "+result.optString("deviceName")+" · 4 allocations · 3 in-flight submissions · revision churn · serial-ordered retirement verified"
      else "FAILED · "+result.optString("stage")+" · "+result.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(cacheStressStatus)
  root.addView(label("Uses bounded synthetic transfer buffers and three independently fenced submissions. It checks that collection at serial 1, 2 and 3 releases only resources whose last-use serial is complete. A generation-qualified key models allocation reuse; this is not a live Switch workload or a general memory-pressure benchmark.",12f))
  root.addView(label("PHASE 0.85 · CACHE CAPACITY AND REPEATED RELEASE",18f,true))
  val cacheCapacityStatus=label("Capacity enforcement and repeated allocation/release test not run yet.",13f)
  root.addView(Button(this).apply {
   text="RUN PHASE 0.85 · CAPACITY AND CLEANUP"
   setOnClickListener {
    isEnabled=false
    val button=this
    cacheCapacityStatus.text="Filling a bounded 4 KiB Vulkan cache, checking overflow rejection, then running 12 allocation/release cycles…"
    thread(name="Peanuts-Buffer-Cache-Capacity") {
     val result=try{JSONObject(NativeVulkanProbe.runGuestBufferCacheCapacityTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","bufferCacheCapacityJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      cacheCapacityStatus.text=if(result.optBoolean("ok"))
       "PASS · "+result.optString("deviceName")+" · 4 KiB capacity enforced · overflow rejected · 12 release cycles · zero final bytes"
      else "FAILED · "+result.optString("stage")+" · "+result.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(cacheCapacityStatus)
  root.addView(label("This is a bounded cache-budget test using real Vulkan allocations on the device. It verifies over-budget requests are rejected before allocation and reset returns tracked bytes to zero across repeated cycles. It is not a system-wide Android memory-pressure test or proof of driver-level leak freedom.",12f))
  root.addView(label("PHASE 0.86 · CONCURRENT GUEST-BUFFER CACHE ACCESS",18f,true))
  val cacheConcurrencyStatus=label("Concurrent cache access and revision-writer test not run yet.",13f)
  root.addView(Button(this).apply {
   text="RUN PHASE 0.86 · CACHE CONCURRENCY"
   setOnClickListener {
    isEnabled=false
    val button=this
    cacheConcurrencyStatus.text="Starting 8 worker threads · 1,024 simultaneous cache-hit requests · 8 independent revision writers…"
    thread(name="Peanuts-Buffer-Cache-Concurrency") {
     val result=try{JSONObject(NativeVulkanProbe.runGuestBufferCacheConcurrencyTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","bufferCacheConcurrencyJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      cacheConcurrencyStatus.text=if(result.optBoolean("ok"))
       "PASS · "+result.optString("deviceName")+" · 8 workers · 1,024 concurrent hits · 8 revision writers · counters and cleanup verified"
      else "FAILED · "+result.optString("stage")+" · "+result.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(cacheConcurrencyStatus)
  root.addView(label("The test runs real Vulkan buffer uploads while multiple CPU threads call the cache. It checks serialized cache hits, independent revision updates, exact hit/miss and byte accounting, then joins all workers before collecting retired buffers and resetting the cache. It does not test concurrent use of returned raw buffer pointers or concurrent device teardown.",12f))
  root.addView(label("PHASE 0.87 · RETAINED BUFFER LEASE LIFETIME",18f,true))
  val bufferLeaseStatus=label("Retained revision leases and multi-submission lifetime test not run yet.",13f)
  root.addView(Button(this).apply {
   text="RUN PHASE 0.87 · BUFFER LEASE LIFETIME"
   setOnClickListener {
    isEnabled=false
    val button=this
    bufferLeaseStatus.text="Submitting two GPU uses of one buffer revision, replacing that revision, then checking lease and fence-controlled release…"
    thread(name="Peanuts-Buffer-Lease-Lifetime") {
     val result=try{JSONObject(NativeVulkanProbe.runGuestBufferLeaseLifetimeTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","bufferLeaseLifetimeJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      bufferLeaseStatus.text=if(result.optBoolean("ok"))
       "PASS · "+result.optString("deviceName")+" · 2 retained leases · revision replacement · first-fence retention · final release verified"
      else "FAILED · "+result.optString("stage")+" · "+result.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(bufferLeaseStatus)
  root.addView(label("The test retains the exact old Vulkan buffer revision across replacement. Two separately fenced submissions hold independent leases; collection must retain the retired resource after the first fence and release it only after the second fence and all leases are released. This validates the new explicit lease API, not yet the full renderer integration.",12f))
  root.addView(label("PHASE 0.89 · DRAW BUFFER LEASE HANDOFF",18f,true))
  val drawLeaseStatus=label("Draw-report lease handoff integration test not run yet.",13f)
  root.addView(Button(this).apply {
   text="RUN PHASE 0.89 · DRAW LEASE HANDOFF"
   setOnClickListener {
    isEnabled=false
    val button=this
    drawLeaseStatus.text="Submitting GPU work against retained vertex/index buffer revisions, replacing both revisions, and checking report/fence-controlled lifetime…"
    thread(name="Peanuts-Draw-Lease-Integration") {
     val result=try{JSONObject(NativeVulkanProbe.runGuestBufferDrawIntegrationTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","drawLeaseIntegrationJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      drawLeaseStatus.text=if(result.optBoolean("ok"))
       "PASS · "+result.optString("deviceName")+" · 2 draw-buffer leases · 2 fenced GPU submissions · both revisions replaced · release after fence/report release verified"
      else "FAILED · "+result.optString("stage")+" · "+result.optString("detail")
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(drawLeaseStatus)
  root.addView(label("This device test exercises the draw-report lease handoff helper with retained vertex/index buffer revisions, two real Vulkan transfer submissions, revision replacement, and fence-ordered collection. It validates buffer lifetime ownership and serial marking, not a complete graphics draw or production renderer submission path.",12f))
  root.addView(label("PHASE 0.90 · REAL GRAPHICS SUBMISSION LEASE LIFETIME",18f,true))
  val readinessStatusViews=mutableMapOf<RuntimeCapability,TextView>()
  val rendererLeaseStatus=label("Real indexed graphics draw lease lifecycle test not run yet.",13f)
  root.addView(Button(this).apply {
   text="RUN PHASE 0.90 · GRAPHICS DRAW LIFETIME"
   setOnClickListener {
    isEnabled=false
    val button=this
    rendererLeaseStatus.text="Building the validated guest indexed draw, submitting it to the graphics queue, replacing vertex/index revisions while pending, and checking fence-controlled release…"
    thread(name="Peanuts-Renderer-Lease-Lifecycle") {
     val result=try{JSONObject(NativeVulkanProbe.runGuestBufferRendererLifecycleTest())}
      catch(error:Throwable){JSONObject().put("ok",false).put("stage","rendererLeaseLifecycleJNI").put("detail",error.message?:error.javaClass.simpleName)}
     runOnUiThread {
      rendererLeaseStatus.text=if(result.optBoolean("ok"))
       "PASS · "+result.optString("deviceName")+" · actual vkCmdDrawIndexed · 2 leased buffers · revisions replaced while draw pending · retained before fence · released after fence/report release · "+result.optInt("coloredPixels")+" colored pixels"
      else "FAILED · "+result.optString("stage")+" · "+result.optString("detail")
      guestDrawIntegrationStatus.text=if(result.optBoolean("ok"))
       "PASS · guest pushbuffer → Maxwell draw validation → guest-VA snapshots → generic leased-buffer bridge → Vulkan indexed draw → fence/readback"
      else "FAILED · Phase 0.90 guest-draw integration · "+result.optString("stage")
      if(result.optBoolean("ok")){
       readinessStatusViews[RuntimeCapability.VULKAN_HOST_RENDERING]?.text=
        "VULKAN_HOST_RENDERING: PASS · on-device synthetic indexed draw and fence (Phase 0.90)"
       listOf(RuntimeCapability.TEGRA_ADDRESS_SPACE_MODEL,
        RuntimeCapability.GPU_BUFFER_RANGE_VALIDATION,
        RuntimeCapability.MAXWELL_DRAW_STATE_VALIDATION,
        RuntimeCapability.VULKAN_DRAW_DESCRIPTION_PREPARATION).forEach{capability->
        readinessStatusViews[capability]?.text=
         "${capability.name}: CI-TESTED + PASS · bounded synthetic device fixture (Phase 0.90)"
       }
      }
      button.isEnabled=true
     }
    }
   }
  })
  root.addView(rendererLeaseStatus)
  root.addView(label("This test uses the validated synthetic guest pushbuffer to build a real Vulkan graphics pipeline and indexed draw. The draw recorder binds leased vertex/index buffers; after queue submission, both cache revisions are replaced while the graphics fence is pending. The report remains alive through fence completion, then releases the old revisions. This validates the offscreen renderer's actual graphics submission path, not arbitrary Switch workloads or a complete NVN renderer.",12f))
  root.addView(label("RUNTIME READINESS",18f,true))
  root.addView(label("STATUS KEY · PASS = on-device diagnostic · CI-TESTED = host-native model tests · CI-TESTED + PASS = host CI coverage plus bounded synthetic on-device fixture · PARTIAL = diagnostic foundation",12f))
  RuntimeCapability.values().forEach{
   val statusView=label("${it.name}: ${readiness.statusLabel(it)}",13f)
   readinessStatusViews[it]=statusView
   root.addView(statusView)
  }
  root.addView(label("Vulkan host rendering, resource operations, and the synthetic guest-buffer indexed-draw integration are tested on this Android device. The four GPU-model rows are host-native CI models additionally exercised by this bounded synthetic device fixture; this does not validate arbitrary guest memory or live Switch commands. Hardware GMMU translation, Horizon services, guest CPU execution, game loading and Switch game execution are not implemented.",14f))
  val consoleRoot=LinearLayout(this).apply{
   orientation=LinearLayout.VERTICAL
   setPadding(dp(22),dp(20),dp(22),dp(20))
   setBackgroundColor(0xFF101318.toInt())
  }
  consoleRoot.addView(label("PEANUTS ATMOSPHERE · TEST CONSOLE",22f,true))
  consoleRoot.addView(label(BuildConfig.VERSION_NAME+" · "+host.manufacturer+" "+host.model+" · Android "+host.androidRelease+" / API "+host.apiLevel+" · "+host.supportedAbis.joinToString(),13f))
  consoleRoot.addView(label("Three controls only: select test inputs, run the consolidated automated suite, then export one JSON results file. Tests run sequentially. User-driven screen/lifecycle tests are reported separately, not marked as passed.",13f))
  unifiedInputStatus=label("Inputs · NSP/XCI: "+(if(selectedPackageUri!=null)"selected" else "not selected")+
   " · prod.keys: "+(if(selectedHeaderKeysUri!=null)"selected" else "not selected")+" · ARM64 ELF: not selected",13f)
  consoleRoot.addView(unifiedInputStatus)
  unifiedFilesButton=Button(this).apply{
   text="SELECT TEST INPUTS"
   setOnClickListener{beginUnifiedInputSelection()}
  }
  consoleRoot.addView(unifiedFilesButton)
  unifiedStatus=label(
   if(NativeVulkanProbe.isLoaded)"Ready · native runtime loaded. Run Gameplay Readiness Check (All-in-One) below."
   else "BLOCKED · native runtime failed to load: "+(NativeVulkanProbe.loadFailure?:"unknown linker error")+". Run the check to capture the failure.",
   14f)
  consoleRoot.addView(unifiedStatus)
  unifiedRunButton=Button(this).apply{
   text="RUN GAMEPLAY READINESS CHECK"
   setOnClickListener{runCompleteDiagnosticSuite(unifiedRunButton,unifiedStatus,unifiedExportButton)}
  }
  consoleRoot.addView(unifiedRunButton)
  unifiedCancelButton=Button(this).apply{
   text="CANCEL CURRENT SUITE"
   visibility=android.view.View.GONE
   setOnClickListener{
    unifiedSuiteCancelRequested=true
    isEnabled=false
    unifiedStatus.text="Cancellation requested · finishing the current bounded native test safely…"
   }
  }
  consoleRoot.addView(unifiedCancelButton)
  unifiedExportButton=Button(this).apply{
   text="EXPORT RESULTS JSON"
   isEnabled=false
   setOnClickListener{exportUnifiedDiagnosticReport()}
  }
  consoleRoot.addView(unifiedExportButton)
  switchDeviceSummary=
   "${host.manufacturer} / ${host.model}\nAndroid ${host.androidRelease} (API ${host.apiLevel})\nABI: ${host.supportedAbis.joinToString()}\nRAM: ${host.totalMemoryBytes/mib} MiB total · ${host.availableMemoryBytes/mib} MiB available\n$guestMemorySummary"
  val homeActions=SwitchHomeActions(
   onLaunchGame={game->launchGameFromLibrary(game)},
   onSelectGameFolder={
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply{
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
    }
    runCatching{startActivityForResult(picker,9068)}.onFailure{err->
     showLaunchErrorDialog("Could Not Open Folder Picker",err.message?:err.javaClass.simpleName)
    }
   },
   onClearGameFolder={
    releaseLibraryTreeReadPermission(gameLibraryTreeUri)
    gameLibraryTreeUri=null
    gameFolderLabel=""
    folderGames=emptyList()
    getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit().remove(GAME_FOLDER_URI_KEY).apply()
    PeanutsLogStore.info("Cleared game library folder selection")
    scanGameLibraryFoldersAsync()
   },
   onSelectUpdatesFolder={openLibraryFolderPicker(9070,"Updates")},
   onClearUpdatesFolder={
    releaseLibraryTreeReadPermission(updateLibraryTreeUri)
    updateLibraryTreeUri=null
    getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit().remove(UPDATE_FOLDER_URI_KEY).apply()
    scanGameLibraryFoldersAsync()
   },
   onSelectDlcFolder={openLibraryFolderPicker(9071,"DLC")},
   onClearDlcFolder={
    releaseLibraryTreeReadPermission(dlcLibraryTreeUri)
    dlcLibraryTreeUri=null
    getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit().remove(DLC_FOLDER_URI_KEY).apply()
    scanGameLibraryFoldersAsync()
   },
   onSelectModFolder={game->openModFolderPicker(game)},
   onClearModFolder={game->clearModFolderForGame(game)},
   onSelectCheatFile={game->openCheatFilePicker(game)},
   onClearCheatFile={game->clearCheatFileForGame(game)},
   onPauseCheats={game->setActiveTitleCheatsPaused(game,true)},
   onResumeCheats={game->setActiveTitleCheatsPaused(game,false)},
   onSelectPackage={
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
    }
    startActivityForResult(picker,9061)
   },
   onOpenRustShellBringUp={
    startActivity(Intent(this@MainActivity,PeanutsGameActivity::class.java))
   },
   onSelectTurnipDriver={
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
    }
    startActivityForResult(picker,9066)
   },
   onUseSystemVulkan={clearCustomTurnipSelection()},
   onSelectProdKeys={
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
    }
    startActivityForResult(picker,9062)
   },
   onSelectTitleKeys={
    val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
     addCategory(Intent.CATEGORY_OPENABLE)
     type="*/*"
     addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
    }
    startActivityForResult(picker,9067)
   },
   onClearTitleKeys={
    selectedTitleKeysUri=null
    getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit().remove(TITLE_KEY_URI_KEY).apply()
    titleKeysSelectionStatus.text="Optional title.keys cleared."
    refreshSwitchHome()
   },
   onRunAllTests={
    if(!fullDiagnosticSuiteRunning){
     latestSettingsTestSummary="Running Gameplay Readiness Check (All-in-One)…"
     runCompleteDiagnosticSuite(unifiedRunButton,unifiedStatus,unifiedExportButton)
     refreshSwitchHome()
    }
   },
   onExportLogs={beginExportLogs()},
   onToggleAudioMute={
    audioMutedPref=!audioMutedPref
    getSharedPreferences(PeanutsGameActivity.PREFS_GAME_UI,MODE_PRIVATE).edit()
     .putBoolean(PeanutsGameActivity.KEY_AUDIO_MUTED,audioMutedPref).apply()
    if(NativeVulkanProbe.isLoaded)NativeVulkanProbe.setRustShellAudioMuted(audioMutedPref)
    PeanutsLogStore.info("Audio mute set to $audioMutedPref")
    refreshSwitchHome()
   },
   onToggleTouchControls={
    touchControlsPref=!touchControlsPref
    getSharedPreferences(PeanutsGameActivity.PREFS_GAME_UI,MODE_PRIVATE).edit()
     .putBoolean(PeanutsGameActivity.KEY_TOUCH_CONTROLS,touchControlsPref).apply()
    refreshSwitchHome()
   },
   onStartCpuSession={startAuthenticatedTitleSession()},
   onStopTitleSession={requestStopAuthenticatedTitleSession()},
  )
  try{
   val diagnosticsRoot=TextView(this).apply{
     text="Legacy phase-based diagnostics are retired. Use Gameplay Readiness Check (All-in-One) from Settings."
     setTextColor(0xFFECEFF4.toInt())
     setPadding(dp(24),dp(24),dp(24),dp(24))
    }
    val homeView=SwitchHomeView(this,consoleRoot,diagnosticsRoot,homeActions,buildSwitchHomeState())
   switchHomeView=homeView
   val statusWatcher=object:TextWatcher{
    override fun beforeTextChanged(s:CharSequence?,start:Int,count:Int,after:Int){}
    override fun onTextChanged(s:CharSequence?,start:Int,before:Int,count:Int){}
    override fun afterTextChanged(s:Editable?){scheduleSwitchHomeRefresh()}
   }
   listOf(
    packageSelectionStatus,
    headerKeysSelectionStatus,
    titleKeysSelectionStatus,
    turnipDriverStatus,
    authenticatedTitleSessionStatus,
    unifiedStatus,
   ).forEach{it.addTextChangedListener(statusWatcher)}
   setContentView(homeView)
   applyImmersiveMode()
  }catch(error:Throwable){
   val trace=android.util.Log.getStackTraceString(error)
   android.util.Log.e("PeanutsCrash","SwitchHomeView startup failed",error)
   val crashBox=LinearLayout(this).apply{
    orientation=LinearLayout.VERTICAL
    setPadding(dp(20),dp(24),dp(20),dp(24))
    setBackgroundColor(0xFF1A1010.toInt())
   }
   crashBox.addView(label("STARTUP CRASH TRACE",20f,true))
   crashBox.addView(Button(this).apply{
    text="COPY CRASH LOG"
    setOnClickListener{
     val clipboard=getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
     clipboard.setPrimaryClip(ClipData.newPlainText("Peanuts crash log",trace))
    }
   })
   crashBox.addView(label(trace,11f))
   setContentView(ScrollView(this).apply{addView(crashBox)})
  }
  val phase093gPrefs=getSharedPreferences(PHASE093G_PREFS,MODE_PRIVATE)
  val savedPhase093gReport=phase093gPrefs.getString(PHASE093G_REPORT_KEY,"").orEmpty()
  if(savedPhase093gReport.isNotBlank())applyActivityDestructionNegativeReport(savedPhase093gReport)
  restorePhase093hCheckpoint()
  if(phase093gPrefs.getBoolean(PHASE093G_PENDING_KEY,false)){
   phase093gReportPollAttempts=0
   monitor.removeCallbacks(phase093gReportPoll)
   monitor.postDelayed(phase093gReportPoll,100L)
  }
  if(phase091lBootstrapFailure.isNotEmpty()){
   phase091lStatus?.text="FAILED · "+phase091lBootstrapFailure
   val failedReport=buildPhase091lReport(false,"checkpointRestore",phase091lBootstrapFailure)
   val json=failedReport.toString(2)
   latestPhase091lJson=json
   phase091lSaveButton?.isEnabled=phase091lPreferences().edit().putString(PHASE091L_REPORT_KEY,json).commit()
  }else if(phase091lActive&&phase091lAwaitingSurface){
   phase091lStatus?.text="RECOVERED · process "+phase091lSessionsCompleted+" of 4 · old PID "+phase091lLastPid+" → new PID "+phase091lCurrentPid+" · waiting for new SurfaceView callbacks…"
   phase091lStartButton?.isEnabled=false
   phase091lArmButton?.isEnabled=false
   phase091lAppInfoButton?.isEnabled=false
   monitor.removeCallbacks(phase091lSurfaceTimeout)
   monitor.postDelayed(phase091lSurfaceTimeout,15000L)
   monitor.removeCallbacks(monitorTask)
   monitor.post(monitorTask)
  }else if(phase091lActive&&phase091lStage=="SESSION_COMPLETE_AWAITING_ARM"){
   phase091lStartButton?.isEnabled=false
   phase091lArmButton?.isEnabled=true
  }else if(phase091lActive&&phase091lStage=="READY_FOR_BACKGROUND_KILL"){
   phase091lStartButton?.isEnabled=false
   phase091lArmButton?.isEnabled=false
   phase091lAppInfoButton?.isEnabled=true
  }

  if(phase091kBootstrapFailure.isNotEmpty()){
   phase091kStatus?.text="FAILED · "+phase091kBootstrapFailure
   presentationStatus.text="Phase 0.91K could not restore its same-process checkpoint."
  }else if(phase091kActive&&phase091kAwaitingSurface){
   phase091kStatus?.text="Activity "+phase091kRecreatedActivities+"/3 recreated · waiting for the new SurfaceView surface…"
   monitor.removeCallbacks(phase091kSurfaceTimeout)
   monitor.postDelayed(phase091kSurfaceTimeout,15000L)
   monitor.removeCallbacks(monitorTask)
   monitor.post(monitorTask)
  }
 }
 private fun phase091kSnapshot():Bundle{
  return Bundle().apply{
   putBoolean("active",phase091kActive)
   putBoolean("pendingRecreate",phase091kPendingRecreate)
   putInt("processId",phase091kProcessId)
   putInt("recreateRequests",phase091kRecreateRequests)
   putInt("recreatedActivities",phase091kRecreatedActivities)
   putInt("pauseCallbacks",phase091kPauseCallbacks)
   putInt("stopCallbacks",phase091kStopCallbacks)
   putInt("destroyCallbacks",phase091kDestroyCallbacks)
   putInt("startCallbacks",phase091kStartCallbacks)
   putInt("resumeCallbacks",phase091kResumeCallbacks)
   putInt("surfaceCreatedCallbacks",phase091kSurfaceCreatedCallbacks)
   putInt("surfaceChangedCallbacks",phase091kSurfaceChangedCallbacks)
   putInt("sessionsCompleted",phase091kSessionsCompleted)
   putLong("presentRequests",phase091kPresentRequests)
   putLong("vkErrors",phase091kVkErrors)
   putLong("baselineInstancesCreated",phase091kBaselineInstancesCreated)
   putLong("baselineInstancesDestroyed",phase091kBaselineInstancesDestroyed)
   putLong("baselineDevicesCreated",phase091kBaselineDevicesCreated)
   putLong("baselineDevicesDestroyed",phase091kBaselineDevicesDestroyed)
   putLong("baselineWindowsAcquired",phase091kBaselineWindowsAcquired)
   putLong("baselineWindowsReleased",phase091kBaselineWindowsReleased)
   putLong("baselineCleanupFailures",phase091kBaselineCleanupFailures)
  }
 }
 private fun persistPhase091kState(){
  if(phase091kActive)phase091kProcessState=Bundle(phase091kSnapshot())
 }
 private fun restorePhase091kState(savedInstanceState:Bundle?){
  val state=phase091kProcessState?:savedInstanceState?.getBundle(PHASE091K_STATE_KEY)?:return
  if(!state.getBoolean("active"))return
  val savedPid=state.getInt("processId",0)
  if(savedPid!=android.os.Process.myPid()){
   phase091kBootstrapFailure="PROCESS_CHANGED · saved PID "+savedPid+" · current PID "+android.os.Process.myPid()+" · process-death recovery belongs to Phase 0.91L"
   phase091kProcessState=null
   return
  }
  if(!state.getBoolean("pendingRecreate")){
   phase091kBootstrapFailure="UNEXPECTED_ACTIVITY_RECREATION · no Phase 0.91K recreation request was pending"
   phase091kProcessState=null
   return
  }
  phase091kActive=true
  phase091kPendingRecreate=false
  phase091kAwaitingSurface=true
  phase091kSessionRunning=false
  phase091kCurrentActivityRestored=true
  phase091kStartCountedThisActivity=false
  phase091kResumeCountedThisActivity=false
  phase091kSurfaceCreatedThisActivity=false
  phase091kSurfaceChangedThisActivity=false
  phase091kProcessId=savedPid
  phase091kRecreateRequests=state.getInt("recreateRequests")
  phase091kRecreatedActivities=state.getInt("recreatedActivities")+1
  phase091kPauseCallbacks=state.getInt("pauseCallbacks")
  phase091kStopCallbacks=state.getInt("stopCallbacks")
  phase091kDestroyCallbacks=state.getInt("destroyCallbacks")
  phase091kStartCallbacks=state.getInt("startCallbacks")
  phase091kResumeCallbacks=state.getInt("resumeCallbacks")
  phase091kSurfaceCreatedCallbacks=state.getInt("surfaceCreatedCallbacks")
  phase091kSurfaceChangedCallbacks=state.getInt("surfaceChangedCallbacks")
  phase091kSessionsCompleted=state.getInt("sessionsCompleted")
  phase091kPresentRequests=state.getLong("presentRequests")
  phase091kVkErrors=state.getLong("vkErrors")
  phase091kBaselineInstancesCreated=state.getLong("baselineInstancesCreated")
  phase091kBaselineInstancesDestroyed=state.getLong("baselineInstancesDestroyed")
  phase091kBaselineDevicesCreated=state.getLong("baselineDevicesCreated")
  phase091kBaselineDevicesDestroyed=state.getLong("baselineDevicesDestroyed")
  phase091kBaselineWindowsAcquired=state.getLong("baselineWindowsAcquired")
  phase091kBaselineWindowsReleased=state.getLong("baselineWindowsReleased")
  phase091kBaselineCleanupFailures=state.getLong("baselineCleanupFailures")
  presentationRunning=true
  persistPhase091kState()
 }
 private fun startPhase091k(button:Button,status:TextView){
  if(presentationRunning||phase091kActive||phase091jRunning){
   status.text="Another presentation or lifecycle test is already running."
   return
  }
  val surface=activeSurface
  if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){
   status.text="Surface not ready. Wait for the SurfaceView, then retry."
   return
  }
  val baseline=try{JSONObject(NativeVulkanProbe.surfaceStats())}
   catch(error:Throwable){status.text="FAILED · surfaceStats · "+(error.message?:error.javaClass.simpleName);return}
  phase091kActive=true
  phase091kPendingRecreate=false
  phase091kAwaitingSurface=false
  phase091kSessionRunning=false
  phase091kCurrentActivityRestored=false
  phase091kBootstrapFailure=""
  phase091kProcessId=android.os.Process.myPid()
  phase091kRecreateRequests=0
  phase091kRecreatedActivities=0
  phase091kPauseCallbacks=0
  phase091kStopCallbacks=0
  phase091kDestroyCallbacks=0
  phase091kStartCallbacks=0
  phase091kResumeCallbacks=0
  phase091kSurfaceCreatedCallbacks=0
  phase091kSurfaceChangedCallbacks=0
  phase091kSessionsCompleted=0
  phase091kPresentRequests=0L
  phase091kVkErrors=0L
  phase091kBaselineInstancesCreated=baseline.optLong("vulkanInstancesCreatedTotal")
  phase091kBaselineInstancesDestroyed=baseline.optLong("vulkanInstancesDestroyedTotal")
  phase091kBaselineDevicesCreated=baseline.optLong("vulkanDevicesCreatedTotal")
  phase091kBaselineDevicesDestroyed=baseline.optLong("vulkanDevicesDestroyedTotal")
  phase091kBaselineWindowsAcquired=baseline.optLong("nativeWindowsAcquiredTotal")
  phase091kBaselineWindowsReleased=baseline.optLong("nativeWindowsReleasedTotal")
  phase091kBaselineCleanupFailures=baseline.optLong("surfaceCleanupFailures")
  automationRunning=false
  automationCancelRequested=false
  presentationRunning=true
  button.isEnabled=false
  status.text="Starting initial Vulkan session · 3 explicit Activity.recreate() cycles will follow…"
  persistPhase091kState()
  monitor.removeCallbacks(monitorTask)
  monitor.post(monitorTask)
  beginPhase091kRendererSession("initialActivity")
 }
 private fun beginPhase091kRendererSession(stage:String){
  if(!phase091kActive||phase091kSessionRunning)return
  val target=activeSurface
  val width=surfaceWidth
  val height=surfaceHeight
  if(target==null||!target.isValid||width<=0||height<=0){
   failPhase091k("surfaceUnavailable:"+stage,"No valid SurfaceView surface was available for the Vulkan session.")
   return
  }
  phase091kSessionRunning=true
  presentationRunning=true
  automationCancelRequested=false
  thread(name="Peanuts-Activity-Recreate-Vulkan"){
   val report=try{
    JSONObject(NativeVulkanProbe.present(target,width,height,1,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))
   }catch(error:Throwable){
    JSONObject().put("ok",false).put("stage","rendererException").put("detail",error.message?:error.javaClass.simpleName)
   }
   runOnUiThread{
    phase091kSessionRunning=false
    if(!phase091kActive)return@runOnUiThread
    if(automationCancelRequested||report.optBoolean("stopped")){
     failPhase091k("rendererInterrupted:"+stage,"The Activity was backgrounded or the renderer was stopped during the Vulkan recovery session. "+report.toString())
     return@runOnUiThread
    }
    if(!report.optBoolean("ok")||report.optLong("presentRequestsSubmitted")<=0L||report.optLong("vkErrors")!=0L){
     failPhase091k("rendererFailed:"+stage+":"+report.optString("stage","unknown"),report.toString())
     return@runOnUiThread
    }
    phase091kSessionsCompleted++
    phase091kPresentRequests+=report.optLong("presentRequestsSubmitted")
    phase091kVkErrors+=report.optLong("vkErrors")
    persistPhase091kState()
    if(phase091kRecreatedActivities<3)requestPhase091kActivityRecreation()
    else finishPhase091k()
   }
  }
 }
 private fun requestPhase091kActivityRecreation(){
  if(!phase091kActive||phase091kPendingRecreate)return
  phase091kPendingRecreate=true
  phase091kAwaitingSurface=false
  phase091kRecreateRequests++
  persistPhase091kState()
  phase091kStatus?.text="Renderer session "+phase091kSessionsCompleted+"/4 passed · requesting Activity recreation "+phase091kRecreateRequests+"/3…"
  monitor.postDelayed({
   if(!phase091kActive||!phase091kPendingRecreate)return@postDelayed
   try{recreate()}
   catch(error:Throwable){failPhase091k("Activity.recreateException",error.message?:error.javaClass.simpleName)}
  },250L)
 }
 private fun finishPhase091k(){
  if(!phase091kActive)return
  val stats=try{JSONObject(NativeVulkanProbe.surfaceStats())}
   catch(error:Throwable){failPhase091k("finalSurfaceStats",error.message?:error.javaClass.simpleName);return}
  val expectedSessions=4L
  val instanceCreated=stats.optLong("vulkanInstancesCreatedTotal")-phase091kBaselineInstancesCreated
  val instanceDestroyed=stats.optLong("vulkanInstancesDestroyedTotal")-phase091kBaselineInstancesDestroyed
  val deviceCreated=stats.optLong("vulkanDevicesCreatedTotal")-phase091kBaselineDevicesCreated
  val deviceDestroyed=stats.optLong("vulkanDevicesDestroyedTotal")-phase091kBaselineDevicesDestroyed
  val windowAcquired=stats.optLong("nativeWindowsAcquiredTotal")-phase091kBaselineWindowsAcquired
  val windowReleased=stats.optLong("nativeWindowsReleasedTotal")-phase091kBaselineWindowsReleased
  val cleanupFailures=stats.optLong("surfaceCleanupFailures")-phase091kBaselineCleanupFailures
  val callbacksValid=phase091kRecreateRequests==3&&phase091kRecreatedActivities==3&&phase091kPauseCallbacks>=3&&
   phase091kStopCallbacks>=3&&phase091kDestroyCallbacks>=3&&phase091kStartCallbacks>=3&&
   phase091kResumeCallbacks>=3&&phase091kSurfaceCreatedCallbacks>=3&&phase091kSurfaceChangedCallbacks>=3
  val handlesBalanced=instanceCreated==expectedSessions&&instanceDestroyed==expectedSessions&&
   deviceCreated==expectedSessions&&deviceDestroyed==expectedSessions&&
   windowAcquired==expectedSessions&&windowReleased==expectedSessions&&
   stats.optLong("activeVulkanInstances")==0L&&stats.optLong("activeVulkanDevices")==0L&&
   stats.optLong("activeNativeWindows")==0L&&cleanupFailures==0L&&!stats.optBoolean("running")
  val sessionsValid=phase091kSessionsCompleted==4&&phase091kPresentRequests>0L&&phase091kVkErrors==0L
  val passed=callbacksValid&&handlesBalanced&&sessionsValid
  val summary="cycles "+phase091kRecreatedActivities+"/3 · pause/stop/destroy "+phase091kPauseCallbacks+"/"+phase091kStopCallbacks+"/"+phase091kDestroyCallbacks+
   " · start/resume "+phase091kStartCallbacks+"/"+phase091kResumeCallbacks+
   " · new SurfaceView created/changed "+phase091kSurfaceCreatedCallbacks+"/"+phase091kSurfaceChangedCallbacks+
   " · Vulkan sessions "+phase091kSessionsCompleted+"/4 · presents "+phase091kPresentRequests+
   " · VkInstance "+instanceCreated+"/"+instanceDestroyed+" · VkDevice "+deviceCreated+"/"+deviceDestroyed+
   " · ANativeWindow "+windowAcquired+"/"+windowReleased+" · active handles "+
   stats.optLong("activeVulkanInstances")+"/"+stats.optLong("activeVulkanDevices")+"/"+stats.optLong("activeNativeWindows")+
   " · cleanup failures "+cleanupFailures
  phase091kActive=false
  phase091kPendingRecreate=false
  phase091kAwaitingSurface=false
  phase091kSessionRunning=false
  presentationRunning=false
  automationCancelRequested=false
  monitor.removeCallbacks(monitorTask)
  monitor.removeCallbacks(phase091kSurfaceTimeout)
  phase091kProcessState=null
  phase091kStatus?.text=if(passed)"PASS · 3/3 explicit Activity recreations in one process · "+summary else "FAILED · lifecycle or native handle assertions · "+summary
  presentationStatus.text=if(passed)"Phase 0.91K PASS · "+phase091kPresentRequests+" successful Vulkan present requests across recreated Activities." else "Phase 0.91K failed · "+summary
  liveStats.text="Activity recreation: "+phase091kRecreatedActivities+"/3 · Vulkan sessions: "+phase091kSessionsCompleted+"/4 · "+summary
  phase091kButton?.isEnabled=true
 }
 private fun failPhase091k(stage:String,detail:String){
  phase091kActive=false
  phase091kPendingRecreate=false
  phase091kAwaitingSurface=false
  phase091kSessionRunning=false
  presentationRunning=false
  automationCancelRequested=true
  monitor.removeCallbacks(monitorTask)
  monitor.removeCallbacks(phase091kSurfaceTimeout)
  phase091kProcessState=null
  phase091kStatus?.text="FAILED · "+stage+" · "+detail
  presentationStatus.text="Phase 0.91K failed · "+stage
  phase091kButton?.isEnabled=true
  if(NativeVulkanProbe.isLoaded)NativeVulkanProbe.stopSurface()
 }
 private fun cancelPhase091k(){
  if(!phase091kActive)return
  automationCancelRequested=true
  phase091kActive=false
  phase091kPendingRecreate=false
  phase091kAwaitingSurface=false
  phase091kSessionRunning=false
  presentationRunning=false
  monitor.removeCallbacks(monitorTask)
  monitor.removeCallbacks(phase091kSurfaceTimeout)
  phase091kProcessState=null
  NativeVulkanProbe.stopSurface()
  phase091kStatus?.text="CANCELLED · Phase 0.91K stopped by user."
  presentationStatus.text="Phase 0.91K cancelled."
  phase091kButton?.isEnabled=true
 }
 private fun phase091lPreferences()=getSharedPreferences(PHASE091L_PREFS,Context.MODE_PRIVATE)
 private fun buildPhase091lReport(passed:Boolean,failureStage:String,failureDetail:String):JSONObject{
  val tokens=mutableSetOf<String>()
  val pids=mutableSetOf<Int>()
  for(i in 0 until phase091lSessionRecords.length()){
   val record=phase091lSessionRecords.optJSONObject(i)?:continue
   record.optString("processToken").takeIf{it.isNotBlank()}?.let{tokens.add(it)}
   val pid=record.optInt("pid",0)
   if(pid>0)pids.add(pid)
  }
  return JSONObject()
   .put("schema","peanuts-atmosphere-process-cold-relaunch-v1")
   .put("testPhase","0.91L")
   .put("testRunId",phase091lRunId)
   .put("appVersion",BuildConfig.VERSION_NAME)
   .put("appVersionCode",BuildConfig.VERSION_CODE)
   .put("deviceManufacturer",android.os.Build.MANUFACTURER)
   .put("deviceModel",android.os.Build.MODEL)
   .put("androidRelease",android.os.Build.VERSION.RELEASE)
   .put("apiLevel",android.os.Build.VERSION.SDK_INT)
   .put("testSemantics","PASS means three App Info handoffs were initiated, the operator performed the prescribed Android Force stop procedure, three fresh process instances were observed after relaunch, and all four isolated Vulkan sessions completed with balanced native handles. The app cannot directly observe the Force stop tap itself.")
   .put("forceStopActionObservedByApp",false)
   .put("appInfoSettingsOpenedCount",phase091lAppInfoOpenedCount)
   .put("appInfoSettingsOpenedForCurrentTransition",phase091lAppInfoSettingsOpened)
   .put("testPassed",passed)
   .put("failureStage",failureStage)
   .put("failureDetail",failureDetail)
   .put("processDeathsCompleted",phase091lProcessDeaths)
   .put("sessionsCompleted",phase091lSessionsCompleted)
   .put("uniqueProcessInstances",tokens.size)
   .put("distinctProcessIds",pids.size)
   .put("totalPresentRequests",phase091lTotalPresentRequests)
   .put("totalVkErrors",phase091lTotalVkErrors)
   .put("startedAtEpochMs",phase091lStartedAtEpochMs)
   .put("finishedAtEpochMs",System.currentTimeMillis())
   .put("sessions",JSONArray(phase091lSessionRecords.toString()))
 }
 private fun persistPhase091lCheckpoint(nextStage:String=phase091lStage):Boolean{
  phase091lStage=nextStage
  return try{
   val state=JSONObject()
    .put("schema",2)
    .put("active",phase091lActive)
    .put("stage",phase091lStage)
    .put("runId",phase091lRunId)
    .put("startedAtEpochMs",phase091lStartedAtEpochMs)
    .put("appInfoSettingsOpened",phase091lAppInfoSettingsOpened)
    .put("appInfoOpenedCount",phase091lAppInfoOpenedCount)
    .put("processDeathsCompleted",phase091lProcessDeaths)
    .put("sessionsCompleted",phase091lSessionsCompleted)
    .put("totalPresentRequests",phase091lTotalPresentRequests)
    .put("totalVkErrors",phase091lTotalVkErrors)
    .put("lastPid",phase091lLastPid)
    .put("lastToken",phase091lLastToken)
    .put("currentPid",phase091lCurrentPid)
    .put("currentToken",phase091lCurrentToken)
    .put("sessions",JSONArray(phase091lSessionRecords.toString()))
   phase091lPreferences().edit().putString(PHASE091L_STATE_KEY,state.toString()).commit()
  }catch(_:Throwable){false}
 }
 private fun phase091lNativeCountersAreFresh(stats:JSONObject):Boolean{
  val counters=listOf(
   "vulkanInstancesCreatedTotal","vulkanInstancesDestroyedTotal","activeVulkanInstances",
   "vulkanDevicesCreatedTotal","vulkanDevicesDestroyedTotal","activeVulkanDevices",
   "nativeWindowsAcquiredTotal","nativeWindowsReleasedTotal","activeNativeWindows",
   "surfaceCleanupFailures","presentRequestsSubmitted","vkErrors"
  )
  return stats.has("running")&&!stats.optBoolean("running")&&counters.all{stats.has(it)&&stats.optLong(it)==0L}
 }
 private fun restorePhase091lCheckpoint(){
  val raw=try{phase091lPreferences().getString(PHASE091L_STATE_KEY,null)}catch(_:Throwable){null}?:return
  val state=try{JSONObject(raw)}catch(error:Throwable){
   phase091lBootstrapFailure="INVALID_PERSISTED_CHECKPOINT · "+(error.message?:error.javaClass.simpleName)
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
   return
  }
  if(!state.optBoolean("active")){
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
   return
  }
  val savedStage=state.optString("stage","unknown")
  val savedDeaths=state.optInt("processDeathsCompleted",-1)
  val savedSessions=state.optInt("sessionsCompleted",-1)
  val savedRecords=state.optJSONArray("sessions")
  val lastRecord=if(savedRecords!=null&&savedRecords.length()>0)savedRecords.optJSONObject(savedRecords.length()-1) else null
  if(state.optInt("schema")!=2||savedStage!="READY_FOR_BACKGROUND_KILL"||
     state.optString("runId").isBlank()||state.optLong("startedAtEpochMs",0L)<=0L||
     !state.optBoolean("appInfoSettingsOpened")||
     state.optInt("appInfoOpenedCount",-1)!=savedDeaths+1||
     savedDeaths !in 0..2||savedSessions!=savedDeaths+1||
     savedRecords==null||savedRecords.length()!=savedSessions||
     lastRecord==null||lastRecord.optInt("pid")!=state.optInt("lastPid")||
     lastRecord.optString("processToken")!=state.optString("lastToken")){
   phase091lBootstrapFailure="INVALID_OR_UNEXPECTED_CHECKPOINT · stage "+savedStage+
    " · deaths "+savedDeaths+" · sessions "+savedSessions+" · records "+(savedRecords?.length()?:-1)
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
   return
  }
  val oldToken=state.optString("lastToken","")
  val oldPid=state.optInt("lastPid",0)
  val lastSessionHandlesValid=lastRecord.optLong("presentRequests")>0L&&lastRecord.optLong("vkErrors")==0L&&
   lastRecord.optLong("cleanupFailures")==0L&&
   lastRecord.optJSONArray("instanceCreateDestroy")?.let{it.optLong(0)==1L&&it.optLong(1)==1L}==true&&
   lastRecord.optJSONArray("deviceCreateDestroy")?.let{it.optLong(0)==1L&&it.optLong(1)==1L}==true&&
   lastRecord.optJSONArray("nativeWindowAcquireRelease")?.let{it.optLong(0)==1L&&it.optLong(1)==1L}==true&&
   lastRecord.optJSONArray("activeHandlesAfterSession")?.let{it.optLong(0)==0L&&it.optLong(1)==0L&&it.optLong(2)==0L}==true
  if(!lastSessionHandlesValid){
   phase091lBootstrapFailure="PREVIOUS_PROCESS_NATIVE_CHECKPOINT_INVALID · "+lastRecord.toString()
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
   return
  }
  if(oldToken.isBlank()||oldToken==PROCESS_INSTANCE_TOKEN){
   phase091lBootstrapFailure="PROCESS_INSTANCE_NOT_CHANGED · old PID/token "+oldPid+"/"+oldToken+" · current PID/token "+android.os.Process.myPid()+"/"+PROCESS_INSTANCE_TOKEN
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
   return
  }
  val freshStats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
   phase091lBootstrapFailure="NEW_PROCESS_NATIVE_STATS_FAILED · "+(error.message?:error.javaClass.simpleName)
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
   return
  }
  if(!phase091lNativeCountersAreFresh(freshStats)){
   phase091lBootstrapFailure="NEW_PROCESS_NATIVE_STATE_NOT_CLEAN · "+freshStats.toString()
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
   return
  }
  phase091lActive=true
  phase091lRunId=state.optString("runId")
  phase091lStartedAtEpochMs=state.optLong("startedAtEpochMs")
  phase091lAppInfoSettingsOpened=true
  phase091lAppInfoOpenedCount=state.optInt("appInfoOpenedCount")
  phase091lProcessDeaths=state.optInt("processDeathsCompleted")+1
  phase091lSessionsCompleted=state.optInt("sessionsCompleted")
  phase091lTotalPresentRequests=state.optLong("totalPresentRequests")
  phase091lTotalVkErrors=state.optLong("totalVkErrors")
  phase091lSessionRecords=JSONArray(state.optJSONArray("sessions")?.toString()?: "[]")
  phase091lLastPid=oldPid
  phase091lLastToken=oldToken
  phase091lCurrentPid=android.os.Process.myPid()
  phase091lCurrentToken=PROCESS_INSTANCE_TOKEN
  phase091lCurrentBaseline=freshStats
  phase091lSurfaceCreatedThisProcess=false
  phase091lSurfaceChangedThisProcess=false
  phase091lAwaitingSurface=true
  phase091lStage="WAITING_FOR_SURFACE"
  presentationRunning=true
  automationCancelRequested=false
  if(!persistPhase091lCheckpoint()){
   phase091lActive=false
   phase091lAwaitingSurface=false
   phase091lBootstrapFailure="CHECKPOINT_RESTORE_COMMIT_FAILED"
   phase091lPreferences().edit().remove(PHASE091L_STATE_KEY).commit()
  }
 }
 private fun startPhase091l(button:Button,status:TextView){
  if(presentationRunning||phase091jRunning||phase091kActive||phase091lActive){
   status.text="Another renderer or lifecycle test is already running."
   return
  }
  val surface=activeSurface
  if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){
   status.text="Surface not ready. Wait for the SurfaceView, then retry."
   return
  }
  val baseline=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
   status.text="FAILED · surfaceStats · "+(error.message?:error.javaClass.simpleName)
   return
  }
  if(!baseline.has("pendingGpuFenceSampleAgeMs")||baseline.optBoolean("running")||baseline.optLong("pendingGpuSubmissions")!=0L||baseline.optLong("activeVulkanInstances")!=0L||
     baseline.optLong("activeVulkanDevices")!=0L||baseline.optLong("activeNativeWindows")!=0L){
   status.text="FAILED · native renderer is not idle · active instance/device/window "+
    baseline.optLong("activeVulkanInstances")+"/"+baseline.optLong("activeVulkanDevices")+"/"+baseline.optLong("activeNativeWindows")
   return
  }
  phase091lActive=true
  phase091lStage="SESSION_RUNNING"
  phase091lRunId=UUID.randomUUID().toString()
  phase091lStartedAtEpochMs=System.currentTimeMillis()
  phase091lAppInfoSettingsOpened=false
  phase091lAppInfoOpenedCount=0
  latestPhase091lJson=""
  phase091lSaveButton?.isEnabled=false
  if(!phase091lPreferences().edit().remove(PHASE091L_REPORT_KEY).commit()){
   status.text="FAILED · could not clear the previous report before starting a new run."
   return
  }
  phase091lProcessDeaths=0
  phase091lSessionsCompleted=0
  phase091lTotalPresentRequests=0L
  phase091lTotalVkErrors=0L
  phase091lLastPid=android.os.Process.myPid()
  phase091lLastToken=PROCESS_INSTANCE_TOKEN
  phase091lCurrentPid=android.os.Process.myPid()
  phase091lCurrentToken=PROCESS_INSTANCE_TOKEN
  phase091lCurrentBaseline=baseline
  phase091lSessionRecords=JSONArray()
  phase091lSurfaceCreatedThisProcess=true
  phase091lSurfaceChangedThisProcess=true
  phase091lAwaitingSurface=false
  presentationRunning=true
  automationRunning=false
  automationCancelRequested=false
  maxThermalStatus=currentThermalStatus()
  phase091lStartButton?.isEnabled=false
  phase091lArmButton?.isEnabled=false
  phase091lAppInfoButton?.isEnabled=false
  status.text="Starting process 1/4 · validating a Vulkan session before arming process termination…"
  monitor.removeCallbacks(monitorTask)
  monitor.post(monitorTask)
  if(!persistPhase091lCheckpoint("SESSION_RUNNING")){
   failPhase091l("checkpointCommitFailed","Could not durably save the initial process checkpoint.")
   return
  }
  beginPhase091lRendererSession("initialProcess")
 }
 private fun beginPhase091lRendererSession(stage:String){
  if(!phase091lActive||phase091lStage!="WAITING_FOR_SURFACE"&&phase091lStage!="SESSION_RUNNING")return
  if(!phase091lSurfaceCreatedThisProcess||!phase091lSurfaceChangedThisProcess)return
  val target=activeSurface
  val width=surfaceWidth
  val height=surfaceHeight
  if(target==null||!target.isValid||width<=0||height<=0){
   failPhase091l("surfaceUnavailable:"+stage,"No valid new-process SurfaceView surface was available.")
   return
  }
  phase091lAwaitingSurface=false
  phase091lStage="SESSION_RUNNING"
  phase091lCurrentPid=android.os.Process.myPid()
  phase091lCurrentToken=PROCESS_INSTANCE_TOKEN
  if(!persistPhase091lCheckpoint("SESSION_RUNNING")){
   failPhase091l("checkpointCommitFailed","Could not persist the active renderer stage.")
   return
  }
  presentationRunning=true
  automationCancelRequested=false
  thread(name="Peanuts-Process-Death-Vulkan"){
   val report=try{
    JSONObject(NativeVulkanProbe.present(target,width,height,1,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))
   }catch(error:Throwable){
    JSONObject().put("ok",false).put("stage","rendererException").put("detail",error.message?:error.javaClass.simpleName)
   }
   val stats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
    JSONObject().put("statsError",error.message?:error.javaClass.simpleName)
   }
   runOnUiThread{
    presentationRunning=false
    if(!phase091lActive)return@runOnUiThread
    val baseline=phase091lCurrentBaseline
    val instanceCreate=stats.optLong("vulkanInstancesCreatedTotal")-baseline.optLong("vulkanInstancesCreatedTotal")
    val instanceDestroy=stats.optLong("vulkanInstancesDestroyedTotal")-baseline.optLong("vulkanInstancesDestroyedTotal")
    val deviceCreate=stats.optLong("vulkanDevicesCreatedTotal")-baseline.optLong("vulkanDevicesCreatedTotal")
    val deviceDestroy=stats.optLong("vulkanDevicesDestroyedTotal")-baseline.optLong("vulkanDevicesDestroyedTotal")
    val windowAcquire=stats.optLong("nativeWindowsAcquiredTotal")-baseline.optLong("nativeWindowsAcquiredTotal")
    val windowRelease=stats.optLong("nativeWindowsReleasedTotal")-baseline.optLong("nativeWindowsReleasedTotal")
    val cleanupFailures=stats.optLong("surfaceCleanupFailures")-baseline.optLong("surfaceCleanupFailures")
    val requests=report.optLong("presentRequestsSubmitted")
    val vkErrors=report.optLong("vkErrors")
    val nativeBalanced=instanceCreate==1L&&instanceDestroy==1L&&deviceCreate==1L&&deviceDestroy==1L&&
     windowAcquire==1L&&windowRelease==1L&&stats.optLong("activeVulkanInstances")==0L&&
     stats.optLong("activeVulkanDevices")==0L&&stats.optLong("activeNativeWindows")==0L&&
     cleanupFailures==0L&&!stats.optBoolean("running")
    val rendererValid=report.optBoolean("ok")&&requests>0L&&vkErrors==0L
    if(automationCancelRequested||!rendererValid||!nativeBalanced){
     failPhase091l("rendererOrCleanupFailed:"+stage,"renderer="+report.toString()+" · native="+stats.toString()+
      " · deltas instance "+instanceCreate+"/"+instanceDestroy+" device "+deviceCreate+"/"+deviceDestroy+
      " window "+windowAcquire+"/"+windowRelease+" cleanupFailures="+cleanupFailures)
     return@runOnUiThread
    }
    phase091lSessionsCompleted++
    phase091lTotalPresentRequests+=requests
    phase091lTotalVkErrors+=vkErrors
    val record=JSONObject()
     .put("sessionIndex",phase091lSessionsCompleted)
     .put("processDeathsBeforeSession",phase091lProcessDeaths)
     .put("pid",phase091lCurrentPid)
     .put("processToken",phase091lCurrentToken)
     .put("surfaceCreatedObserved",phase091lSurfaceCreatedThisProcess)
     .put("surfaceChangedObserved",phase091lSurfaceChangedThisProcess)
     .put("presentRequests",requests)
     .put("vkErrors",vkErrors)
     .put("instanceCreateDestroy",JSONArray().put(instanceCreate).put(instanceDestroy))
     .put("deviceCreateDestroy",JSONArray().put(deviceCreate).put(deviceDestroy))
     .put("nativeWindowAcquireRelease",JSONArray().put(windowAcquire).put(windowRelease))
     .put("activeHandlesAfterSession",JSONArray().put(stats.optLong("activeVulkanInstances")).put(stats.optLong("activeVulkanDevices")).put(stats.optLong("activeNativeWindows")))
     .put("cleanupFailures",cleanupFailures)
    phase091lSessionRecords.put(record)
    val recordValid=phase091lSessionRecords.length()==phase091lSessionsCompleted&&
     phase091lSessionRecords.length()<=4
    if(!recordValid){
     failPhase091l("sessionRecordInvariant","Persisted process/session record count did not match completed sessions.")
     return@runOnUiThread
    }
    if(phase091lSessionsCompleted==4){
     finishPhase091l()
    }else{
     phase091lStage="SESSION_COMPLETE_AWAITING_ARM"
     if(!persistPhase091lCheckpoint()){
      failPhase091l("checkpointCommitFailed","Could not save the completed renderer session.")
      return@runOnUiThread
     }
     phase091lStatus?.text="SESSION "+phase091lSessionsCompleted+"/4 PASS · process PID "+phase091lCurrentPid+
      " · process token "+phase091lCurrentToken.take(8)+" · "+requests+" present requests · all native handles retired. Arm the next background process kill."
     phase091lArmButton?.isEnabled=true
     phase091lAppInfoButton?.isEnabled=false
     liveStats.text="Phase 0.91L · deaths "+phase091lProcessDeaths+"/3 · sessions "+phase091lSessionsCompleted+"/4 · present requests "+phase091lTotalPresentRequests+
      " · latest native handle deltas instance "+instanceCreate+"/"+instanceDestroy+" device "+deviceCreate+"/"+deviceDestroy+" window "+windowAcquire+"/"+windowRelease
    }
   }
  }
 }
 private fun armPhase091lBackgroundKill(){
  if(!phase091lActive||phase091lStage!="SESSION_COMPLETE_AWAITING_ARM"||phase091lSessionsCompleted>=4)return
  phase091lLastPid=android.os.Process.myPid()
  phase091lLastToken=PROCESS_INSTANCE_TOKEN
  phase091lAppInfoSettingsOpened=false
  if(!persistPhase091lCheckpoint("READY_FOR_BACKGROUND_KILL")){
   failPhase091l("checkpointCommitFailed","SharedPreferences.commit() failed; process termination was not armed.")
   return
  }
  phase091lArmButton?.isEnabled=false
  phase091lAppInfoButton?.isEnabled=true
  phase091lStatus?.text="CHECKPOINT SAVED · "+phase091lProcessDeaths+"/3 process deaths completed. Tap OPEN APP INFO, press Force stop, then relaunch Peanuts Atmosphere from its app icon. Do not clear storage or uninstall."
 }
 private fun openPhase091lAppInfo(){
  if(!phase091lActive||phase091lStage!="READY_FOR_BACKGROUND_KILL")return
  if(!phase091lAppInfoSettingsOpened){
   phase091lAppInfoSettingsOpened=true
   phase091lAppInfoOpenedCount++
   if(!persistPhase091lCheckpoint("READY_FOR_BACKGROUND_KILL")){
    phase091lAppInfoSettingsOpened=false
    phase091lAppInfoOpenedCount--
    failPhase091l("appInfoHandoffCheckpointFailed","Could not durably record the App Info handoff before opening Android Settings.")
    return
   }
  }
  try{
   startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply{
    data=Uri.parse("package:"+packageName)
   })
  }catch(error:Throwable){
   phase091lAppInfoSettingsOpened=false
   phase091lAppInfoOpenedCount=(phase091lAppInfoOpenedCount-1).coerceAtLeast(0)
   persistPhase091lCheckpoint("READY_FOR_BACKGROUND_KILL")
   failPhase091l("appInfoLaunchFailed",error.message?:error.javaClass.simpleName)
  }
 }
 private fun finishPhase091l(){
  if(!phase091lActive)return
  val tokens=mutableSetOf<String>()
  val pids=mutableSetOf<Int>()
  var recordsValid=phase091lSessionRecords.length()==4
  for(i in 0 until phase091lSessionRecords.length()){
   val record=phase091lSessionRecords.optJSONObject(i)
   if(record==null){recordsValid=false;continue}
   val token=record.optString("processToken")
   if(token.isBlank()||!tokens.add(token))recordsValid=false
   pids.add(record.optInt("pid"))
   if(record.optLong("presentRequests")<=0L||record.optLong("vkErrors")!=0L||
      record.optLong("cleanupFailures")!=0L||
      record.optJSONArray("instanceCreateDestroy")?.let{it.optLong(0)==1L&&it.optLong(1)==1L}!=true||
      record.optJSONArray("deviceCreateDestroy")?.let{it.optLong(0)==1L&&it.optLong(1)==1L}!=true||
      record.optJSONArray("nativeWindowAcquireRelease")?.let{it.optLong(0)==1L&&it.optLong(1)==1L}!=true||
      record.optJSONArray("activeHandlesAfterSession")?.let{it.optLong(0)==0L&&it.optLong(1)==0L&&it.optLong(2)==0L}!=true||
      !record.optBoolean("surfaceCreatedObserved")||!record.optBoolean("surfaceChangedObserved"))recordsValid=false
  }
  val passed=phase091lProcessDeaths==3&&phase091lSessionsCompleted==4&&
   phase091lAppInfoOpenedCount==3&&phase091lTotalPresentRequests>0L&&
   phase091lTotalVkErrors==0L&&recordsValid&&tokens.size==4
  val summary="process deaths/relaunches "+phase091lProcessDeaths+"/3 · unique process instances "+tokens.size+"/4 · distinct PIDs "+pids.size+
   " · Vulkan sessions "+phase091lSessionsCompleted+"/4 · present requests "+phase091lTotalPresentRequests+
   " · Vulkan errors "+phase091lTotalVkErrors+" · each process balanced VkInstance/VkDevice/ANativeWindow handles 1/1 · active handles 0 · cleanup failures 0"
  phase091lActive=false
  phase091lAwaitingSurface=false
  phase091lStage=if(passed)"PASS" else "FAILED"
  presentationRunning=false
  automationCancelRequested=false
  monitor.removeCallbacks(monitorTask)
  monitor.removeCallbacks(phase091lSurfaceTimeout)
  val report=buildPhase091lReport(passed,if(passed)"" else "acceptanceCriteria",summary)
  val json=report.toString(2)
  latestPhase091lJson=json
  val reportCommitted=phase091lPreferences().edit()
   .putString(PHASE091L_REPORT_KEY,json)
   .remove(PHASE091L_STATE_KEY)
   .commit()
  phase091lStatus?.text=if(reportCommitted){
   if(passed)"PASS · 3/3 process-death and relaunch cycles · "+summary+" · JSON ready to save."
   else "FAILED · persisted process/session assertions · "+summary+" · JSON ready to save."
  }else{
   "REPORT GENERATED BUT NOT PERSISTED · "+summary+" · checkpoint retained."
  }
  phase091lSaveButton?.isEnabled=reportCommitted
  presentationStatus.text=if(passed)"Phase 0.91L PASS · fresh process and Vulkan recovery verified." else "Phase 0.91L failed · "+summary
  liveStats.text="Phase 0.91L · "+summary
  phase091lStartButton?.isEnabled=true
  phase091lArmButton?.isEnabled=false
  phase091lAppInfoButton?.isEnabled=false
 }
 private fun failPhase091l(stage:String,detail:String){
  phase091lActive=false
  phase091lAwaitingSurface=false
  phase091lStage="FAILED"
  presentationRunning=false
  automationCancelRequested=true
  monitor.removeCallbacks(monitorTask)
  monitor.removeCallbacks(phase091lSurfaceTimeout)
  val failureReport=buildPhase091lReport(false,stage,detail)
  val failureJson=failureReport.toString(2)
  latestPhase091lJson=failureJson
  val reportCommitted=phase091lPreferences().edit()
   .putString(PHASE091L_REPORT_KEY,failureJson)
   .remove(PHASE091L_STATE_KEY)
   .commit()
  phase091lStatus?.text="FAILED · "+stage+" · "+detail+(if(reportCommitted)" · JSON ready to save." else " · JSON persistence failed.")
  phase091lSaveButton?.isEnabled=reportCommitted
  presentationStatus.text="Phase 0.91L failed · "+stage
  phase091lStartButton?.isEnabled=true
  phase091lArmButton?.isEnabled=false
  phase091lAppInfoButton?.isEnabled=false
  if(NativeVulkanProbe.isLoaded)NativeVulkanProbe.stopSurface()
 }
 private fun cancelPhase091l(){
  if(!phase091lActive)return
  phase091lActive=false
  phase091lAwaitingSurface=false
  phase091lStage="CANCELLED"
  presentationRunning=false
  automationCancelRequested=true
  monitor.removeCallbacks(monitorTask)
  monitor.removeCallbacks(phase091lSurfaceTimeout)
  val report=buildPhase091lReport(false,"cancelled","The operator cancelled Phase 0.91L.")
  val json=report.toString(2)
  latestPhase091lJson=json
  val reportCommitted=phase091lPreferences().edit()
   .putString(PHASE091L_REPORT_KEY,json)
   .remove(PHASE091L_STATE_KEY)
   .commit()
  NativeVulkanProbe.stopSurface()
  phase091lStatus?.text=if(reportCommitted)"CANCELLED · JSON ready to save." else "CANCELLED · report persistence failed."
  phase091lSaveButton?.isEnabled=reportCommitted
  presentationStatus.text="Phase 0.91L cancelled."
  phase091lStartButton?.isEnabled=true
  phase091lArmButton?.isEnabled=false
  phase091lAppInfoButton?.isEnabled=false
 }

 private fun phase091mPreferences()=getSharedPreferences(PHASE091M_PREFS,Context.MODE_PRIVATE)
 private fun persistPhase091mCheckpoint(stage:String,presents:Long,pending:Long,rendererWasRunning:Boolean,fenceSampleAgeMs:Long=-1L):Boolean{
  return try{
   val checkpoint=JSONObject()
    .put("schema",2)
    .put("stage",stage)
    .put("runId",phase091mRunId)
    .put("startedAtEpochMs",phase091mStartedAtEpochMs)
    .put("checkpointWrittenAtEpochMs",System.currentTimeMillis())
    .put("oldPid",phase091mOldPid)
    .put("oldProcessToken",phase091mOldToken)
    .put("presentRequestsAtKill",presents)
    .put("pendingGpuSubmissionsAtKill",pending)
    .put("pendingGpuFenceSampleAgeMsAtCheckpoint",fenceSampleAgeMs)
    .put("rendererWasRunning",rendererWasRunning)
    .put("killMechanism","android.os.Process.killProcess")
   phase091mPreferences().edit().putString(PHASE091M_STATE_KEY,checkpoint.toString()).commit()
  }catch(_:Throwable){false}
 }
 private fun phase091mNativeCountersAreFresh(stats:JSONObject):Boolean{
  val keys=listOf(
   "vulkanInstancesCreatedTotal","vulkanInstancesDestroyedTotal","activeVulkanInstances",
   "vulkanDevicesCreatedTotal","vulkanDevicesDestroyedTotal","activeVulkanDevices",
   "nativeWindowsAcquiredTotal","nativeWindowsReleasedTotal","activeNativeWindows",
   "surfaceCleanupFailures","presentRequestsSubmitted","vkErrors","pendingGpuSubmissions"
  )
  return stats.has("running")&&!stats.optBoolean("running")&&keys.all{stats.has(it)&&stats.optLong(it)==0L}&&
   stats.has("pendingGpuFenceSampleAgeMs")&&stats.optLong("pendingGpuFenceSampleAgeMs",-1L)==-1L
 }
 private fun phase091mReadPreviousExitInfo(oldPid:Int,startedAtEpochMs:Long):JSONObject{
  if(android.os.Build.VERSION.SDK_INT<30){
   return JSONObject().put("available",false).put("detail","ApplicationExitInfo requires Android API 30 or newer.")
  }
  return try{
   val manager=getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
   val records=manager.getHistoricalProcessExitReasons(packageName,oldPid,10)
   val match=records.firstOrNull{it.pid==oldPid&&it.timestamp>=startedAtEpochMs-5000L}
   val reason=match?.reason?:-1
   val status=match?.status?:-1
   JSONObject()
    .put("available",true)
    .put("recordsReturned",records.size)
    .put("matchingPreviousPidRecordFound",match!=null)
    .put("pid",match?.pid?:oldPid)
    .put("processName",match?.processName.orEmpty())
    .put("reason",reason)
    .put("reasonName",if(reason==android.app.ApplicationExitInfo.REASON_SIGNALED)"SIGNALED" else reason.toString())
    .put("status",status)
    .put("signalKillNumber",android.system.OsConstants.SIGKILL)
    .put("signalName",if(status==android.system.OsConstants.SIGKILL)"SIGKILL" else status.toString())
    .put("timestampEpochMs",match?.timestamp?:0L)
    .put("description",match?.description.orEmpty())
    .put("signalKillVerified",match!=null&&reason==android.app.ApplicationExitInfo.REASON_SIGNALED&&status==android.system.OsConstants.SIGKILL)
  }catch(error:Throwable){
   JSONObject().put("available",false).put("detail",error.message?:error.javaClass.simpleName)
  }
 }
 private fun buildPhase091mReport(passed:Boolean,failureStage:String,detail:String,checkpoint:JSONObject?=null,recoveryRenderer:JSONObject?=null,recoveryStats:JSONObject?=null):JSONObject{
  val saved=checkpoint?:JSONObject()
  val oldPid=if(phase091mOldPid>0)phase091mOldPid else saved.optInt("oldPid",0)
  val oldToken=if(phase091mOldToken.isNotBlank())phase091mOldToken else saved.optString("oldProcessToken","")
  val runId=if(phase091mRunId.isNotBlank())phase091mRunId else saved.optString("runId","")
  return JSONObject()
   .put("schema","peanuts-atmosphere-inflight-vulkan-process-kill-v1")
   .put("testPhase","0.91M")
   .put("testRunId",runId)
   .put("appVersion",BuildConfig.VERSION_NAME)
   .put("appVersionCode",BuildConfig.VERSION_CODE)
   .put("deviceManufacturer",android.os.Build.MANUFACTURER)
   .put("deviceModel",android.os.Build.MODEL)
   .put("androidRelease",android.os.Build.VERSION.RELEASE)
   .put("apiLevel",android.os.Build.VERSION.SDK_INT)
   .put("startedAtEpochMs",if(phase091mStartedAtEpochMs>0L)phase091mStartedAtEpochMs else saved.optLong("startedAtEpochMs"))
   .put("finishedAtEpochMs",System.currentTimeMillis())
   .put("oldProcessPid",oldPid)
   .put("newProcessPid",phase091mRecoveryPid)
   .put("oldProcessToken",oldToken)
   .put("newProcessToken",phase091mRecoveryToken)
   .put("processTokenChanged",oldToken.isNotBlank()&&phase091mRecoveryToken.isNotBlank()&&oldToken!=phase091mRecoveryToken)
   .put("killMechanism",saved.optString("killMechanism","android.os.Process.killProcess"))
   .put("checkpointStage",saved.optString("stage",""))
   .put("checkpointSchema",saved.optInt("schema",0))
   .put("checkpointWrittenAtEpochMs",saved.optLong("checkpointWrittenAtEpochMs"))
   .put("presentRequestsAtKill",if(phase091mPresentRequestsAtKill>0L)phase091mPresentRequestsAtKill else saved.optLong("presentRequestsAtKill"))
   .put("pendingGpuSubmissionsAtCheckpoint",if(phase091mPendingAtKill>0L)phase091mPendingAtKill else saved.optLong("pendingGpuSubmissionsAtKill"))
   .put("pendingGpuFenceSampleAgeMsAtCheckpoint",if(phase091mFenceSampleAgeAtCheckpointMs>=0L)phase091mFenceSampleAgeAtCheckpointMs else saved.optLong("pendingGpuFenceSampleAgeMsAtCheckpoint",-1L))
   .put("rendererWasRunningAtCheckpoint",saved.optBoolean("rendererWasRunning"))
   .put("androidPreviousProcessExitInfo",phase091mExitInfo)
   .put("freshProcessNativeBaseline",phase091mRecoveryBaseline)
   .put("recoverySurfaceCreatedObserved",phase091mSurfaceCreated)
   .put("recoverySurfaceChangedObserved",phase091mSurfaceChanged)
   .put("recoveryRendererReport",recoveryRenderer?:JSONObject())
   .put("recoveryNativeStats",recoveryStats?:JSONObject())
   .put("testSemantics","PASS requires an in-flight Vulkan checkpoint, a fresh process token, Android historical exit info reporting SIGKILL for the previous PID, a clean new-process native baseline, new valid SurfaceView callbacks, and a balanced recovery Vulkan session. Android's exit reason records a signal and signal number but does not identify the sender. Present request counts are not proof of physical display scanout; a VK_NOT_READY fence sample is not an atomic guarantee that the GPU was still executing at the exact signal instant.")
   .put("testPassed",passed)
   .put("failureStage",failureStage)
   .put("failureDetail",detail)
 }
 private fun persistPhase091mReport(passed:Boolean,failureStage:String,detail:String,checkpoint:JSONObject?=null,recoveryRenderer:JSONObject?=null,recoveryStats:JSONObject?=null):Boolean{
  return try{
   val stored=phase091mPreferences().getString(PHASE091M_STATE_KEY,null)
   val currentCheckpoint=checkpoint?:try{if(stored.isNullOrBlank())JSONObject() else JSONObject(stored)}catch(_:Throwable){JSONObject()}
   val json=buildPhase091mReport(passed,failureStage,detail,currentCheckpoint,recoveryRenderer,recoveryStats).toString(2)
   latestPhase091mJson=json
   val committed=phase091mPreferences().edit().putString(PHASE091M_REPORT_KEY,json).remove(PHASE091M_STATE_KEY).commit()
   phase091mSaveButton?.isEnabled=committed
   committed
  }catch(_:Throwable){false}
 }
 private fun recordPhase091mBootstrapFailure(stage:String,detail:String,checkpoint:JSONObject?=null){
  phase091mBootstrapFailure=detail
  phase091mStage="FAILED"
  persistPhase091mReport(false,stage,detail,checkpoint)
 }
 private fun restorePhase091mCheckpoint(){
  val raw=try{phase091mPreferences().getString(PHASE091M_STATE_KEY,null)}catch(_:Throwable){null}?:return
  val checkpoint=try{JSONObject(raw)}catch(error:Throwable){
   recordPhase091mBootstrapFailure("invalidCheckpoint","invalid persisted checkpoint · "+(error.message?:error.javaClass.simpleName))
   return
  }
  val stage=checkpoint.optString("stage","unknown")
  phase091mRecoveryPid=android.os.Process.myPid()
  phase091mRecoveryToken=PROCESS_INSTANCE_TOKEN
  if(stage!="IN_FLIGHT_RENDERER_OBSERVED"){
   val detail=if(stage=="ARMED"||stage=="RENDERING_FOR_KILL")
    "previous process died before an in-flight Vulkan checkpoint was committed"
   else "unexpected recovery checkpoint stage "+stage+"; previous recovery did not complete"
   recordPhase091mBootstrapFailure("unexpectedCheckpointStage",detail,checkpoint)
   return
  }
  val oldPid=checkpoint.optInt("oldPid",0)
  val oldToken=checkpoint.optString("oldProcessToken","")
  val presents=checkpoint.optLong("presentRequestsAtKill",0L)
  val pending=checkpoint.optLong("pendingGpuSubmissionsAtKill",0L)
  val startedAt=checkpoint.optLong("startedAtEpochMs",0L)
  val checkpointWrittenAt=checkpoint.optLong("checkpointWrittenAtEpochMs",0L)
  val fenceAge=checkpoint.optLong("pendingGpuFenceSampleAgeMsAtCheckpoint",-1L)
  if(checkpoint.optInt("schema")!=2||checkpoint.optString("runId").isBlank()||startedAt<=0L||checkpointWrittenAt<=0L||
     oldPid<=0||oldToken.isBlank()||oldToken==PROCESS_INSTANCE_TOKEN||
     presents<2L||pending<=0L||fenceAge !in 0L..50L||!checkpoint.optBoolean("rendererWasRunning")||
     checkpoint.optString("killMechanism")!="android.os.Process.killProcess"){
   recordPhase091mBootstrapFailure("incompleteCheckpoint","persisted in-flight evidence is incomplete or process identity did not change",checkpoint)
   return
  }
  phase091mStartedAtEpochMs=startedAt
  phase091mOldPid=oldPid
  phase091mOldToken=oldToken
  phase091mPresentRequestsAtKill=presents
  phase091mPendingAtKill=pending
  phase091mFenceSampleAgeAtCheckpointMs=fenceAge
  phase091mExitInfo=phase091mReadPreviousExitInfo(oldPid,startedAt)
  if(!phase091mExitInfo.optBoolean("signalKillVerified")){
   recordPhase091mBootstrapFailure("previousProcessExitNotSigkill","Android historical process-exit record did not confirm SIGKILL for the previous PID · "+phase091mExitInfo.toString(),checkpoint)
   return
  }
  val fresh=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
   recordPhase091mBootstrapFailure("freshProcessStatsUnavailable","fresh-process native stats unavailable · "+(error.message?:error.javaClass.simpleName),checkpoint)
   return
  }
  if(!phase091mNativeCountersAreFresh(fresh)){
   recordPhase091mBootstrapFailure("freshProcessNativeCountersNotClean","new process did not start with clean Vulkan/window counters · "+fresh.toString(),checkpoint)
   return
  }
  phase091mRecoveryBaseline=fresh
  phase091mActive=true
  presentationRunning=true
  phase091mStage="WAITING_FOR_RECOVERY_SURFACE"
  phase091mAwaitingSurface=true
  phase091mSurfaceCreated=false
  phase091mSurfaceChanged=false
  phase091mRunId=checkpoint.optString("runId")
  phase091mOldPid=oldPid
  phase091mOldToken=oldToken
  phase091mPresentRequestsAtKill=presents
  phase091mPendingAtKill=pending
  phase091mFenceSampleAgeAtCheckpointMs=fenceAge
  phase091mRecoveryPid=android.os.Process.myPid()
  phase091mRecoveryToken=PROCESS_INSTANCE_TOKEN
  phase091mSurfaceCreated=false
  phase091mSurfaceChanged=false
  phase091mRecoveryBaseline=fresh
  if(!persistPhase091mCheckpoint("RECOVERY_PENDING",presents,pending,true,fenceAge)){
   phase091mActive=false
   presentationRunning=false
   phase091mAwaitingSurface=false
   recordPhase091mBootstrapFailure("recoveryCheckpointCommitFailed","could not durably record the new-process recovery stage",checkpoint)
  }else phase091mStage="RECOVERY_PENDING"
 }
 private fun startPhase091m(button:Button,status:TextView){
  if(presentationRunning||phase091jRunning||phase091kActive||phase091lActive||phase091mActive){
   status.text="Another renderer or lifecycle test is already running."
   return
  }
  val surface=activeSurface
  if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){
   status.text="Surface not ready. Wait for the SurfaceView, then retry."
   return
  }
  val baseline=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
   status.text="FAILED · surfaceStats · "+(error.message?:error.javaClass.simpleName)
   return
  }
  if(!baseline.has("pendingGpuFenceSampleAgeMs")||baseline.optBoolean("running")||baseline.optLong("pendingGpuSubmissions")!=0L||
     baseline.optLong("activeVulkanInstances")!=0L||baseline.optLong("activeVulkanDevices")!=0L||
     baseline.optLong("activeNativeWindows")!=0L){
   status.text="FAILED · Vulkan renderer or GPU submissions are not idle · "+baseline.toString()
   return
  }
  phase091mRunId=UUID.randomUUID().toString()
  phase091mStartedAtEpochMs=System.currentTimeMillis()
  phase091mOldPid=android.os.Process.myPid()
  phase091mOldToken=PROCESS_INSTANCE_TOKEN
  phase091mPresentRequestsAtKill=0L
  phase091mPendingAtKill=0L
  phase091mFenceSampleAgeAtCheckpointMs=-1L
  phase091mRecoveryPid=0
  phase091mRecoveryToken=""
  phase091mExitInfo=JSONObject()
  phase091mRecoveryBaseline=JSONObject()
  phase091mSurfaceCreated=false
  phase091mSurfaceChanged=false
  latestPhase091mJson=""
  phase091mSaveButton?.isEnabled=false
  if(!phase091mPreferences().edit().remove(PHASE091M_REPORT_KEY).commit()){
   status.text="FAILED · could not clear the previous Phase 0.91M report."
   return
  }
  phase091mActive=true
  phase091mStage="ARMED"
  phase091mKillIssued=false
  if(!persistPhase091mCheckpoint("ARMED",0L,0L,false)){
   phase091mActive=false
   phase091mStage="FAILED"
   status.text="FAILED · could not synchronously persist the pre-kill checkpoint"
   return
  }
  phase091mStage="RENDERING_FOR_KILL"
  presentationRunning=true
  automationRunning=false
  automationCancelRequested=false
  button.isEnabled=false
  status.text="Starting Vulkan renderer · waiting for in-flight submissions before self-termination…"
  thread(name="Peanuts-InFlight-Vulkan-Renderer"){
   val report=try{JSONObject(NativeVulkanProbe.present(surface,surfaceWidth,surfaceHeight,30,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))}
    catch(error:Throwable){JSONObject().put("ok",false).put("stage","rendererException").put("detail",error.message?:error.javaClass.simpleName)}
   if(!phase091mKillIssued){
    runOnUiThread{
     presentationRunning=false
     if(phase091mActive)failPhase091m("rendererReturnedBeforeKill","Renderer finished or failed before an in-flight process kill could be proven · "+report.toString())
    }
   }
  }
  thread(name="Peanuts-InFlight-Kill-Monitor"){
   val deadline=android.os.SystemClock.elapsedRealtime()+20000L
   var lastStats=JSONObject()
   while(phase091mActive&&phase091mStage=="RENDERING_FOR_KILL"&&android.os.SystemClock.elapsedRealtime()<deadline){
    val stats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){JSONObject().put("statsError",error.message?:error.javaClass.simpleName)}
    lastStats=stats
    val requests=stats.optLong("presentRequestsSubmitted")
    val pending=stats.optLong("pendingGpuSubmissions")
     val sampleAge=stats.optLong("pendingGpuFenceSampleAgeMs",-1L)
    if(stats.optBoolean("running")&&requests>=2L&&pending>0L&&sampleAge in 0L..50L){
     if(!persistPhase091mCheckpoint("IN_FLIGHT_RENDERER_OBSERVED",requests,pending,true,sampleAge)){
      runOnUiThread{failPhase091m("checkpointCommitFailed","Could not synchronously persist evidence that Vulkan work was in flight.")}
      return@thread
     }
     val confirmed=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){JSONObject().put("statsError",error.message?:error.javaClass.simpleName)}
     val confirmedRequests=confirmed.optLong("presentRequestsSubmitted")
     val confirmedPending=confirmed.optLong("pendingGpuSubmissions")
      val confirmedAge=confirmed.optLong("pendingGpuFenceSampleAgeMs",-1L)
     if(confirmed.optBoolean("running")&&confirmedRequests>=2L&&confirmedPending>0L&&confirmedAge in 0L..50L){
      phase091mPresentRequestsAtKill=confirmedRequests
      phase091mPendingAtKill=confirmedPending
      phase091mFenceSampleAgeAtCheckpointMs=confirmedAge
      if(!persistPhase091mCheckpoint("IN_FLIGHT_RENDERER_OBSERVED",confirmedRequests,confirmedPending,true,confirmedAge)){
       runOnUiThread{failPhase091m("checkpointCommitFailed","Could not commit final in-flight counters before process termination.")}
       return@thread
      }
      val finalStats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){JSONObject().put("statsError",error.message?:error.javaClass.simpleName)}
      if(finalStats.optBoolean("running")&&finalStats.optLong("presentRequestsSubmitted")>=2L&&finalStats.optLong("pendingGpuSubmissions")>0L&&finalStats.optLong("pendingGpuFenceSampleAgeMs",-1L) in 0L..50L){
       phase091mKillIssued=true
       android.os.Process.killProcess(android.os.Process.myPid())
       android.os.SystemClock.sleep(300L)
       runOnUiThread{failPhase091m("selfTerminationReturned","Android killProcess returned without terminating the process.")}
       return@thread
      }else{
       persistPhase091mCheckpoint("ARMED",0L,0L,false)
      }
     }else{
      // The observed fence may have retired during checkpoint I/O; return to ARMED and wait for another real pending submission.
      persistPhase091mCheckpoint("ARMED",0L,0L,false)
     }
    }
    android.os.SystemClock.sleep(3L)
   }
   if(phase091mActive&&!phase091mKillIssued){
    runOnUiThread{failPhase091m("noPendingSubmissionObserved","No live renderer with pending GPU work was observed before timeout · "+lastStats.toString())}
   }
  }
 }
 private fun beginPhase091mRecoverySession(){
  if(!phase091mActive||!phase091mAwaitingSurface||phase091mStage!="RECOVERY_PENDING")return
  val target=activeSurface
  val width=surfaceWidth
  val height=surfaceHeight
  if(target==null||!target.isValid||width<=0||height<=0){
   failPhase091m("recoverySurfaceUnavailable","The new process has no valid SurfaceView.")
   return
  }
  val fresh=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
   failPhase091m("recoveryStatsUnavailable",error.message?:error.javaClass.simpleName)
   return
  }
  if(!phase091mNativeCountersAreFresh(fresh)){
   failPhase091m("recoveryProcessNotClean",fresh.toString())
   return
  }
  phase091mRecoveryBaseline=fresh
  phase091mAwaitingSurface=false
  monitor.removeCallbacks(phase091mSurfaceTimeout)
  if(!persistPhase091mCheckpoint("RECOVERY_RUNNING",phase091mPresentRequestsAtKill,phase091mPendingAtKill,true)){
   failPhase091m("recoveryCheckpointCommitFailed","Could not record the recovery renderer stage.")
   return
  }
  phase091mStage="RECOVERY_RUNNING"
  presentationRunning=true
  phase091mStatus?.text="Fresh process and SurfaceView verified · starting Vulkan recovery…"
  thread(name="Peanuts-InFlight-Vulkan-Recovery"){
   val report=try{JSONObject(NativeVulkanProbe.present(target,width,height,2,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))}
    catch(error:Throwable){JSONObject().put("ok",false).put("stage","recoveryRendererException").put("detail",error.message?:error.javaClass.simpleName)}
   val stats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){JSONObject().put("statsError",error.message?:error.javaClass.simpleName)}
   runOnUiThread{
    presentationRunning=false
    if(!phase091mActive)return@runOnUiThread
    val baseline=phase091mRecoveryBaseline
    val instanceCreate=stats.optLong("vulkanInstancesCreatedTotal")-baseline.optLong("vulkanInstancesCreatedTotal")
    val instanceDestroy=stats.optLong("vulkanInstancesDestroyedTotal")-baseline.optLong("vulkanInstancesDestroyedTotal")
    val deviceCreate=stats.optLong("vulkanDevicesCreatedTotal")-baseline.optLong("vulkanDevicesCreatedTotal")
    val deviceDestroy=stats.optLong("vulkanDevicesDestroyedTotal")-baseline.optLong("vulkanDevicesDestroyedTotal")
    val windowAcquire=stats.optLong("nativeWindowsAcquiredTotal")-baseline.optLong("nativeWindowsAcquiredTotal")
    val windowRelease=stats.optLong("nativeWindowsReleasedTotal")-baseline.optLong("nativeWindowsReleasedTotal")
    val balanced=instanceCreate==1L&&instanceDestroy==1L&&deviceCreate==1L&&deviceDestroy==1L&&
     windowAcquire==1L&&windowRelease==1L&&stats.optLong("activeVulkanInstances")==0L&&
     stats.optLong("activeVulkanDevices")==0L&&stats.optLong("activeNativeWindows")==0L&&
     stats.optLong("pendingGpuSubmissions")==0L&&stats.optLong("surfaceCleanupFailures")==0L&&
      stats.optLong("vkErrors")==0L&&stats.optLong("presentRequestsSubmitted")==report.optLong("presentRequestsSubmitted")&&
      phase091mSurfaceCreated&&phase091mSurfaceChanged&&!stats.optBoolean("running")&&
      phase091mRecoveryPid==android.os.Process.myPid()&&phase091mRecoveryToken==PROCESS_INSTANCE_TOKEN&&
      phase091mOldToken.isNotBlank()&&phase091mRecoveryToken!=phase091mOldToken&&
      phase091mExitInfo.optBoolean("signalKillVerified")
    val passed=report.optBoolean("ok")&&report.optLong("presentRequestsSubmitted")>0L&&report.optLong("vkErrors")==0L&&balanced
    if(passed){
     if(!persistPhase091mReport(true,"","",recoveryRenderer=report,recoveryStats=stats)){
      failPhase091m("reportCommitFailed","Recovery assertions passed but the durable JSON report could not be committed.",report,stats)
      return@runOnUiThread
     }
     phase091mActive=false
     phase091mStage="PASS"
     phase091mAwaitingSurface=false
     phase091mStatus?.text="PASS · Android exit history confirmed SIGKILL · "+phase091mPendingAtKill+" pending GPU submissions at checkpoint · "+phase091mPresentRequestsAtKill+" successful present requests · fresh process token and recovery Vulkan session verified · JSON ready to save"
     presentationStatus.text="Phase 0.91M PASS · process-death during in-flight Vulkan work and cold recovery verified."
     liveStats.text="Phase 0.91M · old PID "+phase091mOldPid+" · new PID "+android.os.Process.myPid()+" · new Vulkan recovery sessions handles balanced · pending GPU submissions 0"
     phase091mStartButton?.isEnabled=true
    }else{
     failPhase091m("recoveryAssertionsFailed","renderer="+report.toString()+" · native="+stats.toString()+
      " · deltas instance "+instanceCreate+"/"+instanceDestroy+" device "+deviceCreate+"/"+deviceDestroy+" window "+windowAcquire+"/"+windowRelease)
    }
   }
  }
 }
 private fun failPhase091m(stage:String,detail:String,recoveryRenderer:JSONObject?=null,recoveryStats:JSONObject?=null){
  phase091mActive=false
  phase091mStage="FAILED"
  phase091mAwaitingSurface=false
  presentationRunning=false
  automationCancelRequested=true
  monitor.removeCallbacks(phase091mSurfaceTimeout)
  val reportCommitted=persistPhase091mReport(false,stage,detail,recoveryRenderer=recoveryRenderer,recoveryStats=recoveryStats)
  phase091mStatus?.text="FAILED · "+stage+" · "+detail+(if(reportCommitted)" · JSON ready to save." else " · report persistence failed; checkpoint retained when possible.")
  presentationStatus.text="Phase 0.91M failed · "+stage
  phase091mStartButton?.isEnabled=true
  if(NativeVulkanProbe.isLoaded)NativeVulkanProbe.stopSurface()
 }
 private fun cancelPhase091m(){
  if(!phase091mActive)return
  failPhase091m("cancelled","Phase 0.91M was cancelled.")
 }
 private fun captureCurrentDisplayMode():Boolean{
  val display=windowManager.defaultDisplay
  supportedRefreshRatesHz=display.supportedModes.map{it.refreshRate}.distinct().sorted()
  selectedRefreshRateHz=display.refreshRate.toInt().coerceAtLeast(1)
  preferredDisplayModeId=display.mode.modeId
  return true
 }
 private fun waitForRequestedRefreshRate(timeoutMs:Long=2500L):Double{
  val deadline=System.currentTimeMillis()+timeoutMs
  var active=try{windowManager.defaultDisplay.refreshRate.toDouble()}catch(_:Exception){0.0}
  while(System.currentTimeMillis()<deadline&&kotlin.math.abs(active-selectedRefreshRateHz.toDouble())>=1.0){
   try{Thread.sleep(100L)}catch(_:InterruptedException){Thread.currentThread().interrupt();break}
   active=try{windowManager.defaultDisplay.refreshRate.toDouble()}catch(_:Exception){0.0}
  }
  return active
 }
 private fun supportedRefreshRatesJson():JSONArray{
  val rates=JSONArray()
  supportedRefreshRatesHz.forEach{rates.put(it.toDouble())}
  return rates
 }
 private fun currentThermalStatus():Int{
  val pm=getSystemService(POWER_SERVICE) as PowerManager
  return if(android.os.Build.VERSION.SDK_INT>=29)pm.currentThermalStatus else PowerManager.THERMAL_STATUS_NONE
 }
 private fun startPresentationTimingRetirementTest(button:Button,status:TextView){
  if(presentationRunning){status.text="Another Vulkan surface test is already running.";return}
  val surface=activeSurface
  val width=surfaceWidth
  val height=surfaceHeight
  if(surface==null||!surface.isValid||width<=0||height<=0){
   status.text="Surface not ready. Wait for a valid SurfaceView and try again."
   return
  }
  button.isEnabled=false
  saveRetirementButton.isEnabled=false
  latestRetirementJson=""
  presentationRunning=true
  automationRunning=false
  automationCancelRequested=false
  maxThermalStatus=currentThermalStatus()
  status.text="Running FIFO timing retirement diagnostic · 8 seconds · 50 ms controlled poll deferral · optional present-wait…"
  presentationStatus.text="Phase 0.93D running · FIFO · system-current display refresh"
  monitor.post(monitorTask)
  thread(name="Peanuts-Presentation-Timing-Retirement"){
   val report=try{
    // Force FIFO and AUTO swapchain image count. The wrapper requests three
    // controlled lifecycle cycles and leaves Android's display mode untouched.
    JSONObject(NativeVulkanProbe.renderSurfaceLifecycleStress(
     surface,width,height,8,0,0,selectedRefreshRateHz))
   }catch(error:Throwable){
    JSONObject().put("ok",false).put("stage","presentationTimingRetirementException")
     .put("detail",error.message?:error.javaClass.simpleName)
   }
   report.put("schema","peanuts-atmosphere-presentation-timing-retirement-v5")
   report.put("testPhase","0.93D")
   report.put("appVersion",BuildConfig.VERSION_NAME)
   report.put("appVersionCode",BuildConfig.VERSION_CODE)
   report.put("deviceManufacturer",android.os.Build.MANUFACTURER)
   report.put("deviceModel",android.os.Build.MODEL)
   report.put("device",android.os.Build.DEVICE)
   report.put("androidRelease",android.os.Build.VERSION.RELEASE)
   report.put("apiLevel",android.os.Build.VERSION.SDK_INT)
   report.put("requestedPresentMode","FIFO")
   report.put("requestedImageCount","AUTO")
   report.put("refreshRateTargetPolicy","SYSTEM_CURRENT_NO_RUNTIME_TARGET_SWITCH")
   // retirementTimingPollDeferralMs comes from the native renderer policy constant.
   report.put("presentWaitEnabled",report.optBoolean("presentWaitEnabled"))
   report.put("presentWaitCalls",report.optInt("presentationTimingRetirementPresentWaitCalls"))
   report.put("presentWaitSuccesses",report.optInt("presentationTimingRetirementPresentWaitSuccesses"))
   report.put("presentWaitTimeouts",report.optInt("presentationTimingRetirementPresentWaitTimeouts"))
   report.put("retirementSchedule",JSONArray().put("SWAPCHAIN_REBUILD").put("SURFACE_REACQUISITION").put("SWAPCHAIN_REBUILD"))
   val events=report.optJSONArray("presentationTimingRetirementEvents")?:JSONArray()
   var preDrainOutstanding=0L
   var allEventsComplete=events.length()>=3
   var surfaceReplacementEvents=0
   var eventQueueWaitFailures=0
   var postDrainOutstanding=0L
   for(index in 0 until events.length()){
    val event=events.optJSONObject(index)?:JSONObject()
    preDrainOutstanding+=event.optLong("preDrainOutstandingRequests")
    postDrainOutstanding+=event.optLong("unreturnedRequestsAfterDrain")
    if(event.optBoolean("surfaceReplacement"))surfaceReplacementEvents++
    if(event.optLong("queueWaitResult")!=0L)eventQueueWaitFailures++
    if(!event.optBoolean("completed")||event.optLong("unreturnedRequestsAfterDrain")!=0L)
     allEventsComplete=false
   }
   report.put("presentationTimingRetirementObservedPreDrainOutstandingRequests",preDrainOutstanding)
   report.put("presentationTimingRetirementEventQueueWaitFailures",eventQueueWaitFailures)
   report.put("presentationTimingRetirementEventPostDrainOutstandingRequests",postDrainOutstanding)
   val drainCalls=report.optInt("presentationTimingRetirementDrainCalls")
   val completedDrains=report.optInt("presentationTimingRetirementDrainCompletedCalls")
   val retirementTimeouts=report.optInt("presentationTimingRetirementDrainTimeouts")
   val expectedDrainCalls=report.optInt("forcedSwapchainRecreations")+report.optInt("forcedSurfaceRecreations")+
    report.optInt("suboptimalRecoveries")+report.optInt("resizeEventsObserved")+
    report.optInt("outOfDateRecoveries")+report.optInt("surfaceLostRecoveries")
   val allDrainEventsAccountedFor=events.length()==drainCalls && drainCalls==completedDrains &&
    drainCalls==expectedDrainCalls && drainCalls>=3
   val additionalRecoveryDrains=(expectedDrainCalls-3).coerceAtLeast(0)
   val queueWaitFailures=report.optInt("presentationTimingRetirementDrainQueueWaitFailures")
   val outstandingAfterRetirement=report.optLong("presentationTimingRetirementOutstandingRequests")
   val fifoIntegrity=report.optString("presentationTimingIntegrityStatus")=="COMPLETE_RECORD_COVERAGE" &&
    report.optBoolean("presentationTimingValidationPassed") &&
    report.optLong("presentationTimingUnreturnedPresentRequests")==0L &&
    report.optLong("presentationTimingExpectedRequests")==report.optLong("presentationTimingUniqueRecords")
   val shutdownFenceAuditPassed=
     report.optLong("shutdownDeviceWaitIdleResult",-1L)==0L &&
     report.optBoolean("shutdownFenceStateValidated") &&
     report.optLong("unsignalledFencesAfterShutdownDeviceIdle")==0L &&
     report.optLong("shutdownFenceStatusQueryFailures")==0L &&
     report.optLong("shutdownTrackedSubmissionsMissingFence")==0L
    val passed=report.optBoolean("ok") && shutdownFenceAuditPassed &&
     report.optInt("lifecycleCyclesRequested")==3 && report.optInt("lifecycleCyclesCompleted")==3 &&
    report.optInt("forcedSwapchainRecreations")==2 && report.optInt("forcedSurfaceRecreations")==1 &&
    allDrainEventsAccountedFor && retirementTimeouts==0 &&
    queueWaitFailures==0 && outstandingAfterRetirement==0L &&
    preDrainOutstanding>0L && postDrainOutstanding==0L &&
    allEventsComplete && surfaceReplacementEvents==1 && fifoIntegrity &&
    report.optLong("vkErrors")==0L && report.optLong("surfaceCleanupFailures")==0L
   report.put("presentationTimingRetirementExpectedDrainCalls",expectedDrainCalls)
   report.put("presentationTimingRetirementAdditionalRecoveryDrains",additionalRecoveryDrains)
   report.put("presentationTimingRetirementTestPassed",passed)
   report.put("presentationTimingRetirementTestPolicy","FIFO_ONLY_THREE_FORCED_RETIREMENTS_ALLOW_COMPLETED_RECOVERY_DRAINS_REQUIRE_ZERO_POST_DRAIN_OUTSTANDING_AND_VALID_SHUTDOWN_FENCE_AUDIT")
   runOnUiThread{
    presentationRunning=false
    monitor.removeCallbacks(monitorTask)
    latestRetirementJson=report.toString(2)
    saveRetirementButton.isEnabled=report.has("presentationTimingRetirementEvents")
    status.text=if(passed)
     "PASS · 3/3 forced retirements · $completedDrains/$drainCalls total timing drains · $additionalRecoveryDrains additional recovery drains · shutdown fences signalled after device idle · $preDrainOutstanding timing requests recovered · 2 swapchain rebuilds · 1 surface reacquisition"
    else
     "FAILED · cycles ${report.optInt("lifecycleCyclesCompleted")}/3 · drains $completedDrains/$drainCalls · pending before drain $preDrainOutstanding · unreturned after drain $postDrainOutstanding · shutdown fences before/after idle ${report.optLong("unsignalledFencesBeforeShutdownDeviceIdle")}/${report.optLong("unsignalledFencesAfterShutdownDeviceIdle")} · idle result ${report.optString("shutdownDeviceWaitIdleResultName","unavailable")} · FIFO integrity ${report.optString("presentationTimingIntegrityStatus","unavailable")}"
    presentationStatus.text=if(passed)
     "Phase 0.93D PASS · FIFO swapchain-retirement timing collection verified"
     else "Phase 0.93D FAILED · inspect and save retirement JSON"
    liveStats.text="Retirement events: $drainCalls · completed: $completedDrains · additional recoveries: $additionalRecoveryDrains · expected drains: $expectedDrainCalls · shutdown fences before/after idle: ${report.optLong("unsignalledFencesBeforeShutdownDeviceIdle")}/${report.optLong("unsignalledFencesAfterShutdownDeviceIdle")} · post-idle fence queries failed: ${report.optLong("shutdownFenceStatusQueryFailuresAfterIdle")} · forced swapchains: ${report.optInt("forcedSwapchainRecreations")} · forced surfaces: ${report.optInt("forcedSurfaceRecreations")}"
    button.isEnabled=true
   }
  }
 }
 private fun startTest(){
  val surface=activeSurface
  if(presentationRunning){presentationStatus.text="Test already running.";return}
  if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){presentationStatus.text="Surface not ready. Wait and try again.";return}
  automationRunning=false;automationCancelRequested=false;maxThermalStatus=currentThermalStatus()
  presentationRunning=true
  presentationStatus.text="Running ${selectedMinutes}-minute Vulkan stress test…"
  monitor.post(monitorTask)
  durationStopper=Runnable{if(presentationRunning){presentationStatus.text="Requested duration reached · stopping Vulkan renderer…";NativeVulkanProbe.stopSurface()}}
  monitor.postDelayed(durationStopper!!,selectedMinutes*60*1000L)
  captureCurrentDisplayMode()
  thread(name="Peanuts-Vulkan-Stress"){
  val activeRefreshBeforeRun=waitForRequestedRefreshRate()
  val report=try{JSONObject(NativeVulkanProbe.present(surface,surfaceWidth,surfaceHeight,selectedMinutes*60,selectedPresentMode,selectedImageCount,selectedRefreshRateHz)).put("activeDisplayRefreshRateHzBeforeRun",activeRefreshBeforeRun)}catch(_:Exception){JSONObject("{\"ok\":false,\"stage\":\"stressTestException\"}")}
   runOnUiThread{
    presentationRunning=false;monitor.removeCallbacks(monitorTask);durationStopper?.let{monitor.removeCallbacks(it)};durationStopper=null
    val durationReached=report.optLong("elapsedMs")>=selectedMinutes*60*1000L-1000L
    if(report.optBoolean("ok"))presentationStatus.text="${if(durationReached)"PASS · duration reached" else if(report.optBoolean("stopped"))"STOPPED by user" else "PASS"} · ${report.optLong("presentRequestsSubmitted")} present requests · ${"%.2f".format(report.optDouble("averageRenderLoopIntervalMs"))} ms/render-loop interval · ${report.optLong("vkErrors")} Vulkan errors"
    else presentationStatus.text="FAILED · ${report.optString("stage")} · VkResult ${report.optInt("vkResult")}"
    liveStats.text=summaryFor(report,maxThermalStatus)
   }
  }
 }
 private fun summaryFor(report:JSONObject,thermal:Int):String{
  val supported=report.optJSONArray("supportedPresentModes")?.let{a->(0 until a.length()).joinToString(", "){a.optString(it)}}?:"unknown"
  val memory=ActivityManager.MemoryInfo()
  (getSystemService(ACTIVITY_SERVICE) as ActivityManager).getMemoryInfo(memory)
  val availableFraction=if(memory.totalMem>0L) memory.availMem.toDouble()/memory.totalMem.toDouble() else Double.NaN
  val guestBudget=report.optDouble("guestFrameBudgetMs",Double.NaN).takeIf{it.isFinite()&&it>0.0}
  val recommendation=org.peanuts.atmosphere.runtime.PerformanceGovernor.evaluate(
   org.peanuts.atmosphere.runtime.PerformanceGovernor.Input(
    guestBudget,
    report.optDouble("renderLoopIntervalP95Ms",Double.NaN).takeIf{it.isFinite()},
    report.optDouble("cpuRecordSubmitP95Ms",Double.NaN).takeIf{it.isFinite()},
    report.optDouble("gpuExecutionP95Ms",Double.NaN).takeIf{it.isFinite()&&report.optInt("gpuTimestampSamples")>0},
    thermal,
    availableFraction,
    false,
    memory.lowMemory
   )
  )
  return "Swapchain: ${report.optString("presentMode","FIFO")} (requested ${report.optString("requestedPresentMode","FIFO")}, supported ${report.optBoolean("presentModeSupported")}, fallback ${report.optBoolean("presentModeFallback")}) · actual images ${report.optInt("swapchainImages")} (user min request ${report.optInt("userRequestedImageCount")}, Vk minImageCount ${report.optInt("requestedImageCount")}, actual >= request ${report.optBoolean("actualImageCountAtLeastRequested")}, driver added images ${report.optBoolean("driverAllocatedAdditionalImages")}, request surface-clamped ${report.optBoolean("imageCountClampedBySurfaceLimits")}, surface min/max ${report.optInt("surfaceMinImageCount")}/${report.optInt("surfaceMaxImageCount")}) · frame slots ${report.optInt("frameSlots")}\nSupported present modes: $supported\nElapsed: ${report.optLong("elapsedMs")/1000}s · Present requests: ${report.optLong("presentRequestsSubmitted")} · Vulkan errors: ${report.optLong("vkErrors")}\nRender-loop interval P50/P95/P99: ${"%.2f".format(report.optDouble("renderLoopIntervalP50Ms"))}/${"%.2f".format(report.optDouble("renderLoopIntervalP95Ms"))}/${"%.2f".format(report.optDouble("renderLoopIntervalP99Ms"))} ms · max ${"%.2f".format(report.optDouble("renderLoopIntervalMaxMs"))} ms\nRender-loop intervals >16.67 ms: ${report.optLong("renderLoopIntervalsOver16_67Ms")} · >33.33 ms: ${report.optLong("renderLoopIntervalsOver33_33Ms")}\nPacing target ${report.optInt("requestedPacingFps")} FPS · paced frame-start P50/P95/P99 ${"%.3f".format(report.optDouble("pacedFrameStartIntervalP50Ms"))}/${"%.3f".format(report.optDouble("pacedFrameStartIntervalP95Ms"))}/${"%.3f".format(report.optDouble("pacedFrameStartIntervalP99Ms"))} ms · late frames ${report.optLong("pacingLateFrames")} · skipped deadlines ${report.optLong("pacingSkippedDeadlines")}\nCPU record+submit P50/P95/P99: ${"%.3f".format(report.optDouble("cpuRecordSubmitP50Ms"))}/${"%.3f".format(report.optDouble("cpuRecordSubmitP95Ms"))}/${"%.3f".format(report.optDouble("cpuRecordSubmitP99Ms"))} ms · max thermal status: $thermal\nGPU execution P50/P95/P99: ${"%.3f".format(report.optDouble("gpuExecutionP50Ms"))}/${"%.3f".format(report.optDouble("gpuExecutionP95Ms"))}/${"%.3f".format(report.optDouble("gpuExecutionP99Ms"))} ms · max ${"%.3f".format(report.optDouble("gpuExecutionMaxMs"))} ms · samples ${report.optInt("gpuTimestampSamples")} · timestamps ${if(report.optBoolean("gpuTimestampSupported"))"supported" else "unavailable"}\nFence wait P50/P95/P99: ${"%.3f".format(report.optDouble("fenceWaitP50Ms"))}/${"%.3f".format(report.optDouble("fenceWaitP95Ms"))}/${"%.3f".format(report.optDouble("fenceWaitP99Ms"))} ms\nImage acquire P50/P95/P99: ${"%.3f".format(report.optDouble("imageAcquireP50Ms"))}/${"%.3f".format(report.optDouble("imageAcquireP95Ms"))}/${"%.3f".format(report.optDouble("imageAcquireP99Ms"))} ms\nPresent call P50/P95/P99: ${"%.3f".format(report.optDouble("presentCallP50Ms"))}/${"%.3f".format(report.optDouble("presentCallP95Ms"))}/${"%.3f".format(report.optDouble("presentCallP99Ms"))} ms\nActual presentation P50/P95/P99: ${"%.3f".format(report.optDouble("actualPresentIntervalP50Ms"))}/${"%.3f".format(report.optDouble("actualPresentIntervalP95Ms"))}/${"%.3f".format(report.optDouble("actualPresentIntervalP99Ms"))} ms · samples ${report.optInt("actualPresentIntervalSamples")} · timing integrity ${report.optString("presentationTimingIntegrityStatus","n/a")} · records/request ${"%.1f".format(report.optDouble("presentationTimingRecordCoveragePercent"))}% · timestamps/request ${"%.1f".format(report.optDouble("actualPresentationTimestampCoveragePercent"))}% · timestamps/returned ${"%.1f".format(report.optDouble("actualPresentationTimestampCoverageOfReturnedRecordsPercent"))}% · unreturned ${report.optLong("presentationTimingUnreturnedPresentRequests")} · MAILBOX unreported/replaced ${report.optLong("presentationTimingMailboxUnreportedOrReplacedRequests")} · known not displayed ${report.optLong("presentationTimingMailboxNotDisplayedRecords")} · final drain ${"%.1f".format(report.optDouble("presentationTimingFinalDrainDurationMs"))} ms (${if(report.optBoolean("presentationTimingFinalDrainStable"))"stable" else "not stable"}) · timing polls ${report.optLong("presentationTimingPolls")} · records ${report.optLong("presentationTimingRecordsReturned")} · query ${report.optString("presentationTimingQueryVkResultName","n/a")} · read ${report.optString("presentationTimingReadVkResultName","n/a")}\nDisplay refresh cycle: ${"%.3f".format(report.optDouble("refreshCycleDurationMs"))} ms · measured target ${"%.2f".format(report.optDouble("displayTargetHz"))} Hz · GOOGLE timing ${if(report.optBoolean("displayTimingFunctionsAvailable"))"available" else "unavailable"}\nResource leases: prepared ${report.optLong("surfaceResourceSubmissionReservationsPrepared")} · committed ${report.optLong("surfaceResourceSubmissionReservationsCommitted")} · cancelled ${report.optLong("surfaceResourceSubmissionReservationsCancelled")} · frame-fence retirements ${report.optLong("surfaceResourceSubmissionFrameFenceRetirements")} · device-idle retirements ${report.optLong("surfaceResourceSubmissionDeviceIdleRetirements")}\nSurface lifecycle: swapchain recreations ${report.optLong("swapchainRecreations")} · VkSurface reacquisitions ${report.optLong("surfaceRecreations")} · resize events ${report.optLong("resizeEventsObserved")} · OUT_OF_DATE recoveries ${report.optLong("outOfDateRecoveries")} · SURFACE_LOST recoveries ${report.optLong("surfaceLostRecoveries")}\nFence-not-ready at recreation/shutdown: ${report.optLong("unsignalledFencesAtRecreation")}/${report.optLong("unsignalledFencesAtShutdown")} · uncollected shutdown lease records: ${report.optLong("rendererTeardownPendingSubmissions")}\nSystem memory available: ${memory.availMem/1048576L} / ${memory.totalMem/1048576L} MiB (${"%.1f".format(availableFraction*100.0)}%) · low-memory flag: ${memory.lowMemory}\nGovernor advisory: ${recommendation.action} · ${recommendation.reason}"
 }
 private fun requestAutomatedBenchmark(){
  val surface=activeSurface
  if(presentationRunning){presentationStatus.text="A Vulkan test is already running.";return}
  if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){presentationStatus.text="Surface not ready. Wait and try again.";return}
  val systemRefreshHz=try{windowManager.defaultDisplay.refreshRate.toInt().coerceAtLeast(1)}catch(_:Exception){selectedRefreshRateHz.coerceAtLeast(1)}
  val input=android.widget.EditText(this).apply{
   inputType=android.text.InputType.TYPE_CLASS_NUMBER
   setText(minOf(systemRefreshHz,60).toString())
   setSelection(text.length)
   isSingleLine=true
  }
  android.app.AlertDialog.Builder(this)
   .setTitle("Guest-native cadence target")
   .setMessage("Enter the game's native FPS for this benchmark (1–$systemRefreshHz FPS). FIFO and MAILBOX will use the same target. The Android display refresh rate will not be changed.")
   .setView(input)
   .setPositiveButton("RUN"){_,_->
    val targetFps=input.text.toString().toIntOrNull()
    if(targetFps==null||targetFps !in 1..systemRefreshHz){
     presentationStatus.text="Invalid cadence target. Enter an integer from 1 to $systemRefreshHz FPS."
    }else startAutomatedBenchmark(targetFps)
   }
   .setNegativeButton("CANCEL",null)
   .show()
 }
 private fun startAutomatedBenchmark(cadenceFps:Int){
  val surface=activeSurface
  if(presentationRunning){presentationStatus.text="A Vulkan test is already running.";return}
  if(surface==null||!surface.isValid||surfaceWidth<=0||surfaceHeight<=0){presentationStatus.text="Surface not ready. Wait and try again.";return}
  captureCurrentDisplayMode()
  automationRunning=true;automationCancelRequested=false;presentationRunning=true;maxThermalStatus=currentThermalStatus()
  latestBenchmarkJson="";saveBenchmarkButton.isEnabled=false
  monitor.post(monitorTask)
  val width=surfaceWidth;val height=surfaceHeight
  val systemRefreshHz=try{windowManager.defaultDisplay.refreshRate.toInt().coerceAtLeast(1)}catch(_:Exception){selectedRefreshRateHz}
  selectedRefreshRateHz=systemRefreshHz
  val plan=PresentModeBenchmarkPlan.counterbalanced()
  val runSeconds=30;val cooldownSeconds=10
  presentationStatus.text="Present-mode comparison starting · 0/${plan.size} configurations · system refresh ${systemRefreshHz} Hz · cadence ${cadenceFps} FPS"
  thread(name="Peanuts-Vulkan-AutoBenchmark"){
   val started=System.currentTimeMillis()
   val initialRequestedRefreshRate=selectedRefreshRateHz
   val displayRefreshBefore=try{windowManager.defaultDisplay.refreshRate.toDouble()}catch(_:Exception){0.0}
   val battery=getSystemService(BATTERY_SERVICE) as BatteryManager
   val batteryStart=battery.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
   val gpuInventory=try{JSONObject(NativeVulkanProbe.run())}catch(_:Exception){JSONObject("{\"ok\":false,\"stage\":\"gpuInventoryException\"}")}
   val results=JSONArray()
   var abortReason=""
   for((index,config) in plan.withIndex()){
    if(automationCancelRequested) { abortReason="Stopped by user";break }
    val thermalBefore=currentThermalStatus()
    maxThermalStatus=maxOf(maxThermalStatus,thermalBefore)
    if(thermalBefore>=PowerManager.THERMAL_STATUS_SEVERE){abortReason="Severe thermal status before run ${index+1}";break}
    val targetHz=systemRefreshHz;val mode=config.presentMode;val pacingTargetFps=cadenceFps;val imageCount=0
    val activeRefreshBeforeRun=try{windowManager.defaultDisplay.refreshRate.toDouble()}catch(_:Exception){0.0}
    runOnUiThread{presentationStatus.text="Present-mode comparison · ${index+1}/${plan.size} · system ${targetHz} Hz · ${config.presentModeName} · round ${config.round} · $pacingTargetFps FPS · $runSeconds seconds"}
    val raw=try{NativeVulkanProbe.present(surface,width,height,runSeconds,mode,imageCount,targetHz,pacingTargetFps)}catch(_:Exception){"{\"ok\":false,\"stage\":\"automatedBenchmarkException\"}"}
    val native=try{JSONObject(raw)}catch(_:Exception){JSONObject("{\"ok\":false,\"stage\":\"invalidNativeJson\"}")}
    val entry=JSONObject()
    entry.put("activeDisplayRefreshRateHzBeforeRun",activeRefreshBeforeRun)
    entry.put("activeDisplayRefreshRateHzAfterRun",try{windowManager.defaultDisplay.refreshRate.toDouble()}catch(_:Exception){0.0})
    entry.put("requestedDisplayRefreshRateHz",targetHz)
    entry.put("displayRefreshRateMatched",kotlin.math.abs(activeRefreshBeforeRun-targetHz.toDouble())<1.0)
    entry.put("refreshRateTargetPolicy","SYSTEM_CURRENT_NO_RUNTIME_TARGET_SWITCH")
    entry.put("actualPresentationTelemetryAvailable",native.optInt("actualPresentationTimestampSamples")>0)
    entry.put("actualPresentationTelemetryStatus",native.optString("presentationTimingIntegrityStatus",if(native.optInt("actualPresentationTimestampSamples")>0)"PARTIAL_OR_UNVALIDATED" else "UNAVAILABLE_NO_ACTUAL_PRESENTATION_TIMESTAMPS"))
    entry.put("presentationTimingCollectionPassed",native.optBoolean("presentationTimingCollectionPassed"))
    entry.put("presentationTimingValidationPassed",native.optBoolean("presentationTimingValidationPassed"))
    entry.put("presentationTimingCoveragePolicy",native.optString("presentationTimingCoveragePolicy"))
    entry.put("presentationTimingMailboxUnreportedOrReplacedRequests",native.optLong("presentationTimingMailboxUnreportedOrReplacedRequests"))
    entry.put("presentationTimingMailboxNotDisplayedRecords",native.optLong("presentationTimingMailboxNotDisplayedRecords"))
    entry.put("presentationTimingFinalDrainStable",native.optBoolean("presentationTimingFinalDrainStable"))
    entry.put("presentationTimingRecordCoveragePercent",native.optDouble("presentationTimingRecordCoveragePercent",0.0))
    entry.put("actualPresentationTimestampCoveragePercent",native.optDouble("actualPresentationTimestampCoveragePercent",0.0))
    entry.put("requestedGuestNativeCadenceFps",pacingTargetFps)
    entry.put("guestCadenceSource","USER_CONFIGURED_BENCHMARK_TARGET_NOT_LIVE_GUEST")
    entry.put("index",index+1);entry.put("benchmarkRunOrdinal",index+1);entry.put("comparisonRound",config.round);entry.put("positionInRound",config.positionInRound);entry.put("comparisonOrderPolicy","COUNTERBALANCED_AB_BA");entry.put("requestedPresentMode",config.presentModeName)
    entry.put("requestedImageCount",if(imageCount==0)"AUTO" else imageCount)
    entry.put("thermalStatusBefore",thermalBefore);entry.put("thermalStatusAfter",currentThermalStatus());val memorySnapshot=ActivityManager.MemoryInfo();(getSystemService(ACTIVITY_SERVICE) as ActivityManager).getMemoryInfo(memorySnapshot);entry.put("availableSystemMemoryBytes",memorySnapshot.availMem);entry.put("totalSystemMemoryBytes",memorySnapshot.totalMem);entry.put("lowMemory",memorySnapshot.lowMemory)
    entry.put("completedAtEpochMs",System.currentTimeMillis());entry.put("nativeReport",native)
    results.put(entry)
    maxThermalStatus=maxOf(maxThermalStatus,entry.optInt("thermalStatusAfter"))
    runOnUiThread{
     liveStats.text="Present-mode comparison · ${index+1}/${plan.size} complete\n${if(native.optBoolean("ok"))summaryFor(native,maxThermalStatus) else "FAILED · ${native.optString("stage")} · VkResult ${native.optInt("vkResult")}"}"
    }
    if(!native.optBoolean("ok")){abortReason="Vulkan test failed at configuration ${index+1}: ${native.optString("stage")}";break}
    if(automationCancelRequested){abortReason="Stopped by user";break}
    val thermalAfter=currentThermalStatus()
    if(thermalAfter>=PowerManager.THERMAL_STATUS_SEVERE){abortReason="Severe thermal status after run ${index+1}";break}
    if(index<plan.lastIndex){
     for(second in cooldownSeconds downTo 1){
      if(automationCancelRequested)break
      runOnUiThread{presentationStatus.text="Run ${index+1}/${plan.size} complete · cooling down $second seconds"}
      try{Thread.sleep(1000)}catch(_:InterruptedException){automationCancelRequested=true;break}
     }
    }
   }
   val batteryEnd=battery.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
   val displayRefreshAfter=try{windowManager.defaultDisplay.refreshRate.toDouble()}catch(_:Exception){0.0}
   val refreshRatesJson=supportedRefreshRatesJson()
   val completed=results.length()==plan.size
   val report=JSONObject()
   report.put("schema","peanuts-atmosphere-vulkan-present-mode-comparison-v5")
   report.put("benchmarkPhase","0.93")
    report.put("comparisonProtocol","COUNTERBALANCED_AB_BA")
    report.put("comparisonRounds",2)
    report.put("repetitionsPerMode",2)
    report.put("plannedPresentModeOrder",JSONArray().apply{plan.forEach{put(it.presentModeName)}})
    report.put("frameRatePolicy","GUEST_NATIVE_CADENCE_NO_FPS_UPSCALING_OR_UNLOCK")
   report.put("requestedGuestNativeCadenceFps",cadenceFps)
   report.put("guestCadenceSource","USER_CONFIGURED_BENCHMARK_TARGET_NOT_LIVE_GUEST")
   report.put("fifoAndMailboxUseSameCadence",true)
   report.put("hostPresentRequestCounterSemantics","successful_vkQueuePresentKHR_requests_not_confirmed_displayed_frames")
   report.put("renderLoopIntervalSemantics","host_wall_interval_including_acquire_submit_present_not_displayed_frame_interval")
   report.put("actualPresentationTelemetrySemantics","FIFO expects timing records for successful presents; MAILBOX may omit timing records or return zero actual/earliest timestamps for images not displayed. Missing MAILBOX records after a stable final drain are unreported-or-replaced requests, not an exact dropped-frame count.")
   report.put("refreshRateTargetPolicy","SYSTEM_CURRENT_NO_RUNTIME_TARGET_SWITCH")
   report.put("appVersion",BuildConfig.VERSION_NAME);report.put("appVersionCode",BuildConfig.VERSION_CODE)
   report.put("deviceManufacturer",android.os.Build.MANUFACTURER);report.put("deviceModel",android.os.Build.MODEL)
   report.put("device",android.os.Build.DEVICE);report.put("product",android.os.Build.PRODUCT)
   report.put("androidRelease",android.os.Build.VERSION.RELEASE);report.put("apiLevel",android.os.Build.VERSION.SDK_INT)
   report.put("buildFingerprint",android.os.Build.FINGERPRINT)
   report.put("abi",android.os.Build.SUPPORTED_ABIS.joinToString(","))
   report.put("surfaceWidthPx",width);report.put("surfaceHeightPx",height);report.put("displayRefreshRateHz",displayRefreshAfter)
   report.put("displayRefreshRateHzBeforeRun",displayRefreshBefore);report.put("displayRefreshRateHzAfterRun",displayRefreshAfter)
   report.put("testedSystemDisplayRefreshRateHz",systemRefreshHz);report.put("preferredDisplayModeId",preferredDisplayModeId);report.put("initialSystemRefreshRateHz",initialRequestedRefreshRate)
   report.put("supportedDisplayRefreshRatesHz",refreshRatesJson)
   report.put("batteryPercentStart",batteryStart);report.put("batteryPercentEnd",batteryEnd)
   report.put("vulkanDeviceInventory",gpuInventory)
   report.put("startedAtEpochMs",started);report.put("finishedAtEpochMs",System.currentTimeMillis())
   report.put("plannedConfigurations",plan.size);report.put("completedConfigurations",results.length())
   report.put("configurationDurationSeconds",runSeconds);report.put("cooldownSeconds",cooldownSeconds)
   report.put("maxThermalStatus",maxThermalStatus);report.put("finalThermalStatus",currentThermalStatus())
   report.put("completed",completed);report.put("cancelled",automationCancelRequested)
   report.put("abortReason",abortReason);report.put("results",results)
   latestBenchmarkJson=report.toString(2)
   runOnUiThread{
    presentationRunning=false;automationRunning=false;monitor.removeCallbacks(monitorTask)
    saveBenchmarkButton.isEnabled=true
    presentationStatus.text=if(completed)"PRESENT-MODE COMPARISON COMPLETE · ${results.length()}/${plan.size} configurations · save JSON report" else "PRESENT-MODE COMPARISON INCOMPLETE · ${results.length()}/${plan.size} configurations · $abortReason · save partial JSON report"
    liveStats.text=(0 until results.length()).joinToString("\n"){i->
     val e=results.getJSONObject(i);val n=e.getJSONObject("nativeReport")
     "${e.optInt("benchmarkRunOrdinal")}. round ${e.optInt("comparisonRound")} position ${e.optInt("positionInRound")} · ${e.optInt("requestedDisplayRefreshRateHz")} Hz · ${e.optString("requestedPresentMode")} · cadence ${e.optInt("requestedGuestNativeCadenceFps")} FPS · actual-present P50 ${if(e.optBoolean("actualPresentationTelemetryAvailable"))"%.3f".format(n.optDouble("actualPresentIntervalP50Ms"))+" ms" else "unavailable"} · timing ${e.optString("actualPresentationTelemetryStatus")} (${ "%.1f".format(e.optDouble("actualPresentationTimestampCoveragePercent"))}% timestamps) · paced-start P50 ${"%.3f".format(n.optDouble("pacedFrameStartIntervalP50Ms"))} ms · errors ${n.optLong("vkErrors")}"
    } + "\nThermal max: $maxThermalStatus · report ready to save."
   }
  }
 }
 private fun savePresentationTimingRetirementReport(){
  if(latestRetirementJson.isBlank()){presentationStatus.text="No presentation timing retirement report available yet.";return}
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-presentation-timing-retirement-v4.json")
  }
  startActivityForResult(intent,9046)
 }
 
 private fun saveInFlightSurfaceDestroyReport(){
  if(latestInFlightSurfaceDestroyJson.isBlank()){
   presentationStatus.text="No in-flight SurfaceView destruction report available yet."
   return
  }
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-inflight-surfaceview-destruction-v1.json")
  }
  startActivityForResult(intent,9047)
 }
private fun saveActivityLifecycleReport(){
  if(latestActivityLifecycleJson.isBlank()){
   presentationStatus.text="No Activity lifecycle report available yet."
   return
  }
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-activity-background-foreground-v1.json")
  }
  startActivityForResult(intent,9048)
 }
 private fun saveActivityDestructionNegativeReport(){
  if(latestActivityDestructionNegativeJson.isBlank()){
   presentationStatus.text="No Activity-destruction negative-control report is available yet."
   return
  }
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-activity-destruction-negative-v1.json")
  }
  startActivityForResult(intent,9049)
 }
 private fun savePhase091lReport(){
  if(latestPhase091lJson.isBlank()){
   phase091lStatus?.text="No Phase 0.91L report is available yet."
   return
  }
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-process-cold-relaunch-v1.json")
  }
  startActivityForResult(intent,9051)
 }
 private fun savePhase091mReport(){
  if(latestPhase091mJson.isBlank()){
   phase091mStatus?.text="No Phase 0.91M report is available yet."
   return
  }
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-inflight-vulkan-process-kill-v1.json")
  }
  startActivityForResult(intent,9052)
 }
 private fun savePhase093hReport(){
  if(latestPhase093hJson.isBlank()){
   phase093hStatus.text="No Phase 0.93H report is available yet."
   return
  }
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-process-death-lifecycle-audit-v1.json")
  }
  startActivityForResult(intent,9050)
 }
 private fun applyPhase093hReport(reportJson:String){
  if(reportJson.isBlank())return
  latestPhase093hJson=reportJson
  val report=try{JSONObject(reportJson)}catch(_:Throwable){JSONObject()}
  val passed=report.optBoolean("testPassed")
  phase093hStatus.text=if(passed)
   "PASS · same-process Activity recreation distinguished from process death · interrupted audit rejected after cold relaunch"
   else "FAILED · Phase 0.93H · "+report.optString("failureStage","unknown")+" · inspect JSON"
  savePhase093hButton.isEnabled=true
  phase093hStartButton.isEnabled=true
  phase093hArmButton.isEnabled=false
 }
 private fun completePhase093hReport(report:JSONObject){
  val json=report.toString(2)
  val committed=phase093hPreferences().edit()
   .putString(PHASE093H_REPORT_KEY,json)
   .remove(PHASE093H_CHECKPOINT_KEY)
   .commit()
  latestPhase093hJson=json
  phase093hStartButton.isEnabled=true
  phase093hArmButton.isEnabled=false
  savePhase093hButton.isEnabled=committed
  phase093hStatus.text=if(committed){
   if(report.optBoolean("testPassed"))
    "PASS · Activity recreation stayed in one process; killProcess cold relaunch recovered and rejected the unfinished audit."
   else "FAILED · "+report.optString("failureStage","unknown")+" · save JSON for inspection."
  }else{
   "REPORT GENERATED IN MEMORY · SharedPreferences commit failed; checkpoint retained for recovery."
  }
 }
 private fun applyActivityDestructionNegativeReport(reportJson:String){
  if(reportJson.isBlank())return
  latestActivityDestructionNegativeJson=reportJson
  val report=try{JSONObject(reportJson)}catch(_:Throwable){JSONObject()}
  val passed=report.optBoolean("testPassed")
  activityDestructionNegativeStatus.text=if(passed)
   "PASS · onDestroy released all waiters · incomplete callback sequence rejected · false-positive guard verified"
   else "FAILED · Activity-destroy negative control · "+report.optString("failureStage","unknown")+" · inspect JSON"
  saveActivityDestructionNegativeButton.isEnabled=true
 }
 private fun saveBenchmarkReport(){
  if(latestBenchmarkJson.isBlank()){presentationStatus.text="No benchmark report available yet.";return}
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE);type="application/json"
   putExtra(Intent.EXTRA_TITLE,"peanuts-atmosphere-vulkan-benchmark-v5.json")
  }
  startActivityForResult(intent,9045)
 }
 private fun runNcaHeaderRegionRead(uri:Uri,status:TextView,button:Button){
  val requestGeneration=packageSelectionGeneration.snapshot()
  thread(name="Peanuts-Phase-0.97-NCA-Header"){
   var permissionLost=false
   val report=try{
    if(!NativeVulkanProbe.isLoaded)throw IllegalStateException("Native runtime library is not loaded: ${NativeVulkanProbe.loadFailure ?: "no loader error captured"}")
    val raw=contentResolver.openFileDescriptor(uri,"r")?.use{descriptor->
     NativeVulkanProbe.readFirstNcaEncryptedHeaderRegion(descriptor.fd)
    }?:throw IllegalStateException("Document provider did not return a readable file descriptor")
    JSONObject(raw)
   }catch(error:SecurityException){
    // Defer selection invalidation until the main-thread generation check.
    // A stale worker must not revoke a newer document selection.
    permissionLost=true
    JSONObject().put("ok",false).put("stage","androidDocumentPermission")
     .put("error","persistedReadPermissionRevoked")
   }catch(error:Exception){
    JSONObject().put("ok",false).put("stage","ncaPrefixRead")
     .put("error",error.message?:error.javaClass.simpleName)
   }
   runOnUiThread{
    if(!packageSelectionGeneration.isCurrent(requestGeneration)||selectedPackageUri!=uri)return@runOnUiThread
    button.isEnabled=true
    if(permissionLost){
     packageRestorePermissionLost=true
     selectedPackageUri=null
     selectedPackageFormat="unknown"
     packagePrefsCleanupPackagePermission()
    }
    status.text=if(report.optBoolean("ok"))
     "PASS · "+report.optString("format")+" · Read "+report.optInt("encryptedHeaderRegionBytesRead")+" bytes from "+
      report.optString("entryName")+" ("+report.optLong("entrySize")+" bytes). Full encrypted header region captured; raw magic visible: "+
      report.optBoolean("rawMagicVisible",false)+
      ". AES-XTS decryption, signature/integrity verification, CNMT parsing, ExeFS extraction and title launch remain unsupported."
     else if(report.optString("stage")=="androidDocumentPermission")
      "Package read permission was lost. Select the NSP package again."
     else
      "NCA header-region read did not pass · "+report.optString("stage","unknown")+
       " / "+report.optString("error","unknownError")
   }
  }
 }

 private fun runNcaHeaderDecryption(packageUri:Uri,keysUri:Uri,status:TextView,button:Button,verifyAllContents:Boolean){
  val requestGeneration=packageSelectionGeneration.snapshot()
  contentVerificationCancelFlag?.set(true)
  contentVerificationCancelFlag=null
  cancelContentVerificationButton.isEnabled=false
  val decryptRequest=ncaDecryptRequestGeneration.advance()
  val cancelFlag=if(verifyAllContents)AtomicBoolean(false) else null
  val lastProgressBytes=AtomicLong(0)
  val lastProgressRecord=AtomicInteger(0)
  if(verifyAllContents){
   contentVerificationCancelFlag=cancelFlag
   cancelContentVerificationButton.isEnabled=true
  }
  val progressListener=if(verifyAllContents) object:NativeVulkanProbe.ContentVerificationListener{
   override fun onProgress(recordIndex:Int,recordCount:Int,bytesHashed:Long,entryName:String):Boolean{
    if(cancelFlag?.get()==true)return false
    val previousRecord=lastProgressRecord.getAndSet(recordIndex)
    val previousBytes=lastProgressBytes.get()
    if(previousRecord!=recordIndex || bytesHashed-previousBytes>=8L*1024L*1024L){
     lastProgressBytes.set(bytesHashed)
     runOnUiThread{
      if(!isFinishing&&!isDestroyed&&ncaDecryptRequestGeneration.isCurrent(decryptRequest)&&cancelFlag?.get()!=true){
       status.text="Verifying CNMT content "+recordIndex+"/"+recordCount+
        " · "+entryName+" · "+bytesHashed+" bytes streamed. Tap Cancel to stop safely."
      }
     }
    }
    return cancelFlag?.get()!=true
   }
  }else null
  thread(name=if(verifyAllContents)"Peanuts-CNMT-Content-Verification" else "Peanuts-Phase-2.06-NCA-Header-XTS"){
   val report=try{
    if(!NativeVulkanProbe.isLoaded)throw IllegalStateException("Native runtime library is not loaded: ${NativeVulkanProbe.loadFailure ?: "no loader error captured"}")
    val raw=contentResolver.openFileDescriptor(packageUri,"r")?.use{packageDescriptor->
     contentResolver.openFileDescriptor(keysUri,"r")?.use{keysDescriptor->
      NativeVulkanProbe.decryptFirstNcaHeaderRegion(packageDescriptor.fd,keysDescriptor.fd,verifyAllContents,progressListener)
     }?:throw IllegalStateException("Could not open the selected prod.keys document")
    }?:throw IllegalStateException("Could not open the selected NSP/XCI document")
    JSONObject(raw)
   }catch(error:SecurityException){
    JSONObject().put("ok",false).put("stage","androidDocumentPermission")
     .put("error","packageOrHeaderKeyPermissionRevoked")
   }catch(error:Exception){
    JSONObject().put("ok",false).put("stage","ncaHeaderDecrypt")
     .put("error",error.message?:error.javaClass.simpleName)
   }
   runOnUiThread{
    // Button ownership and package freshness are separate. Only this active
    // decrypt may release its button; stale selection results may not update
    // status, and a destroyed Activity must not mutate its old view hierarchy.
    if(isFinishing||isDestroyed||
       !ncaDecryptRequestGeneration.isCurrent(decryptRequest))return@runOnUiThread
    button.isEnabled=true
    if(verifyAllContents){
     contentVerificationCancelFlag=null
     cancelContentVerificationButton.isEnabled=false
    }
    if(!packageSelectionGeneration.isCurrent(requestGeneration)||
       selectedPackageUri!=packageUri||selectedHeaderKeysUri!=keysUri)return@runOnUiThread
    if(report.optBoolean("ok")){
     status.text="PASS · "+report.optString("format")+" · AES-XTS decrypted "+report.optInt("decryptedHeaderRegionBytes")+
      " bytes · "+report.optString("ncaFormat")+" · Program ID 0x"+report.optString("programId")+
      " · content size "+report.optLong("contentSize")+" bytes · key generation "+
      report.optInt("properKeyGeneration")+" · rights ID "+report.optString("rightsId")+
      "\nStructural main-header parsing passed. Production Sign1 RSA-PSS: "+
      (if(report.optBoolean("headerSignatureVerified")) "VERIFIED" else report.optString("headerSignatureStatus","not verified"))+
      " · key generation "+report.optInt("header1SignatureKeyGeneration")+
      " · NCA AES-CTR key unwrap: "+report.optString("ncaAesCtrKeyStatus","not resolved")+
      " (section data is checked only for supported AES-CTR layouts)"+
      " · section-data integrity: "+report.optString("sectionIntegrityStatus","not reported")+
      " · verified "+report.optInt("sectionIntegrityVerifiedCount")+"/"+report.optInt("sectionIntegritySectionCount")+
      " · unsupported "+report.optInt("sectionIntegrityUnsupportedCount")+
      " · failed "+report.optInt("sectionIntegrityFailedCount")+
      "\nCNMT: "+(if(report.optBoolean("cnmtParsed")){
       "parsed · title ID 0x"+report.optString("cnmtTitleId")+
       " · version "+report.optInt("cnmtVersion")+
       " · content records "+report.optInt("cnmtContentCount")+
       " · package NCA references "+report.optInt("cnmtContentCatalogMatchedCount")+"/"+report.optInt("cnmtContentCatalogRecordCount")+
       " ("+report.optString("cnmtContentCatalogStatus","not attempted")+")"+
       " · meta records "+report.optInt("cnmtContentMetaCount")+
       " · trailing digest independently verified: "+report.optBoolean("cnmtTrailingDigestVerified")+
       "\nCNMT extended header: "+(if(report.optBoolean("cnmtExtendedHeaderValidated"))
        "validated"+
        (if(report.optBoolean("cnmtExtendedDataOpaque"))" · nested data opaque" else " · nested data validated")+
        " · declared size checked: "+report.optBoolean("cnmtExtendedDataSizeValidated")
        else if(report.optBoolean("cnmtExtendedHeaderRecognized"))
         "recognized · "+report.optString("cnmtExtendedHeaderError","not validated")
        else "unrecognized · opaque")+
       (if(report.optInt("cnmtSystemUpdateDataVersion")>0)
        " · SystemUpdate v"+report.optInt("cnmtSystemUpdateDataVersion")+
        " · variations "+report.optInt("cnmtFirmwareVariationCount")+
        " · variation metas "+report.optInt("cnmtFirmwareVariationMetaCount")
        else "")+
       (if(report.optInt("cnmtType")==0x81)
        " · Patch tables history/delta-history/delta/fragment-set: "+
         report.optInt("cnmtPatchHistoryCount")+"/"+report.optInt("cnmtPatchDeltaHistoryCount")+"/"+
         report.optInt("cnmtPatchDeltaCount")+"/"+report.optInt("cnmtPatchFragmentSetCount")+
         " · history/delta content: "+report.optInt("cnmtPatchHistoryContentCount")+"/"+
         report.optInt("cnmtPatchDeltaContentCount")+
         " · fragment indicators: "+report.optInt("cnmtPatchFragmentIndicatorCount")
        else "")
      }else{
       "not parsed · "+report.optString("cnmtStatus","not attempted")
      })+

      (if(verifyAllContents)
       "\nFull content SHA-256: "+report.optString("cnmtContentHashVerificationStatus","not reported")+
       " · verified "+report.optInt("cnmtContentHashVerifiedCount")+"/"+
       report.optInt("cnmtContentHashRecordCount")+" · bytes hashed "+
       report.optLong("cnmtContentHashBytesHashed")+
       (if(report.optString("cnmtContentHashVerificationStatus")=="cancelled")" · CANCELLED"
        else if(report.optBoolean("cnmtContentHashVerificationPassed"))" · PASS" else " · NOT VERIFIED")
       else "")+
      " · Sign2: not verified · ticket/rights: not processed · ExeFS: not extracted · title launch: not performed."
    }else{
     status.text="NCA header decryption did not pass · "+report.optString("stage","unknown")+
      " / "+report.optString("error","unknownError")+
      (if(report.has("parserError"))" · main-header parser error "+report.optInt("parserError") else "")
     if(report.optString("stage")=="androidDocumentPermission"){
      selectedPackageUri=null
      packageRestorePermissionLost=true
      packagePrefsCleanupPackagePermission()
      selectedHeaderKeysUri=null
      headerKeysRestorePermissionLost=true
      packagePrefsCleanupHeaderKeyPermission()
     }
    }
   }
  }
 }

 private fun packagePrefsCleanupPackagePermission(){
  getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
   .remove(PACKAGE_SELECTION_URI_KEY).apply()
 }

 private fun packagePrefsCleanupHeaderKeyPermission(){
  getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
   .remove(HEADER_KEY_URI_KEY).apply()
 }

 private class WipingKeyByteArrayOutputStream : java.io.ByteArrayOutputStream() {
  fun wipe() {
   java.util.Arrays.fill(buf,0,count,0.toByte())
   reset()
  }
 }

 private fun readBoundedKeyDocument(uri:Uri,maximumBytes:Int=1024*1024):ByteArray{
  val output=WipingKeyByteArrayOutputStream()
  val buffer=ByteArray(8192)
  try{
   contentResolver.openInputStream(uri)?.use{input->
    while(true){
     val count=input.read(buffer)
     if(count<0)break
     if(count==0)continue
     if(count>maximumBytes-output.size())throw IllegalArgumentException("prod.keys exceeds the $maximumBytes-byte limit")
     output.write(buffer,0,count)
    }
   }?:throw IllegalStateException("Could not open the selected prod.keys document")
   return output.toByteArray()
  }finally{
   java.util.Arrays.fill(buffer,0.toByte())
   output.wipe()
  }
 }

 private fun createAuthenticatedSessionForFormat(
  fileDescriptor:Int,
  format:String,
  prodKeys:ByteArray,
  titleKeys:ByteArray?,
  memorySample:AndroidHostProfile
 ):String{
  return if(normalizePackageFormat(format)=="XCI"){
   NativeVulkanProbe.createAuthenticatedTitleSessionFromXci(
    fileDescriptor,prodKeys,titleKeys,
    memorySample.totalMemoryBytes,memorySample.availableMemoryBytes,
    memorySample.memoryThresholdBytes,memorySample.lowMemory,memorySample.lowRamDevice)
  }else{
   NativeVulkanProbe.createAuthenticatedTitleSessionFromPfs0(
    fileDescriptor,prodKeys,titleKeys,
    memorySample.totalMemoryBytes,memorySample.availableMemoryBytes,
    memorySample.memoryThresholdBytes,memorySample.lowMemory,memorySample.lowRamDevice)
  }
 }

 private fun startAuthenticatedTitleSession(){
  val packageUri=selectedPackageUri
  val keysUri=selectedHeaderKeysUri
  val cheatFileUri=selectedCheatFileUri
  if(packageUri==null){
   authenticatedTitleSessionStatus.text="Select an NSP or XCI game package first."
   return
  }
  val fmt=normalizePackageFormat(selectedPackageFormat)
  if(fmt!="PFS0"&&fmt!="XCI"){
   val msg="Title session requires a valid NSP/PFS0 or XCI package (detected format: $selectedPackageFormat)."
   authenticatedTitleSessionStatus.text=msg
   showLaunchErrorDialog("Unsupported Package Format",msg)
   return
  }
  if(keysUri==null){
   authenticatedTitleSessionStatus.text="Select your own prod.keys document first. Keys are read only for loading and then cleared."
   return
  }
  if(authenticatedTitleSessionWorker?.isAlive==true){
   authenticatedTitleSessionStatus.text="A title session is already running."
   return
  }
  if(!NativeVulkanProbe.isLoaded){
   authenticatedTitleSessionStatus.text="Rust native runtime could not load · "+(NativeVulkanProbe.loadFailure?:"unknown native-library error")
   return
  }

  authenticatedTitleSessionStopRequested=false
  authenticatedTitleSessionStartButton.isEnabled=false
  authenticatedTitleSessionStopButton.isEnabled=true
  authenticatedTitleSessionStatus.text="Rust is authenticating metadata NCA/CNMT, Program NCA, NPDM and NSO…"

  val titleKeysUriSnapshot=selectedTitleKeysUri
  val worker=thread(name="Peanuts-Authenticated-Title-Session"){
   var handle=0L
   var keyBytes:ByteArray?=null
   var titleKeyBytes:ByteArray?=null
   var terminalState=""
   var failure=""
   try{
    keyBytes=readBoundedKeyDocument(keysUri,1024*1024)
    if(titleKeysUriSnapshot!=null){
     titleKeyBytes=readBoundedKeyDocument(titleKeysUriSnapshot,1024*1024)
    }
    val created=contentResolver.openFileDescriptor(packageUri,"r")?.use{descriptor->
     val memorySample=AndroidHostProfile.collect(applicationContext)
     JSONObject(createAuthenticatedSessionForFormat(
     descriptor.fd,fmt,keyBytes!!,titleKeyBytes,memorySample))
    }?:throw IllegalStateException("Could not open the selected NSP package")
    if(!created.optBoolean("ok")){
     val detail=created.optString("detail","").takeIf{it.isNotBlank()}?.let{" ($it)"}.orEmpty()
     throw IllegalStateException("Rust title load failed · "+created.optString("error","unknown")+
      " · status "+created.optInt("status")+detail)
    }
    handle=created.optString("sessionHandle","0").toLongOrNull()
     ?:created.optLong("sessionHandle",0L)
    if(handle<=0L)throw IllegalStateException("Rust returned an invalid session handle")
    authenticatedTitleSessionHandle=handle

    runOnUiThread{
     if(!isFinishing&&!isDestroyed){
      val memoryPlan=created.optJSONObject("memoryBudgetPlan")
      val memoryMiB=created.optLong("guestResidentBackingBudgetBytes",created.optLong("guestMemoryBudgetBytes"))/(1024L*1024L)
      val poolMiB=created.optLong("switchApplicationPoolBytes",0L)/(1024L*1024L)
      val reserveMiB=memoryPlan?.optLong("hostReserveBytes",0L)?.div(1024L*1024L)?:0L
      authenticatedTitleSessionStatus.text="Authenticated NSO loaded · program "+created.optString("programId")+
       " · entry "+created.optString("entryPoint")+
       " · resident backing allowance "+memoryMiB+" MiB · Switch ApplicationPool "+poolMiB+" MiB · host reserve "+reserveMiB+" MiB · running bounded CPU slices (graphics not connected)"
     }
    }

    var slices=0L
    while(!authenticatedTitleSessionStopRequested){
     val step=JSONObject(NativeVulkanProbe.runAuthenticatedTitleSessionSlice(handle,100000L))
     if(!step.optBoolean("ok")){
      val detail=step.optString("detail","").takeIf{it.isNotBlank()}?.let{" ($it)"}.orEmpty()
      failure="CPU slice failed · "+step.optString("error","unknown")+
       " · status "+step.optInt("status")+detail
      PeanutsLogStore.error(failure)
      break
     }
     slices=step.optLong("slicesCompleted",slices+1)
     terminalState=step.optString("processState","unknown")
     if(slices==1L||slices%20L==0L){
      val status="Guest CPU · "+terminalState+" · "+slices+" slices · thread "+
       step.optString("threadId")+" · "+step.optString("disposition")
      runOnUiThread{
       if(!isFinishing&&!isDestroyed)authenticatedTitleSessionStatus.text=status
      }
     }
     if(terminalState=="stopped"||terminalState=="faulted")break
     Thread.sleep(1L)
    }
   }catch(error:Exception){
    failure=error.message?:error.javaClass.simpleName
   }finally{
    keyBytes?.let{java.util.Arrays.fill(it,0.toByte())}
    titleKeyBytes?.let{java.util.Arrays.fill(it,0.toByte())}
    if(handle>0L){
     val released=try{
      JSONObject(NativeVulkanProbe.stopAuthenticatedTitleSession(handle))
     }catch(error:Exception){
      JSONObject().put("ok",false).put("error",error.message?:error.javaClass.simpleName)
     }
     if(released.optBoolean("ok")){
      authenticatedTitleSessionHandle=0L
     }else{
      if(failure.isNotEmpty())failure+=" · "
      failure+="release failed · "+released.optString("error","unknown")
     }
    }
    runOnUiThread{
     if(!isFinishing&&!isDestroyed){
      val stillOwned=authenticatedTitleSessionHandle!=0L
      authenticatedTitleSessionStartButton.isEnabled=!stillOwned
      authenticatedTitleSessionStopButton.isEnabled=stillOwned
      authenticatedTitleSessionStatus.text=when{
       failure.isNotEmpty()->"Title session issue · "+failure
       stillOwned->"Session handle retained; press Stop and Release to retry cleanup."
       terminalState=="stopped"->"Guest process stopped · Rust released process memory and thread/TLS resources."
       terminalState=="faulted"->"Guest process faulted · Rust released process memory and thread/TLS resources."
       authenticatedTitleSessionStopRequested->"Stopped at a CPU-slice boundary · all session resources released."
       else->"Title session ended · all Rust session resources released."
      }
     }
    }
   }
  }
  authenticatedTitleSessionWorker=worker
 }

 private fun requestStopAuthenticatedTitleSession(){
  val worker=authenticatedTitleSessionWorker
  if(worker?.isAlive==true){
   authenticatedTitleSessionStopRequested=true
   authenticatedTitleSessionStopButton.isEnabled=false
   authenticatedTitleSessionStatus.text="Stop requested · waiting for the current bounded CPU slice to finish."
   return
  }
  val handle=authenticatedTitleSessionHandle
  if(handle<=0L){
   authenticatedTitleSessionStatus.text="No retained title session to release."
   authenticatedTitleSessionStopButton.isEnabled=false
   return
  }
  authenticatedTitleSessionStopButton.isEnabled=false
  thread(name="Peanuts-Title-Session-Release"){
   runCatching{NativeVulkanProbe.handOffTitleSessionToRustShell(0L)}
   val result=try{
    JSONObject(NativeVulkanProbe.stopAuthenticatedTitleSession(handle))
   }catch(error:Exception){
    JSONObject().put("ok",false).put("error",error.message?:error.javaClass.simpleName)
   }
   if(result.optBoolean("ok")){
     authenticatedTitleSessionHandle=0L
     activeTitleSessionTitleId=""
    }
   runOnUiThread{
    if(!isFinishing&&!isDestroyed){
     val released=result.optBoolean("ok")
     authenticatedTitleSessionStartButton.isEnabled=released
     authenticatedTitleSessionStopButton.isEnabled=!released
     authenticatedTitleSessionStatus.text=if(released)
      "Title session released · guest process memory and thread/TLS resources freed."
     else "Title session release failed · "+result.optString("error","unknown")
    }
   }
  }
 }

 private fun isSafeTurnipLibraryName(name:String):Boolean=
  name.length in 4..128 &&
   name.endsWith(".so") &&
   !name.contains("/") &&
   !name.contains("\\") &&
   !name.contains("..") &&
   name.all{it.isLetterOrDigit()||it=='.'||it=='_'||it=='-'}

 private fun restoreSavedTurnipDriver(libraryName:String){
  if(!isSafeTurnipLibraryName(libraryName)){
   clearCustomTurnipSelection()
   return
  }
  if(!NativeVulkanProbe.isLoaded){
   turnipDriverStatus.text="Vulkan driver: native library not loaded; Turnip restore skipped."
   return
  }
  val activeDir=java.io.File(filesDir,"turnip/active")
  val driverFile=java.io.File(activeDir,libraryName)
  if(!driverFile.isFile){
   clearCustomTurnipSelection()
   return
  }
  thread(name="Peanuts-Restore-Turnip"){
   val result=try{
    JSONObject(NativeVulkanProbe.activateCustomTurnipForShell(
     activeDir.absolutePath,applicationInfo.nativeLibraryDir,libraryName))
   }catch(error:Exception){
    JSONObject().put("ok",false).put("reason",error.message?:error.javaClass.simpleName)
   }
   runOnUiThread{
    if(isFinishing||isDestroyed)return@runOnUiThread
    if(result.optBoolean("ok")){
     turnipDriverStatus.text="Turnip armed for Rust shell: ${result.optString("driverName",libraryName)} (${result.optString("driverInfo")})"
    }else{
     turnipDriverStatus.text="Saved Turnip restore failed (${result.optString("stage",result.optString("reason","unknown"))}); using system Vulkan."
    }
   }
  }
 }

 private fun clearCustomTurnipSelection(){
  selectedTurnipLibraryName=""
  getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
   .remove(TURNIP_LIB_NAME_KEY).apply()
  if(NativeVulkanProbe.isLoaded){
   runCatching{NativeVulkanProbe.clearCustomTurnipForShell()}
  }
  turnipDriverStatus.text="Vulkan driver: Android system default (Adreno 810)."
 }

 private fun installTurnipDriverFromUri(uri:Uri){
  if(!NativeVulkanProbe.isLoaded){
   turnipDriverStatus.text="Native runtime library is not loaded."
   return
  }
  if(NativeVulkanProbe.activeTitleSessionHandle()>0L){
   turnipDriverStatus.text="Stop the active title session before changing the Vulkan driver."
   return
  }
  turnipDriverStatus.text="Importing Turnip driver package into app-private storage…"
  thread(name="Peanuts-Install-Turnip"){
   val maxDriverBytes=64L*1024L*1024L
   val turnipRoot=java.io.File(filesDir,"turnip")
   val stagingDir=java.io.File(turnipRoot,"staging")
   val activeDir=java.io.File(turnipRoot,"active")
   val outcome=try{
    if(stagingDir.exists())stagingDir.deleteRecursively()
    if(!stagingDir.mkdirs())throw IllegalStateException("Could not create private driver staging directory")
    var detectedName=""
    var metaLibraryName=""
    var firstSoName=""
    val docName=contentResolver.query(uri,arrayOf(android.provider.OpenableColumns.DISPLAY_NAME),null,null,null)?.use{cursor->
     if(cursor.moveToFirst())cursor.getString(0).orEmpty() else ""
    }.orEmpty()
    if(docName.endsWith(".so",ignoreCase=true)){
     val targetName=if(isSafeTurnipLibraryName(docName))docName else "libvulkan_freedreno.so"
     val outFile=java.io.File(stagingDir,targetName)
     var total=0L
     val buf=ByteArray(16*1024)
     contentResolver.openInputStream(uri)?.use{input->
      java.io.FileOutputStream(outFile).use{out->
       while(true){
        val n=input.read(buf)
        if(n<0)break
        total+=n
        if(total>maxDriverBytes)throw IllegalArgumentException("Turnip driver exceeds 64 MiB limit")
        out.write(buf,0,n)
       }
      }
     }?:throw IllegalStateException("Could not open selected Turnip driver file")
     if(total<=0L)throw IllegalArgumentException("Selected Turnip driver file is empty")
     firstSoName=targetName
    }else{
     var totalExtracted=0L
     var entries=0
     val buf=ByteArray(16*1024)
     contentResolver.openInputStream(uri)?.use{raw->
      java.util.zip.ZipInputStream(raw).use{zip->
       while(true){
        val entry=zip.nextEntry?:break
        entries++
        if(entries>64)throw IllegalArgumentException("Turnip zip contains too many entries")
        if(entry.isDirectory){zip.closeEntry();continue}
        val entryName=entry.name.replace('\\','/')
        if(entryName.startsWith("/")||entryName.contains("..")){
         throw IllegalArgumentException("Unsafe path in Turnip zip: $entryName")
        }
        val baseName=entryName.substringAfterLast('/')
        if(baseName=="meta.json"||isSafeTurnipLibraryName(baseName)){
         val outFile=java.io.File(stagingDir,baseName)
         var entryBytes=0L
         java.io.FileOutputStream(outFile).use{out->
          while(true){
           val n=zip.read(buf)
           if(n<0)break
           entryBytes+=n
           totalExtracted+=n
           if(entryBytes>maxDriverBytes||totalExtracted>maxDriverBytes){
            throw IllegalArgumentException("Turnip zip exceeds 64 MiB uncompressed limit")
           }
           out.write(buf,0,n)
          }
         }
         if(baseName=="meta.json"&&entryBytes in 1..65536){
          val meta=JSONObject(outFile.readText(Charsets.UTF_8))
          val cand=meta.optString("libraryName","")
          if(isSafeTurnipLibraryName(cand))metaLibraryName=cand
         }else if(isSafeTurnipLibraryName(baseName)&&firstSoName.isEmpty()){
          firstSoName=baseName
         }
        }
        zip.closeEntry()
       }
      }
     }?:throw IllegalStateException("Could not open selected Turnip zip")
    }
    detectedName=when{
     metaLibraryName.isNotEmpty()&&java.io.File(stagingDir,metaLibraryName).isFile->metaLibraryName
     firstSoName.isNotEmpty()&&java.io.File(stagingDir,firstSoName).isFile->firstSoName
     else->throw IllegalArgumentException("No valid .so Vulkan driver found inside selection")
    }
    if(activeDir.exists())activeDir.deleteRecursively()
    if(!stagingDir.renameTo(activeDir))throw IllegalStateException("Could not commit extracted Turnip driver directory")
    val probe=JSONObject(NativeVulkanProbe.activateCustomTurnipForShell(
     activeDir.absolutePath,applicationInfo.nativeLibraryDir,detectedName))
    probe.put("selectedLibraryName",detectedName)
   }catch(error:Exception){
    stagingDir.deleteRecursively()
    JSONObject().put("ok",false).put("reason",error.message?:error.javaClass.simpleName)
   }
   runOnUiThread{
    if(isFinishing||isDestroyed)return@runOnUiThread
    if(outcome.optBoolean("ok")){
     val lib=outcome.optString("selectedLibraryName")
     selectedTurnipLibraryName=lib
     getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
      .putString(TURNIP_LIB_NAME_KEY,lib).apply()
     val label=outcome.optString("driverName",lib)
     val info=outcome.optString("driverInfo","")
     turnipDriverStatus.text="Turnip active for Rust shell: $label ($info) · lib=$lib"
    }else{
     turnipDriverStatus.text="Turnip import failed: ${outcome.optString("stage",outcome.optString("reason","unknown"))} ${outcome.optString("reason","")}"
    }
   }
  }
 }

 private fun launchGameFromLibrary(game:GameLibraryItem){
  if(game.verificationStatus!="VERIFIED"){
   showLaunchErrorDialog(
    "Package Not Launchable",
    "This library entry is marked ${game.verificationStatus}. Only an authenticated base-game package can be launched. Check the folder assignment, keys and package integrity, then rescan."
   )
   return
  }
  val options=game.updateOptions.distinctBy{it.version}.sortedBy{it.version}
  if(options.size>1){
   val labels=(listOf("Base game — no update")+options.map{it.label}).toTypedArray()
   var selectedIndex=options.size
   AlertDialog.Builder(this)
    .setTitle("Choose Game Update")
    .setMessage("The highest verified version is selected by default. You can choose another version for this launch.")
    .setSingleChoiceItems(labels,selectedIndex){_,which->selectedIndex=which}
    .setPositiveButton("Launch"){_,_->
     val selected=options.getOrNull(selectedIndex-1)
     prepareAndLaunchLibraryGame(game,selected?.uri.orEmpty())
    }
    .setNegativeButton("Cancel",null)
    .show()
   return
  }
  prepareAndLaunchLibraryGame(game,options.lastOrNull()?.uri?:game.latestUpdateUri)
 }

 private fun prepareAndLaunchLibraryGame(game:GameLibraryItem,updateUri:String){
  val titleId=normalizeModTitleId(game.titleId).orEmpty()
  selectedModFolderTitleId=titleId
  selectedModFolderUri=if(titleId.isNotBlank()){
   val prefs=getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE)
   restoreLibraryTreeUri(prefs,modFolderPrefsKey(titleId))
  }else null
  selectedCheatFileTitleId=titleId
  selectedCheatFileUri=if(titleId.isNotBlank()){
   val prefs=getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE)
   restoreLibraryTreeUri(prefs,cheatFilePrefsKey(titleId))
  }else null
  val uri=Uri.parse(game.uri)
  selectedPackageUri=uri
  selectedUpdatePackageUri=updateUri.takeIf{it.isNotBlank()}?.let(Uri::parse)
  selectedDlcPackageUris=game.dlcPackageUris.take(256)
  selectedPackageDisplayName=game.displayName
  selectedPackageSizeBytes=game.sizeBytes
  selectedPackageFormat=normalizePackageFormat(game.format)
  launchAuthenticatedTitleInRustShell()
 }

 private fun launchAuthenticatedTitleInRustShell(){
  val packageUri=selectedPackageUri
  val updatePackageUri=selectedUpdatePackageUri
  val dlcPackageUris=selectedDlcPackageUris.take(256)
  // Snapshot title-bound mod state before the worker starts; changing the focused
  // library tile cannot redirect an already-running launch to another title's mod.
  val modFolderUriForLaunch=selectedModFolderUri
  val modFolderTitleIdForLaunch=selectedModFolderTitleId
  // Snapshot the cheat URI and identity with the selected game before the worker starts.
  val cheatFileUriForLaunch=selectedCheatFileUri
  val cheatFileTitleIdForLaunch=selectedCheatFileTitleId
  val keysUri=selectedHeaderKeysUri
  if(packageUri==null){
   val msg="No game selected. Choose a game folder or .nsp package in Settings first."
   authenticatedTitleSessionStatus.text=msg
   showLaunchErrorDialog("Game File Missing",msg)
   return
  }
  if(keysUri==null){
   val msg="prod.keys is missing. Select your own prod.keys file in Settings before launching a game."
   authenticatedTitleSessionStatus.text=msg
   showLaunchErrorDialog("prod.keys Required",msg)
   return
  }
  if(authenticatedTitleSessionWorker?.isAlive==true){
   val msg="Stop the active diagnostic CPU session before launching the game."
   authenticatedTitleSessionStatus.text=msg
   showLaunchErrorDialog("Session Already Running",msg)
   return
  }
  if(!NativeVulkanProbe.isLoaded){
   val msg="Native runtime library failed to load: ${NativeVulkanProbe.loadFailure ?: "unknown linker error"}"
   authenticatedTitleSessionStatus.text=msg
   PeanutsLogStore.error(msg)
   showLaunchErrorDialog("Native Runtime Unavailable",msg)
   return
  }
  authenticatedTitleSessionStartButton.isEnabled=false
  authenticatedTitleSessionStatus.text="Validating package and creating title session…"
  PeanutsLogStore.info("Launching game '${selectedPackageDisplayName.ifBlank{packageUri.toString()}}' (format=$selectedPackageFormat, turnip=${selectedTurnipLibraryName.ifBlank{"system"}})")
  val titleKeysUri=selectedTitleKeysUri
  thread(name="Peanuts-Launch-Rust-Shell"){
   var prodKeys:ByteArray?=null
   var titleKeys:ByteArray?=null
   var createdHandle=0L
   var updateMountStatus=""
   val errorMsg=try{
    val existing=NativeVulkanProbe.activeTitleSessionHandle()
    if(existing>0L)throw IllegalStateException("Another title session ($existing) is already active. Stop it before launching a new game.")
    // Validate format on the worker thread so restored or folder-scanned items work reliably.
    val detected=contentResolver.openFileDescriptor(packageUri,"r")?.use{descriptor->
     JSONObject(NativeVulkanProbe.validateSwitchPackageFileDescriptor(descriptor.fd))
    }?:throw IllegalStateException("Could not open the selected game document for reading. Re-select it in Settings if storage permission expired.")
    if(!detected.optBoolean("ok")){
     val reason=detected.optString("detail",detected.optString("error","unsupportedPackageFormat"))
     throw IllegalStateException("Package validation rejected this file: $reason")
    }
    val normFmt=normalizePackageFormat(detected.optString("format","unknown"))
    selectedPackageFormat=normFmt
    if(normFmt!="PFS0"&&normFmt!="XCI"){
     throw IllegalStateException("Detected unsupported package format '$normFmt'. Select a valid NSP/PFS0 or XCI.")
    }
    prodKeys=readBoundedKeyDocument(keysUri,1024*1024)
    if(titleKeysUri!=null){
     titleKeys=readBoundedKeyDocument(titleKeysUri,1024*1024)
    }
    val memorySample=AndroidHostProfile.collect(applicationContext)
    // Configure the Rust three-pool accountant before title/session creation,
    // so package, IVFC and RomFS transient allocations are charged from launch.
    NativeVulkanProbe.setRustShellMemoryPoolSample(
     memorySample.totalMemoryBytes,memorySample.availableMemoryBytes,
     memorySample.memoryThresholdBytes,memorySample.lowMemory,memorySample.lowRamDevice)
    val created=contentResolver.openFileDescriptor(packageUri,"r")?.use{descriptor->
     JSONObject(createAuthenticatedSessionForFormat(
      descriptor.fd,normFmt,prodKeys!!,titleKeys,memorySample))
    }?:throw IllegalStateException("Could not open the selected NSP package descriptor.")
    if(!created.optBoolean("ok")){
     val code=created.optString("error","unknown")
     val status=created.optInt("status")
     val detail=created.optString("detail","")
     throw IllegalStateException(buildString{
      append("Title load failed ($code, status $status)")
      if(detail.isNotBlank())append(": ").append(detail)
     })
    }
    createdHandle=created.optString("sessionHandle","0").toLongOrNull()
     ?:created.optLong("sessionHandle",0L)
    if(createdHandle<=0L)throw IllegalStateException("Rust returned an invalid session handle ($createdHandle).")

    if(updatePackageUri!=null){
     val mountReport=contentResolver.openFileDescriptor(packageUri,"r")?.use{baseDescriptor->
      contentResolver.openFileDescriptor(updatePackageUri,"r")?.use{updateDescriptor->
       val json=if(normFmt=="PFS0"){
        NativeVulkanProbe.mountAuthenticatedTitleSessionBktrUpdateFromPfs0(
         createdHandle,baseDescriptor.fd,updateDescriptor.fd,prodKeys!!,titleKeys,0
        )
       }else{
        NativeVulkanProbe.mountAuthenticatedTitleSessionBktrUpdateFromXci(
         createdHandle,baseDescriptor.fd,updateDescriptor.fd,prodKeys!!,titleKeys,0
        )
       }
       JSONObject(json)
      }?:throw IllegalStateException("The selected update document is no longer readable. Regrant the Updates folder permission and rescan.")
     }?:throw IllegalStateException("The selected base game document is no longer readable. Regrant the Games folder permission and rescan.")
     if(!mountReport.optBoolean("ok")){
      throw IllegalStateException(
       "Update mount failed · "+mountReport.optString("stage","BKTR")+
        " · status "+mountReport.optInt("status")
      )
     }
     updateMountStatus=if(normFmt=="XCI"){
      " · authenticated XCI secure-partition + BKTR update mounted"
     }else{
      " · authenticated NSP/PFS0 BKTR update mounted"
     }
    }

    var attachedDlcCount=0
    for(dlcUri in dlcPackageUris){
     val dlcReport=contentResolver.openFileDescriptor(Uri.parse(dlcUri),"r")?.use{dlcDescriptor->
      JSONObject(NativeVulkanProbe.attachAuthenticatedTitleDlcFromPfs0(
       createdHandle,dlcDescriptor.fd,prodKeys!!,titleKeys
      ))
     }?:throw IllegalStateException("A selected DLC document is no longer readable. Regrant the DLC folder permission and rescan.")
     if(!dlcReport.optBoolean("ok")){
      throw IllegalStateException(
       "DLC mount failed · "+dlcReport.optString("stage","AOC")+
        " · status "+dlcReport.optInt("status")
      )
     }
     attachedDlcCount++
    }
    if(attachedDlcCount>0)updateMountStatus+=" · $attachedDlcCount authenticated DLC package(s) mounted"

    if(cheatFileUriForLaunch!=null){
      runCatching{
       val cheatWords=parseAtmosphereCheatFile(cheatFileUriForLaunch)
       val cheatReport=JSONObject(NativeVulkanProbe.setAuthenticatedTitleCheatProgram(
        createdHandle,cheatWords,true
       ))
       if(!cheatReport.optBoolean("ok")){
        throw IllegalStateException(cheatReport.optString("stage","cheatProgram")+" status "+cheatReport.optInt("status"))
       }
       updateMountStatus+=" · Atmosphère cheats enabled (${cheatWords.size} words)"
       PeanutsLogStore.info("Installed ${cheatWords.size} Atmosphère cheat VM words for title $cheatFileTitleIdForLaunch")
      }.onFailure{error->
       updateMountStatus+=" · cheat file rejected"
       PeanutsLogStore.warn("Cheat program was not installed: ${error.message?:error.javaClass.simpleName}")
      }
     }

     val modTree=modFolderUriForLaunch
    val modTitleId=modFolderTitleIdForLaunch
    if(modTree!=null&&modTitleId.isNotBlank()){
     val staged=stageLayeredFsModDirectory(modTree,modTitleId)
     val modRoot=java.io.File(staged,"romfs").takeIf{it.isDirectory}?:staged
     val modReport=JSONObject(NativeVulkanProbe.attachAuthenticatedTitleLayeredFsModFromDirectory(
      createdHandle,modRoot.absolutePath
     ))
     if(!modReport.optBoolean("ok")){
      throw IllegalStateException(
       "LayeredFS mod mount failed · "+modReport.optString("stage","LayeredFS")+
        " · status "+modReport.optInt("status")
      )
     }
     updateMountStatus+=" · LayeredFS mod attached"
     PeanutsLogStore.info("Attached LayeredFS mod for title $modTitleId from staged directory ${modRoot.name}")
    }

    NativeVulkanProbe.handOffTitleSessionToRustShell(createdHandle)
    authenticatedTitleSessionHandle=createdHandle
    activeTitleSessionTitleId=cheatFileTitleIdForLaunch
    ""
   }catch(error:Exception){
    if(createdHandle>0L){
     runCatching{NativeVulkanProbe.handOffTitleSessionToRustShell(0L)}
     runCatching{NativeVulkanProbe.stopAuthenticatedTitleSession(createdHandle)}
     authenticatedTitleSessionHandle=0L
    }
    error.message?:error.javaClass.simpleName
   }finally{
    prodKeys?.let{java.util.Arrays.fill(it,0.toByte())}
    titleKeys?.let{java.util.Arrays.fill(it,0.toByte())}
   }
   runOnUiThread{
    if(isFinishing||isDestroyed)return@runOnUiThread
    if(errorMsg.isEmpty()&&createdHandle>0L){
     authenticatedTitleSessionStopButton.isEnabled=true
     authenticatedTitleSessionStatus.text="Running session $createdHandle in Rust shell (16:9 Vulkan + AAudio)."
     PeanutsLogStore.info("Handed session $createdHandle to PeanutsGameActivity$updateMountStatus")
     startActivity(Intent(this@MainActivity,PeanutsGameActivity::class.java))
    }else{
     authenticatedTitleSessionStartButton.isEnabled=true
     authenticatedTitleSessionStatus.text="Launch error: $errorMsg"
     PeanutsLogStore.error("Game launch failed: $errorMsg")
     showLaunchErrorDialog("Game Failed to Launch",errorMsg)
    }
    refreshSwitchHome()
   }
  }
 }

 private fun inspectSwitchPackageDocument(uri:Uri){
  contentVerificationCancelFlag?.set(true)
  val requestGeneration=packageSelectionGeneration.advance()
  packageSelectionStatus.text="Opening package document and identifying NSP/PFS0 or XCI/HFS0…"
  thread(name="Peanuts-Switch-Package-Inspect"){
   var permissionLost=false
   val rawReport=try{
    if(!NativeVulkanProbe.isLoaded)throw IllegalStateException("Native runtime library is not loaded: ${NativeVulkanProbe.loadFailure ?: "no loader error captured"}")
    contentResolver.openFileDescriptor(uri,"r")?.use{descriptor->
     val legacy=JSONObject(NativeVulkanProbe.inspectSwitchPackageFileDescriptor(descriptor.fd))
     val rust=JSONObject(NativeVulkanProbe.inspectSwitchPackageFileDescriptorRust(descriptor.fd))
     val format=legacy.optString("format","unknown")
     val agreement=legacy.optBoolean("ok")&&rust.optBoolean("ok")&&format==rust.optString("format")&&
      when(format){
       "PFS0"->legacy.optLong("entryCount")==rust.optLong("entryCount")&&
        legacy.optLong("ncaCount")==rust.optLong("ncaCount")&&
        legacy.optLong("dataRegionSize")==rust.optLong("dataRegionSize")
       "XCI"->legacy.optLong("rootPartitionCount")==rust.optLong("rootPartitionCount")&&
        legacy.optLong("secureEntryCount")==rust.optLong("secureEntryCount")&&
        legacy.optLong("secureNcaCount")==rust.optLong("secureNcaCount")&&
        legacy.optLong("rootPartitionHashesVerified")==rust.optLong("rootPartitionHashesVerified")&&
        legacy.optLong("rootPartitionHashBytesVerified")==rust.optLong("rootPartitionHashBytesVerified")&&
        legacy.optLong("secureEntryHashesVerified")==rust.optLong("secureEntryHashesVerified")&&
        legacy.optLong("secureHashBytesVerified")==rust.optLong("secureHashBytesVerified")
       else->false
      }
     legacy.put("rustPackageReader",rust).put("rustReaderAgreement",agreement)
     if(!agreement){
      legacy.put("ok",false).put("stage","rustPackageReaderMismatch")
       .put("error",if(!rust.optBoolean("ok"))rust.optString("error","rustReaderFailed") else "nativeRustParserDisagreement")
     }
     legacy.toString()
    }?:throw IllegalStateException("Document provider did not return a readable file descriptor")
   }catch(error:SecurityException){
    permissionLost=true
    JSONObject().put("ok",false).put("stage","androidDocumentPermission")
     .put("error","persistedReadPermissionRevoked").toString()
   }catch(error:Exception){
    JSONObject().put("ok",false).put("stage","androidDocumentOpen")
     .put("error",error.message?:error.javaClass.simpleName).toString()
   }
   val report=try{JSONObject(rawReport)}catch(_:Exception){
    JSONObject().put("ok",false).put("stage","packageReport").put("error","invalidNativeReport")
   }
   runOnUiThread{
    // Document-provider requests can finish out of order. Ignore stale reads
    // so an older worker cannot overwrite a newer package selection or revoke it.
    if(!packageSelectionGeneration.isCurrent(requestGeneration)||selectedPackageUri!=uri)return@runOnUiThread
    if(permissionLost){
     packageRestorePermissionLost=true
     selectedPackageUri=null
     getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
      .remove(PACKAGE_SELECTION_URI_KEY).apply()
    }
    if(report.optBoolean("ok")&&report.optString("format")=="XCI"){
     selectedPackageFormat="XCI"
     packageSelectionStatus.text="XCI/HFS0 PASS · root partitions "+
      report.optInt("rootPartitionCount")+" · secure entries "+
      report.optInt("secureEntryCount")+" · secure NCAs "+
      report.optInt("secureNcaCount")+" · verified entry hashes "+
      report.optInt("secureEntryHashesVerified")+" · SHA-256 bytes "+
      report.optLong("secureHashBytesVerified")+
      " · root and secure partition hashes verified.\n"+
      "Rust XCI parser PASS · agrees with Android package reader.\n"+
      "RSA CardHeader signature not verified · NCA decryption, rights/CNMT, ExeFS and title launch not connected."
    }else if(report.optBoolean("ok")){
     selectedPackageFormat="PFS0"
     val entries=report.optJSONArray("entries")
     val preview=if(entries==null)""
      else (0 until minOf(entries.length(),6)).mapNotNull{index->
       entries.optJSONObject(index)?.let{it.optString("name")+" ("+it.optLong("size")+" bytes)"}
      }.joinToString(", ")
     packageSelectionStatus.text="PFS0 metadata PASS · "+report.optInt("entryCount")+
      " entries · "+report.optInt("ncaCount")+" NCA files · data region "+
      report.optLong("dataRegionSize")+" bytes"+
      (if(preview.isNotEmpty())"\n"+preview else "")+
      (if(report.optBoolean("entriesTruncated"))"\nFirst 24 entries shown." else "")+
      "\nRust PFS0 parser PASS · agrees with Android package reader."+
      "\nMetadata only: NCA decryption, CNMT/rights processing and title launch are not connected."
    }else if(report.optString("stage")=="androidDocumentPermission"){
     selectedPackageFormat="unknown"
     packageSelectionStatus.text="Package read permission was lost. Select the NSP/XCI package again. No title was launched."
    }else{
     selectedPackageFormat="unknown"
     packageSelectionStatus.text="Package selected, but container inspection did not pass · "+
      report.optString("stage","unknown")+" / "+report.optString("error","unknownError")+
      "\nRust package-reader agreement: "+(if(report.has("rustReaderAgreement"))report.optBoolean("rustReaderAgreement") else false)+
      ". Container parsing/validation failed. No title was launched."
    }
   }
  }
 }

 @Deprecated("Deprecated in Android API 30; retained for compatibility with the app's current Activity structure")
 override fun onActivityResult(requestCode:Int,resultCode:Int,data:Intent?){
  super.onActivityResult(requestCode,resultCode,data)
  if(requestCode==9066&&resultCode==RESULT_OK&&data?.data!=null){
   installTurnipDriverFromUri(data.data!!)
   return
  }
  if(requestCode==9067&&resultCode==RESULT_OK&&data?.data!=null){
   val uri=data.data!!
   val hasRead=(data.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION)!=0
   var persisted=false
   if(hasRead){
    runCatching{
     contentResolver.takePersistableUriPermission(uri,Intent.FLAG_GRANT_READ_URI_PERMISSION)
     persisted=true
    }
   }
   selectedTitleKeysUri=uri
   val prefs=getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE)
   if(persisted)prefs.edit().putString(TITLE_KEY_URI_KEY,uri.toString()).apply()
   else prefs.edit().remove(TITLE_KEY_URI_KEY).apply()
   titleKeysSelectionStatus.text=if(persisted)"title.keys selected and persisted (URI only; raw keys are never stored)." else "title.keys selected for this session only."
   PeanutsLogStore.info("Selected title.keys (persisted=$persisted)")
   refreshSwitchHome()
   return
  }
  if(requestCode==9068&&resultCode==RESULT_OK&&data?.data!=null){
   val treeUri=data.data!!
   if(treeUri==updateLibraryTreeUri||treeUri==dlcLibraryTreeUri){
    showLaunchErrorDialog("Folder Already Assigned","Choose a different directory for Games. Games, Updates and DLC folders must be independent.")
    return
   }
   if(!persistLibraryTreeReadPermission(treeUri,"Games"))return
   gameLibraryTreeUri=treeUri
   getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit().putString(GAME_FOLDER_URI_KEY,treeUri.toString()).apply()
   PeanutsLogStore.info("Selected game library folder: $treeUri")
   scanGameLibraryFolderAsync(treeUri)
   return
  }
  if((requestCode==9070||requestCode==9071)&&resultCode==RESULT_OK&&data?.data!=null){
   val treeUri=data.data!!
   val isUpdates=requestCode==9070
   val otherAddonTree=if(isUpdates)dlcLibraryTreeUri else updateLibraryTreeUri
   if(treeUri==gameLibraryTreeUri||treeUri==otherAddonTree){
    showLaunchErrorDialog("Folder Already Assigned","Choose a different directory. Games, Updates and DLC folders are independent and cannot share the same tree.")
    return
   }
   if(!persistLibraryTreeReadPermission(treeUri,if(isUpdates)"Updates" else "DLC"))return
   if(isUpdates){
    updateLibraryTreeUri=treeUri
    getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit().putString(UPDATE_FOLDER_URI_KEY,treeUri.toString()).apply()
   }else{
    dlcLibraryTreeUri=treeUri
    getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit().putString(DLC_FOLDER_URI_KEY,treeUri.toString()).apply()
   }
   PeanutsLogStore.info("Selected ${if(isUpdates)"updates" else "DLC"} folder: $treeUri")
   scanGameLibraryFoldersAsync()
   return
  }
  if(requestCode==9073&&resultCode==RESULT_OK&&data?.data!=null){
   val titleId=pendingCheatFileTitleId
   val uri=data.data!!
   if(titleId.isBlank()){
    showLaunchErrorDialog("Cheat File Not Bound","Select a game tile first, then choose its Atmosphère cheat file.")
    return
   }
   val persisted=runCatching{
    contentResolver.takePersistableUriPermission(uri,Intent.FLAG_GRANT_READ_URI_PERMISSION)
   }.isSuccess
   if(!persisted){
    showLaunchErrorDialog("Cheat File Permission","Android did not grant persistent read access. Re-select the cheat file and grant access.")
    return
   }
   getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
    .putString(cheatFilePrefsKey(titleId),uri.toString()).apply()
   if(selectedCheatFileTitleId==titleId)selectedCheatFileUri=uri
   pendingCheatFileTitleId=""
   PeanutsLogStore.info("Persisted Atmosphère cheat file for title $titleId")
   refreshSwitchHome()
   return
  }
  if(requestCode==9072&&resultCode==RESULT_OK&&data?.data!=null){
   val titleId=pendingModFolderTitleId
   val treeUri=data.data!!
   if(titleId.isBlank()){
    showLaunchErrorDialog("Mod Folder Not Bound","Select a game tile first, then choose its LayeredFS mod folder.")
    return
   }
   var persisted=false
   runCatching{
    contentResolver.takePersistableUriPermission(
     treeUri,Intent.FLAG_GRANT_READ_URI_PERMISSION
    )
    persisted=true
   }
   if(!persisted){
    showLaunchErrorDialog("Mod Folder Permission","Android did not grant persistent read access. Re-select the folder and allow access.")
    return
   }
   getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
    .putString(modFolderPrefsKey(titleId),treeUri.toString()).apply()
   if(selectedModFolderTitleId==titleId)selectedModFolderUri=treeUri
   PeanutsLogStore.info("Persisted LayeredFS mod folder for title $titleId")
   pendingModFolderTitleId=""
   refreshSwitchHome()
   return
  }
  if(requestCode==9069&&resultCode==RESULT_OK&&data?.data!=null){
   val outUri=data.data!!
   thread(name="Peanuts-Export-Logs"){
    val okMsg=try{
     val content=PeanutsLogStore.buildStructuredExport(
      context=applicationContext,
      deviceSummary=switchDeviceSummary,
      requiredFilesSummary=buildRequiredFilesSummary(),
      latestTestReportJson=latestUnifiedDiagnosticJson,
      latestTestSummaryText=latestSettingsTestSummary,
      refreshRateHz=selectedRefreshRateHz,
      displaySize=switchDisplaySize,
      turnipName=selectedTurnipLibraryName,
      audioMuted=audioMutedPref,
      touchControlsEnabled=touchControlsPref,
     )
     contentResolver.openOutputStream(outUri)?.use{out->
      out.write(content.toByteArray(Charsets.UTF_8))
      out.flush()
     }?:throw IllegalStateException("Could not open selected log file destination.")
     "Logs exported successfully (${content.length} bytes)."
    }catch(error:Throwable){
     PeanutsLogStore.error("Log export failed",error)
     "Log export failed: ${error.message ?: error.javaClass.simpleName}"
    }
    runOnUiThread{
     exportLogStatus=okMsg
     refreshSwitchHome()
    }
   }
   return
  }
  if(requestCode==9061&&collectingUnifiedTestInputs&&resultCode!=RESULT_OK){
   // Older app versions may have persisted a document without checking its
   // NSP/XCI signature. Never reuse that URI when this run's picker is cancelled.
   skipSavedPackageForUnifiedRun=true
   collectingUnifiedTestInputs=false
   unifiedInputStatus.text=if(selectedPackageUri!=null)
    "Package selection cancelled · the previously saved package is not used for this run. Reselect it to validate the NSP/XCI signature with Rust."
    else "Package selection cancelled · package-dependent checks will be skipped for this run."
   return
  }
  if(requestCode==9061&&resultCode==RESULT_OK&&data?.data!=null){
   val uri=data.data!!
   selectedPackageFormat="unknown"
   val validation=try{
    contentResolver.openFileDescriptor(uri,"r")?.use{descriptor->
     JSONObject(NativeVulkanProbe.validateSwitchPackageFileDescriptor(descriptor.fd))
    }?:JSONObject().put("ok",false).put("stage","packageOpen").put("error","documentCouldNotBeOpened")
   }catch(error:Exception){
    JSONObject().put("ok",false).put("stage","packageInputValidation")
     .put("error",error.message?:error.javaClass.simpleName)
   }
   if(!validation.optBoolean("ok")){
    val detail=validation.optString("detail",validation.optString("error","unsupportedPackageFormat"))
    if(collectingUnifiedTestInputs){
     skipSavedPackageForUnifiedRun=true
     skipSavedKeysForUnifiedRun=true
     collectingUnifiedTestInputs=false
     unifiedInputStatus.text="NSP/XCI selection rejected by Rust · "+detail+
      ". No document was saved and package-dependent checks will be skipped for this run. Select a real .nsp or .xci before retrying."
    }else{
     packageSelectionStatus.text="Package selection rejected by Rust · "+detail+". No document was saved."
    }
    return
   }
   val hasReadGrant=(data.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION)!=0
   var persistentGrant=false
   try{
    if(hasReadGrant){
     contentResolver.takePersistableUriPermission(uri,Intent.FLAG_GRANT_READ_URI_PERMISSION)
     persistentGrant=true
    }
   }catch(error:SecurityException){
    packageSelectionStatus.text="Package selected for this Activity session only; persistent permission was refused. "+(error.message?: "")
   }
   selectedPackageUri=uri
   selectedUpdatePackageUri=null
   selectedDlcPackageUris=emptyList()
   selectedPackageFormat=normalizePackageFormat(validation.optString("format","unknown"))
   val meta=queryDocumentMeta(uri)
   selectedPackageDisplayName=meta.first
   selectedPackageSizeBytes=meta.second
   PeanutsLogStore.info("Selected game package '$selectedPackageDisplayName' (format=$selectedPackageFormat, bytes=$selectedPackageSizeBytes)")
   skipSavedPackageForUnifiedRun=false
   packageRestorePermissionLost=false
   val prefs=getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE)
   if(persistentGrant)prefs.edit().putString(PACKAGE_SELECTION_URI_KEY,uri.toString()).apply()
   else prefs.edit().remove(PACKAGE_SELECTION_URI_KEY).apply()
   if(!persistentGrant)packageSelectionStatus.text="Package selected for this Activity session only. "
   if(collectingUnifiedTestInputs){
    unifiedInputStatus.text="Package selected · "+selectedPackageFormat+" signature verified by Rust. Choose your own prod.keys next; cancel to skip header-decryption checks."
    launchUnifiedKeysPicker()
   }else{
    inspectSwitchPackageDocument(uri)
   }
   return
  }
  if(requestCode==9065&&resultCode==RESULT_OK&&data?.data!=null){
   try{
    val json=latestUnifiedDiagnosticJson
    if(json.isBlank())throw IllegalStateException("No unified test report is available")
    contentResolver.openOutputStream(data.data!!)?.use{output->
     output.write(json.toByteArray(Charsets.UTF_8))
     output.flush()
    }?:throw IllegalArgumentException("Could not open selected JSON destination")
    unifiedStatus.text=unifiedStatus.text.toString()+"\nResults JSON saved. Attach that file in ChatGPT so I can analyse the device results."
   }catch(error:Throwable){
    unifiedStatus.text="Could not save results JSON · "+(error.message?:error.javaClass.simpleName)
   }
   return
  }
  if(requestCode==9064&&resultCode==RESULT_OK&&data?.data!=null){
   try{
    val json=latestCpuMemoryHorizonSuiteJson
    if(json.isBlank())throw IllegalStateException("No consolidated CPU + memory + Horizon report is available")
    contentResolver.openOutputStream(data.data!!)?.use{output->
     output.write(json.toByteArray(Charsets.UTF_8))
     output.flush()
    }?:throw IllegalArgumentException("Could not open selected JSON destination")
    cpuMemoryHorizonSuiteStatus.text="Consolidated CPU + memory + Horizon JSON saved. Upload that file here for analysis."
   }catch(error:Throwable){
    cpuMemoryHorizonSuiteStatus.text="Could not save consolidated regression JSON · "+(error.message?:error.javaClass.simpleName)
   }
  }
  if(requestCode==9063&&resultCode==RESULT_OK&&data?.data!=null){
   try{
    val json=latestBuiltInElfLifecycleJson
    if(json.isBlank())throw IllegalStateException("No built-in ELF lifecycle JSON report is available")
    contentResolver.openOutputStream(data.data!!)?.use{output->
     output.write(json.toByteArray(Charsets.UTF_8))
     output.flush()
    }?:throw IllegalArgumentException("Could not open selected JSON destination")
    elfLifecycleStatus.text="Built-in controlled ELF lifecycle JSON saved. Upload that report here for analysis."
   }catch(error:Throwable){
    elfLifecycleStatus.text="Could not save built-in ELF lifecycle JSON · "+(error.message?:error.javaClass.simpleName)
   }
  }
  if(requestCode==9062&&collectingUnifiedTestInputs&&resultCode!=RESULT_OK){
   skipSavedKeysForUnifiedRun=true
   unifiedInputStatus.text="prod.keys skipped for this run; any previously saved selection is preserved. You can still choose an optional homebrew ARM64 ELF."
   launchUnifiedElfPicker()
   return
  }
  if(requestCode==9062&&resultCode==RESULT_OK&&data?.data!=null){
   val uri=data.data!!
   val grantedFlags=data.flags
   val selectionGeneration=packageSelectionGeneration.snapshot()
   thread(name="Peanuts-Validate-Prod-Keys"){
    val validation=try{
     contentResolver.openFileDescriptor(uri,"r")?.use{descriptor->
      JSONObject(NativeVulkanProbe.validateProdKeysFileDescriptor(descriptor.fd))
     }?:JSONObject().put("ok",false).put("stage","prodKeysOpen").put("error","documentCouldNotBeOpened")
    }catch(error:Exception){
     JSONObject().put("ok",false).put("stage","prodKeysValidation")
      .put("error",error.message?:error.javaClass.simpleName)
    }
    runOnUiThread{
     if(isFinishing||isDestroyed||!packageSelectionGeneration.isCurrent(selectionGeneration))return@runOnUiThread
     if(!validation.optBoolean("ok")){
      skipSavedKeysForUnifiedRun=true
      headerKeysSelectionStatus.text="prod.keys selection rejected by Rust · "+
       validation.optString("detail",validation.optString("error","invalidProdKeys"))+
       ". No key bytes were retained and the previous saved selection was not overwritten."
      if(collectingUnifiedTestInputs){
       unifiedInputStatus.text="prod.keys rejected by Rust · "+validation.optString("error","invalidProdKeys")+
        ". Key-dependent checks will be skipped for this run."
       launchUnifiedElfPicker()
      }
      return@runOnUiThread
     }
     val hasReadGrant=(grantedFlags and Intent.FLAG_GRANT_READ_URI_PERMISSION)!=0
     var persistentGrant=false
     try{
      if(hasReadGrant){
       contentResolver.takePersistableUriPermission(uri,Intent.FLAG_GRANT_READ_URI_PERMISSION)
       persistentGrant=true
      }
     }catch(error:SecurityException){
      headerKeysSelectionStatus.text="prod.keys selected for this Activity session only; persistent permission was refused. "+(error.message?: "")
     }
     contentVerificationCancelFlag?.set(true)
     selectedHeaderKeysUri=uri
     skipSavedKeysForUnifiedRun=false
     headerKeysRestorePermissionLost=false
     val prefs=getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE)
     if(persistentGrant)prefs.edit().putString(HEADER_KEY_URI_KEY,uri.toString()).apply()
     else prefs.edit().remove(HEADER_KEY_URI_KEY).apply()
     headerKeysSelectionStatus.text=if(persistentGrant)
      "prod.keys validated by Rust; only header_key is used in memory. Key bytes are not saved."
     else
      "prod.keys validated by Rust for this Activity session only; reselect after restart."
     if(collectingUnifiedTestInputs){
      unifiedInputStatus.text="prod.keys validated. Choose an optional homebrew ARM64 ELF next; cancel to skip it."
      launchUnifiedElfPicker()
     }
    }
   }
   return
  }
  if(requestCode==9060&&collectingUnifiedTestInputs&&resultCode!=RESULT_OK){
   finishUnifiedInputSelection()
   return
  }
  if(requestCode==9060&&resultCode==RESULT_OK&&data?.data!=null){
   val uri=data.data!!
   if(collectingUnifiedTestInputs){
    unifiedInputStatus.text="Reading optional ARM64 ELF test input…"
    thread(name="Peanuts-Unified-ELF-Input"){
     try{
      val bytes=contentResolver.openInputStream(uri)?.use{stream->
       val output=ByteArrayOutputStream()
       val buffer=ByteArray(64*1024)
       var total=0
       while(true){
        val count=stream.read(buffer)
        if(count<0)break
        total+=count
        if(total>32*1024*1024)throw IllegalArgumentException("ELF file exceeds 32 MiB limit")
        output.write(buffer,0,count)
       }
       output.toByteArray()
      }?:throw IllegalArgumentException("Could not open selected ELF document")
      lastSelectedElfBytes=bytes
      runOnUiThread{finishUnifiedInputSelection()}
     }catch(error:Throwable){
      runOnUiThread{
       lastSelectedElfBytes=null
       finishUnifiedInputSelection()
       unifiedInputStatus.text=unifiedInputStatus.text.toString()+" ELF read failed: "+(error.message?:error.javaClass.simpleName)
      }
     }
    }
    return
   }
   externalElfStatus.text="Reading selected ELF document…"
   thread(name="Peanuts-External-ELF"){
    try{
     val bytes=contentResolver.openInputStream(uri)?.use{stream->
      val output=ByteArrayOutputStream()
      val buffer=ByteArray(64*1024)
      var total=0
      while(true){
       val count=stream.read(buffer)
       if(count<0)break
       total+=count
       if(total>32*1024*1024)throw IllegalArgumentException("ELF file exceeds 32 MiB limit")
       output.write(buffer,0,count)
      }
      output.toByteArray()
     }?:throw IllegalArgumentException("Could not open selected document")
     lastSelectedElfBytes=bytes
     runOnUiThread{externalElfStatus.text="Validating and executing "+bytes.size+" bytes…"}
     val report=JSONObject(NativeVulkanProbe.runGuestElf(bytes))
     runOnUiThread{
      externalElfStatus.text=if(report.optBoolean("ok"))
       "PASS · external ELF executed · "+report.optInt("segmentCount")+" PT_LOAD segments · entry 0x"+report.optLong("entryPoint").toString(16)+" · X0="+report.optLong("guestResultX0")+" · PC=0x"+report.optLong("guestPc").toString(16)+" · mapped "+report.optLong("mappedImageBytes")+" bytes"
      else "FAILED · "+report.optString("stage")+" · "+report.optString("detail")
     }
    }catch(error:Exception){
     runOnUiThread{externalElfStatus.text="ELF test failed · "+(error.message?: "unknown error")}
    }
   }
  }
  if(requestCode==9046&&resultCode==RESULT_OK&&data?.data!=null){
   try{contentResolver.openOutputStream(data.data!!)?.use{it.write(latestRetirementJson.toByteArray(Charsets.UTF_8))}
    presentationStatus.text="Presentation timing retirement JSON saved. Upload that file here for analysis."
   }catch(_:Exception){presentationStatus.text="Could not save retirement test JSON. Try again."}
  }
  
  if(requestCode==9047&&resultCode==RESULT_OK&&data?.data!=null){
   try{
    contentResolver.openOutputStream(data.data!!)?.use{
     it.write(latestInFlightSurfaceDestroyJson.toByteArray(Charsets.UTF_8))
    }
    presentationStatus.text="Phase 0.93E in-flight SurfaceView destruction JSON saved. Upload it here for analysis."
   }catch(_:Exception){
    presentationStatus.text="Could not save Phase 0.93E JSON. Try again."
   }
  }
if(requestCode==9048&&resultCode==RESULT_OK&&data?.data!=null){
  try{
   contentResolver.openOutputStream(data.data!!)?.use{
    it.write(latestActivityLifecycleJson.toByteArray(Charsets.UTF_8))
   }
   presentationStatus.text="Activity background/foreground lifecycle JSON saved. Upload that file here for analysis."
  }catch(_:Exception){
   presentationStatus.text="Could not save Activity lifecycle JSON. Try again."
  }
 }
 if(requestCode==9049&&resultCode==RESULT_OK&&data?.data!=null){
   try{
    contentResolver.openOutputStream(data.data!!)?.use{
     it.write(latestActivityDestructionNegativeJson.toByteArray(Charsets.UTF_8))
    }
    presentationStatus.text="Phase 0.93G Activity-destruction negative-control JSON saved. Upload that file here for analysis."
   }catch(_:Exception){
    presentationStatus.text="Could not save Phase 0.93G JSON. Try again."
   }
  }
 if(requestCode==9050&&resultCode==RESULT_OK&&data?.data!=null){
  try{
   contentResolver.openOutputStream(data.data!!)?.use{it.write(latestPhase093hJson.toByteArray(Charsets.UTF_8))}
   phase093hStatus.text="Phase 0.93H JSON saved. Upload that file here for analysis."
  }catch(_:Exception){phase093hStatus.text="Could not save Phase 0.93H JSON. Try again."}
 }
 if(requestCode==9051&&resultCode==RESULT_OK&&data?.data!=null){
  try{
   contentResolver.openOutputStream(data.data!!)?.use{it.write(latestPhase091lJson.toByteArray(Charsets.UTF_8))}
   phase091lStatus?.text="Phase 0.91L JSON saved. Upload that file here for analysis."
  }catch(_:Exception){
   phase091lStatus?.text="Could not save Phase 0.91L JSON. Try again."
  }
 }
 if(requestCode==9052&&resultCode==RESULT_OK&&data?.data!=null){
  try{
   contentResolver.openOutputStream(data.data!!)?.use{it.write(latestPhase091mJson.toByteArray(Charsets.UTF_8))}
   phase091mStatus?.text="Phase 0.91M JSON saved. Upload that file here for analysis."
  }catch(_:Exception){
   phase091mStatus?.text="Could not save Phase 0.91M JSON. Try again."
  }
 }
 if(requestCode==9045&&resultCode==RESULT_OK&&data?.data!=null){
   try{contentResolver.openOutputStream(data.data!!)?.use{it.write(latestBenchmarkJson.toByteArray(Charsets.UTF_8))}
    presentationStatus.text="Benchmark JSON saved. Upload that file here for analysis."
   }catch(_:Exception){presentationStatus.text="Could not save benchmark JSON. Try again."}
  }
 }
 private fun createPresentationSurfaceView():SurfaceView{
  return SurfaceView(this).apply{
   holder.addCallback(this@MainActivity)
   setZOrderOnTop(false)
   setOnTouchListener{view,event->forwardTitleTouchEvent(view as SurfaceView,event)}
   surfaceView=this
  }
 }
 private fun startSurfaceViewLifecycleStress(button:Button,status:TextView){
  if(presentationRunning){status.text="Another Vulkan test is already running.";return}
  val initialSurface=activeSurface
  if(initialSurface==null||!initialSurface.isValid||surfaceWidth<=0||surfaceHeight<=0||surfaceView==null){
   status.text="Surface not ready. Wait for the SurfaceView to appear, then retry."
   return
  }
  presentationRunning=true
  surfaceLifecycleStressRunning=true
  automationRunning=false
  automationCancelRequested=false
  maxThermalStatus=currentThermalStatus()
  button.isEnabled=false
  status.text="Running 3 real SurfaceView destroy/reattach cycles · each old Vulkan session must finish before its view is removed…"
  presentationStatus.text="Phase 0.91I SurfaceView lifecycle stress running."
  monitor.post(monitorTask)
  thread(name="Peanuts-SurfaceView-Lifecycle-Stress"){
   val requestedCycles=3
   var cyclesCompleted=0
   var destroyedCallbacks=0
   var recreatedCallbacks=0
   var rendererSessions=0
   var totalPresentRequests=0L
   var failureStage=""
   var failureDetail=""
   var success=false
   try{
    for(cycle in 1..requestedCycles){
     if(automationCancelRequested){failureStage="cancelledBeforeCycle";break}
     val oldView=surfaceView
     if(oldView==null){failureStage="missingSurfaceViewBeforeCycle";break}
     val oldSurface=activeSurface
     if(oldSurface==null){failureStage="missingSurfaceBeforeCycle";break}
     val oldWidth=surfaceWidth
     val oldHeight=surfaceHeight
     if(!oldSurface.isValid||oldWidth<=0||oldHeight<=0){failureStage="invalidOldSurfaceBeforeCycle";break}

     // renderSurface returns only after device idle, Vulkan teardown and ANativeWindow_release.
     val renderReport=try{
      JSONObject(NativeVulkanProbe.present(oldSurface,oldWidth,oldHeight,2,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))
     }catch(error:Throwable){
      JSONObject().put("ok",false).put("stage","renderBeforeDestroyException").put("detail",error.message?:error.javaClass.simpleName)
     }
     if(!renderReport.optBoolean("ok")){
      failureStage="renderBeforeDestroyCycle"+cycle+":"+renderReport.optString("stage","unknown")
      failureDetail=renderReport.toString()
      break
     }
     rendererSessions++
     totalPresentRequests+=renderReport.optLong("presentRequestsSubmitted")
     if(automationCancelRequested){failureStage="cancelledAfterRenderBeforeDestroy";break}

     // Observe surfaceDestroyed from this exact holder; never synthesize the callback.
     val oldHolder=oldView.holder
     val destroyedLatch=CountDownLatch(1)
     expectedSurfaceDestroyedHolder=oldHolder
     expectedSurfaceDestroyedLatch=destroyedLatch
     val removePosted=CountDownLatch(1)
     runOnUiThread{
      try{
       if(oldView.parent===surfaceContainer)surfaceContainer.removeView(oldView)
       else failureDetail="old SurfaceView was not attached to the expected container"
      }finally{removePosted.countDown()}
     }
     if(!removePosted.await(5,TimeUnit.SECONDS)){
      failureStage="removeSurfaceViewPostTimeoutCycle"+cycle
      break
     }
     if(!destroyedLatch.await(8,TimeUnit.SECONDS)){
      failureStage="surfaceDestroyedCallbackTimeoutCycle"+cycle
      break
     }
     expectedSurfaceDestroyedHolder=null
     expectedSurfaceDestroyedLatch=null
     destroyedCallbacks++
     if(automationCancelRequested){failureStage="cancelledAfterSurfaceDestroyed";break}

     // Attach a distinct SurfaceView and wait for its actual sized surface callback.
     val createdLatch=CountDownLatch(1)
     val newHolderRef=java.util.concurrent.atomic.AtomicReference<SurfaceHolder?>()
     val addPosted=CountDownLatch(1)
     runOnUiThread{
      try{
       val newView=createPresentationSurfaceView()
       newHolderRef.set(newView.holder)
       expectedSurfaceCreatedHolder=newView.holder
       expectedSurfaceCreatedLatch=createdLatch
       surfaceContainer.addView(newView,FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT,FrameLayout.LayoutParams.MATCH_PARENT))
      }finally{addPosted.countDown()}
     }
     if(!addPosted.await(5,TimeUnit.SECONDS)){
      failureStage="attachSurfaceViewPostTimeoutCycle"+cycle
      break
     }
     val newHolder=newHolderRef.get()
     if(newHolder==null){failureStage="newSurfaceHolderMissingCycle"+cycle;break}
     if(newHolder===oldHolder){failureStage="surfaceHolderReusedCycle"+cycle;break}
     if(!createdLatch.await(8,TimeUnit.SECONDS)){
      failureStage="surfaceCreatedOrChangedCallbackTimeoutCycle"+cycle
      break
     }
     expectedSurfaceCreatedHolder=null
     expectedSurfaceCreatedLatch=null
     val newSurface=activeSurface
     if(surfaceView?.holder!==newHolder||newSurface==null||!newSurface.isValid||surfaceWidth<=0||surfaceHeight<=0){
      failureStage="replacementSurfaceInvalidCycle"+cycle
      break
     }
     recreatedCallbacks++
     cyclesCompleted++
     runOnUiThread{status.text="Cycle "+cyclesCompleted+"/3 complete · old SurfaceView destroyed · replacement surface ready · renderer sessions "+rendererSessions}
     if(automationCancelRequested){failureStage="cancelledAfterSurfaceRecreated";break}
    }
    if(failureStage.isEmpty()&&cyclesCompleted==requestedCycles){
     // Exercise the final replacement too; each of the four native-window generations gets a real Vulkan session.
     val finalSurface=activeSurface
     if(finalSurface==null||!finalSurface.isValid||surfaceWidth<=0||surfaceHeight<=0){
      failureStage="finalReplacementSurfaceInvalid"
     }else{
      val finalReport=try{
       JSONObject(NativeVulkanProbe.present(finalSurface,surfaceWidth,surfaceHeight,2,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))
      }catch(error:Throwable){
       JSONObject().put("ok",false).put("stage","finalRenderException").put("detail",error.message?:error.javaClass.simpleName)
      }
      if(finalReport.optBoolean("ok")){
       rendererSessions++
       totalPresentRequests+=finalReport.optLong("presentRequestsSubmitted")
       success=true
      }else{
       failureStage="finalReplacementRender:"+finalReport.optString("stage","unknown")
       failureDetail=finalReport.toString()
      }
     }
    }
    if(success&&(cyclesCompleted!=requestedCycles||destroyedCallbacks!=requestedCycles||
       recreatedCallbacks!=requestedCycles||rendererSessions!=requestedCycles+1||totalPresentRequests<=0L)){
     success=false
     failureStage="lifecycleAcceptanceCounters"
     failureDetail="cycles="+cyclesCompleted+", destroyed="+destroyedCallbacks+
      ", replacements="+recreatedCallbacks+", rendererSessions="+rendererSessions+
      ", presentRequests="+totalPresentRequests
    }
   }catch(error:Throwable){
    if(failureStage.isEmpty())failureStage=if(automationCancelRequested)"cancelled" else "surfaceViewLifecycleException"
    if(failureDetail.isEmpty())failureDetail=error.message?:error.javaClass.simpleName
   }finally{
    expectedSurfaceCreatedHolder=null
    expectedSurfaceCreatedLatch=null
    expectedSurfaceDestroyedHolder=null
    expectedSurfaceDestroyedLatch=null
    runOnUiThread{
     // Keep the diagnostic screen usable if cancellation or a callback timeout occurred mid-detach.
     if(!success&&!isFinishing&&surfaceContainer.childCount==0){
      val recoveryView=createPresentationSurfaceView()
      surfaceContainer.addView(recoveryView,FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT,FrameLayout.LayoutParams.MATCH_PARENT))
     }
     presentationRunning=false
     surfaceLifecycleStressRunning=false
     automationRunning=false
     monitor.removeCallbacks(monitorTask)
     button.isEnabled=true
     if(success){
      status.text="PASS · "+cyclesCompleted+"/3 real SurfaceView destroy/recreate cycles · "+destroyedCallbacks+" destroyed callbacks · "+recreatedCallbacks+" replacement surfaces · "+rendererSessions+" completed Vulkan sessions · "+totalPresentRequests+" present requests"
      presentationStatus.text="Phase 0.91I PASS · old native sessions shut down before each SurfaceView removal."
      liveStats.text="SurfaceView replacements: "+recreatedCallbacks+" · surfaceDestroyed callbacks: "+destroyedCallbacks+" · renderer sessions: "+rendererSessions+" · completed cycles: "+cyclesCompleted+"/3 · thermal max: "+maxThermalStatus
     }else{
      status.text="FAILED · "+(if(failureStage.isEmpty())"lifecycleAssertions" else failureStage)+" · cycles "+cyclesCompleted+"/3 · destroyed "+destroyedCallbacks+" · replacements "+recreatedCallbacks+" · renderer sessions "+rendererSessions+" · "+failureDetail
      presentationStatus.text="Phase 0.91I failed · "+(if(failureStage.isEmpty())"lifecycleAssertions" else failureStage)
      liveStats.text="Partial SurfaceView lifecycle report · "+cyclesCompleted+"/3 cycles · "+destroyedCallbacks+" destroyed callbacks · "+recreatedCallbacks+" replacement surfaces · renderer sessions "+rendererSessions
     }
    }
   }
  }
 }
 
 private fun startInFlightSurfaceDestroyStress(button:Button,status:TextView){
  if(presentationRunning){
   status.text="Another Vulkan test is already running."
   return
  }
  val initialSurface=activeSurface
  if(initialSurface==null||!initialSurface.isValid||surfaceWidth<=0||surfaceHeight<=0||surfaceView==null){
   status.text="Surface not ready. Wait for the app surface, then retry."
   return
  }
  presentationRunning=true
  surfaceLifecycleStressRunning=true
  phase093eActive=true
  phase093eRendererActive=false
  phase093eStopRequestedBySurfaceDestroyed=false
  automationRunning=false
  automationCancelRequested=false
  maxThermalStatus=currentThermalStatus()
  button.isEnabled=false
  saveInFlightSurfaceDestroyButton.isEnabled=false
  status.text="Phase 0.93E · 3 cycles · waiting for real FIFO presents before each SurfaceView destruction…"
  presentationStatus.text="Phase 0.93E running · active native renderer / SurfaceView teardown."
  monitor.post(monitorTask)
  thread(name="Peanuts-InFlight-SurfaceView-Destroy"){
   val requestedCycles=3
   var cyclesCompleted=0
   var destroyedCallbacks=0
   var replacementCallbacks=0
   var rendererStopSignals=0
   var rendererSessions=0
   var totalPresentRequests=0L
   var cleanupFailuresDelta=0L
   var finalRecoveryPassed=false
   var finalNativeClean=false
   var failureStage=""
   var failureDetail=""
   var success=false
   val events=JSONArray()
   var finalRecoveryReport:JSONObject?=null
   var activeRenderThread:Thread?=null
   var activeRenderFinished:CountDownLatch?=null

   fun nativeSessionIsClean(before:JSONObject,after:JSONObject):Boolean{
    return !after.optBoolean("running")&&
     after.optLong("activeVulkanInstances")==0L&&
     after.optLong("activeVulkanDevices")==0L&&
     after.optLong("activeNativeWindows")==0L&&
     after.optLong("vulkanInstancesCreatedTotal")-before.optLong("vulkanInstancesCreatedTotal")==1L&&
     after.optLong("vulkanInstancesDestroyedTotal")-before.optLong("vulkanInstancesDestroyedTotal")==1L&&
     after.optLong("vulkanDevicesCreatedTotal")-before.optLong("vulkanDevicesCreatedTotal")==1L&&
     after.optLong("vulkanDevicesDestroyedTotal")-before.optLong("vulkanDevicesDestroyedTotal")==1L&&
     after.optLong("nativeWindowsAcquiredTotal")-before.optLong("nativeWindowsAcquiredTotal")==1L&&
     after.optLong("nativeWindowsReleasedTotal")-before.optLong("nativeWindowsReleasedTotal")==1L&&
     after.optLong("surfaceCleanupFailures")-before.optLong("surfaceCleanupFailures")==0L
   }

   try{
    val initialNativeStats=JSONObject(NativeVulkanProbe.surfaceStats())
    if(initialNativeStats.optBoolean("running")||
       initialNativeStats.optLong("activeVulkanInstances")!=0L||
       initialNativeStats.optLong("activeVulkanDevices")!=0L||
       initialNativeStats.optLong("activeNativeWindows")!=0L){
     failureStage="nativeRendererNotIdleBeforeTest"
     failureDetail=initialNativeStats.toString()
    }

    for(cycle in 1..requestedCycles){
     if(failureStage.isNotEmpty())break
     if(automationCancelRequested){failureStage="cancelledBeforeCycle"+cycle;break}
     val oldView=surfaceView
     val oldSurface=activeSurface
     val oldWidth=surfaceWidth
     val oldHeight=surfaceHeight
     if(oldView==null||oldSurface==null||!oldSurface.isValid||oldWidth<=0||oldHeight<=0){
      failureStage="oldSurfaceUnavailableCycle"+cycle
      break
     }
     val oldHolder=oldView.holder
     val nativeBaseline=JSONObject(NativeVulkanProbe.surfaceStats())
     if(nativeBaseline.optBoolean("running")){
      failureStage="rendererAlreadyRunningBeforeCycle"+cycle
      failureDetail=nativeBaseline.toString()
      break
     }

     val renderFinished=CountDownLatch(1)
     var renderReport:JSONObject?=null
     phase093eStopRequestedBySurfaceDestroyed=false
     // Remove the view only after observing real presentation requests, but
     // mark the session active before its JNI worker can race a surface callback.
     phase093eRendererActive=true
     activeRenderFinished=renderFinished
     activeRenderThread=thread(name="Peanuts-Phase093E-Renderer-"+cycle){
      try{
       renderReport=JSONObject(NativeVulkanProbe.present(
        oldSurface,oldWidth,oldHeight,15,0,0,selectedRefreshRateHz))
      }catch(error:Throwable){
       renderReport=JSONObject().put("ok",false).put("stage","inFlightRendererException")
        .put("detail",error.message?:error.javaClass.simpleName)
      }finally{
       phase093eRendererActive=false
       renderFinished.countDown()
      }
     }

     var activePresentsObserved=0L
     val startDeadline=System.currentTimeMillis()+8000L
     while(System.currentTimeMillis()<startDeadline&&!automationCancelRequested){
      val live=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
       JSONObject().put("running",false).put("detail",error.message?:error.javaClass.simpleName)
      }
      activePresentsObserved=live.optLong("presentRequestsSubmitted")
      if(live.optBoolean("running")&&activePresentsObserved>=2L)break
      if(renderFinished.count==0L)break
      Thread.sleep(25L)
     }
     if(automationCancelRequested){
      NativeVulkanProbe.stopSurface()
      renderFinished.await(20,TimeUnit.SECONDS)
      failureStage="cancelledWhileRendererStartingCycle"+cycle
      failureDetail=renderReport?.toString()?:""
      break
     }
     val rendererActuallyActive=try{
      val live=JSONObject(NativeVulkanProbe.surfaceStats())
      live.optBoolean("running")&&live.optLong("presentRequestsSubmitted")>=2L
     }catch(_:Throwable){false}
     if(!rendererActuallyActive){
      NativeVulkanProbe.stopSurface()
      renderFinished.await(20,TimeUnit.SECONDS)
      failureStage="rendererDidNotReachTwoPresentsCycle"+cycle
      failureDetail=renderReport?.toString()?:""
      break
     }

     // This actual SurfaceHolder callback must request native shutdown while
     // the render thread still owns the ANativeWindow reference.
     val destroyedLatch=CountDownLatch(1)
     expectedSurfaceDestroyedHolder=oldHolder
     expectedSurfaceDestroyedLatch=destroyedLatch
     val removePosted=CountDownLatch(1)
     runOnUiThread{
      try{
       if(oldView.parent===surfaceContainer)surfaceContainer.removeView(oldView)
       else failureDetail="old SurfaceView was not attached to the expected container"
      }finally{
       removePosted.countDown()
      }
     }
     if(!removePosted.await(5,TimeUnit.SECONDS)){
      NativeVulkanProbe.stopSurface()
      renderFinished.await(20,TimeUnit.SECONDS)
      expectedSurfaceDestroyedHolder=null
      expectedSurfaceDestroyedLatch=null
      failureStage="removeSurfaceViewPostTimeoutCycle"+cycle
      break
     }
     val destroyedObserved=destroyedLatch.await(8,TimeUnit.SECONDS)
     expectedSurfaceDestroyedHolder=null
     expectedSurfaceDestroyedLatch=null
     if(!destroyedObserved){
      NativeVulkanProbe.stopSurface()
      renderFinished.await(20,TimeUnit.SECONDS)
      failureStage="surfaceDestroyedCallbackTimeoutCycle"+cycle
      break
     }
     destroyedCallbacks++
     val stoppedByCallback=phase093eStopRequestedBySurfaceDestroyed
     if(stoppedByCallback)rendererStopSignals++

     if(!renderFinished.await(20,TimeUnit.SECONDS)){
      NativeVulkanProbe.stopSurface()
      if(!renderFinished.await(10,TimeUnit.SECONDS)){
       failureStage="rendererDidNotReturnAfterSurfaceDestroyedCycle"+cycle
       failureDetail=NativeVulkanProbe.surfaceStats()
       break
      }
     }
     activeRenderThread?.join(1000L)
     rendererSessions++
     val completedRender=renderReport
     val presents=completedRender?.optLong("presentRequestsSubmitted")?:0L
     totalPresentRequests+=presents
     val postStats=JSONObject(NativeVulkanProbe.surfaceStats())
     val nativeClean=nativeSessionIsClean(nativeBaseline,postStats)
     cleanupFailuresDelta+=postStats.optLong("surfaceCleanupFailures")-
      nativeBaseline.optLong("surfaceCleanupFailures")

     val event=JSONObject()
      .put("cycle",cycle)
      .put("rendererActiveBeforeRemoval",true)
      .put("presentRequestsObservedBeforeRemoval",activePresentsObserved)
      .put("surfaceDestroyedCallbackObserved",destroyedObserved)
      .put("stopRequestedBySurfaceDestroyedCallback",stoppedByCallback)
      .put("rendererReturnedOk",completedRender?.optBoolean("ok")?:false)
      .put("rendererReportedStopped",completedRender?.optBoolean("stopped")?:false)
      .put("presentRequestsSubmitted",presents)
      .put("nativeSessionCleanAfterReturn",nativeClean)
      .put("nativeStatsAfterReturn",postStats)
     events.put(event)

     if(!stoppedByCallback){
      failureStage="surfaceDestroyedDidNotRequestNativeStopCycle"+cycle
      break
     }
     if(completedRender==null||!completedRender.optBoolean("ok")||
        !completedRender.optBoolean("stopped")||presents<2L){
      failureStage="rendererDidNotStopCleanlyAfterSurfaceDestroyedCycle"+cycle
      failureDetail=completedRender?.toString()?:"missing native render report"
      break
     }
     if(!nativeClean){
      failureStage="nativeHandlesNotBalancedAfterSurfaceDestroyedCycle"+cycle
      failureDetail=postStats.toString()
      break
     }
     if(automationCancelRequested){
      failureStage="cancelledAfterRendererStoppedCycle"+cycle
      break
     }

     // Attach a new view only after the old native renderer has returned and
     // released its Vulkan device and ANativeWindow reference.
     val createdLatch=CountDownLatch(1)
     val addPosted=CountDownLatch(1)
     var newHolder:SurfaceHolder?=null
     runOnUiThread{
      try{
       val newView=createPresentationSurfaceView()
       newHolder=newView.holder
       expectedSurfaceCreatedHolder=newView.holder
       expectedSurfaceCreatedLatch=createdLatch
       surfaceContainer.addView(
        newView,
        FrameLayout.LayoutParams(
         FrameLayout.LayoutParams.MATCH_PARENT,
         FrameLayout.LayoutParams.MATCH_PARENT))
      }finally{
       addPosted.countDown()
      }
     }
     if(!addPosted.await(5,TimeUnit.SECONDS)){
      expectedSurfaceCreatedHolder=null
      expectedSurfaceCreatedLatch=null
      failureStage="attachReplacementPostTimeoutCycle"+cycle
      break
     }
     val replacementHolder=newHolder
     if(replacementHolder==null||replacementHolder===oldHolder){
      expectedSurfaceCreatedHolder=null
      expectedSurfaceCreatedLatch=null
      failureStage="replacementHolderInvalidCycle"+cycle
      break
     }
     if(!createdLatch.await(8,TimeUnit.SECONDS)){
      expectedSurfaceCreatedHolder=null
      expectedSurfaceCreatedLatch=null
      failureStage="replacementSurfaceCallbackTimeoutCycle"+cycle
      break
     }
     expectedSurfaceCreatedHolder=null
     expectedSurfaceCreatedLatch=null
     val replacementSurface=activeSurface
     if(surfaceView?.holder!==replacementHolder||replacementSurface==null||
        !replacementSurface.isValid||surfaceWidth<=0||surfaceHeight<=0){
      failureStage="replacementSurfaceInvalidCycle"+cycle
      break
     }
     replacementCallbacks++
     cyclesCompleted++
     runOnUiThread{
      status.text="Cycle "+cyclesCompleted+"/3 · renderer stopped from surfaceDestroyed · replacement SurfaceView ready."
     }
    }

    if(failureStage.isEmpty()&&cyclesCompleted==requestedCycles&&!automationCancelRequested){
     val finalSurface=activeSurface
     val finalWidth=surfaceWidth
     val finalHeight=surfaceHeight
     if(finalSurface==null||!finalSurface.isValid||finalWidth<=0||finalHeight<=0){
      failureStage="finalReplacementSurfaceInvalid"
     }else{
      val baseline=JSONObject(NativeVulkanProbe.surfaceStats())
      phase093eRendererActive=true
      val finalReport=try{
       JSONObject(NativeVulkanProbe.present(
        finalSurface,finalWidth,finalHeight,2,0,0,selectedRefreshRateHz))
      }catch(error:Throwable){
       JSONObject().put("ok",false).put("stage","finalRecoveryRenderException")
        .put("detail",error.message?:error.javaClass.simpleName)
      }finally{
       phase093eRendererActive=false
      }
      finalRecoveryReport=finalReport
      rendererSessions++
      totalPresentRequests+=finalReport.optLong("presentRequestsSubmitted")
      val finalStats=JSONObject(NativeVulkanProbe.surfaceStats())
      finalNativeClean=nativeSessionIsClean(baseline,finalStats)
      cleanupFailuresDelta+=finalStats.optLong("surfaceCleanupFailures")-
       baseline.optLong("surfaceCleanupFailures")
      finalRecoveryPassed=finalReport.optBoolean("ok")&&
       !finalReport.optBoolean("stopped")&&finalNativeClean
      if(!finalRecoveryPassed){
       failureStage="finalReplacementRendererRecoveryFailed"
       failureDetail=finalReport.toString()+" · "+finalStats.toString()
      }
     }
    }else if(failureStage.isEmpty()){
     failureStage="incompleteInFlightSurfaceDestroyCycles"
    }
    success=failureStage.isEmpty()&&cyclesCompleted==requestedCycles&&
     destroyedCallbacks==requestedCycles&&replacementCallbacks==requestedCycles&&
     rendererStopSignals==requestedCycles&&rendererSessions==requestedCycles+1&&
     totalPresentRequests>0L&&cleanupFailuresDelta==0L&&finalRecoveryPassed&&
     finalNativeClean&&!automationCancelRequested
    if(!success&&failureStage.isEmpty())failureStage="inFlightSurfaceDestroyAcceptanceCounters"
   }catch(error:Throwable){
    if(failureStage.isEmpty())failureStage=if(automationCancelRequested)"cancelled" else "inFlightSurfaceDestroyException"
    if(failureDetail.isEmpty())failureDetail=error.message?:error.javaClass.simpleName
   }finally{
    expectedSurfaceCreatedHolder=null
    expectedSurfaceCreatedLatch=null
    expectedSurfaceDestroyedHolder=null
    expectedSurfaceDestroyedLatch=null
    if(activeRenderThread?.isAlive==true){
     NativeVulkanProbe.stopSurface()
     activeRenderFinished?.await(30,TimeUnit.SECONDS)
     activeRenderThread?.join(1000L)
    }
    val finalNativeStats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
     JSONObject().put("statsReadFailed",true).put("detail",error.message?:error.javaClass.simpleName)
    }
    val rendererStillActive=finalNativeStats.optBoolean("running")||
     finalNativeStats.optLong("activeVulkanInstances")!=0L||
     finalNativeStats.optLong("activeVulkanDevices")!=0L||
     finalNativeStats.optLong("activeNativeWindows")!=0L
    val report=JSONObject()
     .put("schema","peanuts-atmosphere-inflight-surfaceview-destruction-v1")
     .put("testPhase","0.93E")
     .put("appVersion",BuildConfig.VERSION_NAME)
     .put("appVersionCode",BuildConfig.VERSION_CODE)
     .put("deviceManufacturer",android.os.Build.MANUFACTURER)
     .put("deviceModel",android.os.Build.MODEL)
     .put("device",android.os.Build.DEVICE)
     .put("androidRelease",android.os.Build.VERSION.RELEASE)
     .put("apiLevel",android.os.Build.VERSION.SDK_INT)
     .put("requestedPresentMode","FIFO")
     .put("refreshRateTargetPolicy","SYSTEM_CURRENT_NO_RUNTIME_TARGET_SWITCH")
     .put("cyclesRequested",requestedCycles)
     .put("cyclesCompleted",cyclesCompleted)
     .put("surfaceDestroyedCallbacks",destroyedCallbacks)
     .put("replacementSurfaceCallbacks",replacementCallbacks)
     .put("rendererStopSignalsFromSurfaceDestroyed",rendererStopSignals)
     .put("rendererSessionsCompleted",rendererSessions)
     .put("totalPresentRequests",totalPresentRequests)
     .put("cleanupFailuresDelta",cleanupFailuresDelta)
     .put("finalReplacementRenderPassed",finalRecoveryPassed)
     .put("finalNativeSessionClean",finalNativeClean)
     .put("rendererStillActiveAtReport",rendererStillActive)
     .put("failureStage",failureStage)
     .put("failureDetail",failureDetail)
     .put("events",events)
     .put("finalRecoveryReport",finalRecoveryReport)
     .put("finalNativeStats",finalNativeStats)
     .put("testPassed",success&&!rendererStillActive)
     .put("finishedAtEpochMs",System.currentTimeMillis())
    latestInFlightSurfaceDestroyJson=report.toString(2)
    runOnUiThread{
     if(surfaceContainer.childCount==0&&!isFinishing){
      val recoveryView=createPresentationSurfaceView()
      surfaceContainer.addView(
       recoveryView,
       FrameLayout.LayoutParams(
        FrameLayout.LayoutParams.MATCH_PARENT,
        FrameLayout.LayoutParams.MATCH_PARENT))
     }
     phase093eActive=rendererStillActive
     phase093eRendererActive=rendererStillActive
     presentationRunning=rendererStillActive
     surfaceLifecycleStressRunning=rendererStillActive
     automationRunning=false
     monitor.removeCallbacks(monitorTask)
     button.isEnabled=!rendererStillActive
     saveInFlightSurfaceDestroyButton.isEnabled=true
     if(success&&!rendererStillActive){
      status.text="PASS · 3/3 in-flight SurfaceView destructions requested native stop · 3 replacements · final renderer recovery passed · zero active Vulkan handles"
      presentationStatus.text="Phase 0.93E PASS · surfaceDestroyed safely stopped active native rendering before replacement."
      liveStats.text="In-flight destroy stop signals: "+rendererStopSignals+"/3 · replacement surfaces: "+replacementCallbacks+"/3 · native sessions: "+rendererSessions+"/4 · present requests: "+totalPresentRequests+" · cleanup failures: "+cleanupFailuresDelta
     }else{
      status.text="FAILED · "+(if(failureStage.isEmpty())"rendererStillActive" else failureStage)+
       " · cycles "+cyclesCompleted+"/3 · stop signals "+rendererStopSignals+
       " · renderer sessions "+rendererSessions+"/4 · "+failureDetail
      presentationStatus.text="Phase 0.93E FAILED · inspect and save the in-flight SurfaceView destruction report."
      liveStats.text="Partial report · destroyed "+destroyedCallbacks+" · replacements "+replacementCallbacks+
       " · stop signals "+rendererStopSignals+" · renderer still active "+rendererStillActive+
       " · native cleanup failures "+cleanupFailuresDelta
     }
    }
   }
  }
 }
private fun phase093hPreferences()=getSharedPreferences(PHASE093H_PREFS,Context.MODE_PRIVATE)
 private fun startPhase093hActivityRecreationControl(button:Button){
  if(presentationRunning||phase091jRunning||phase091kActive||phase091lActive||phase091mActive||phase093gNegativeTestActive){
   phase093hStatus.text="Another lifecycle or Vulkan diagnostic is active. Finish it before Phase 0.93H."
   return
  }
  val prefs=phase093hPreferences()
  if(prefs.getString(PHASE093H_CHECKPOINT_KEY,null)!=null){
   phase093hStatus.text="A Phase 0.93H checkpoint is already pending. Complete or recover that run before starting another."
   return
  }
  val runId=UUID.randomUUID().toString()
  val checkpoint=JSONObject()
   .put("schema",1)
   .put("runId",runId)
   .put("stage","ACTIVITY_RECREATE_ARMED")
   .put("startedAtEpochMs",System.currentTimeMillis())
   .put("controlOldPid",android.os.Process.myPid())
   .put("controlOldProcessToken",PROCESS_INSTANCE_TOKEN)
   .put("controlOldActivityToken",phase093hActivityInstanceToken)
   .put("controlExpectedSameProcess",true)
   .put("controlExpectedNewActivity",true)
  if(!prefs.edit().remove(PHASE093H_REPORT_KEY).putString(PHASE093H_CHECKPOINT_KEY,checkpoint.toString()).commit()){
   phase093hStatus.text="FAILED · could not synchronously commit the Activity-recreation control checkpoint."
   return
  }
  button.isEnabled=false
  phase093hArmButton.isEnabled=false
  savePhase093hButton.isEnabled=false
  phase093hStatus.text="Checkpoint committed · recreating Activity to prove that an Activity instance change does not imply process death…"
  monitor.postDelayed({
   val current=prefs.getString(PHASE093H_CHECKPOINT_KEY,null)
   if(current.isNullOrBlank())return@postDelayed
   val state=try{JSONObject(current)}catch(_:Throwable){return@postDelayed}
   if(state.optString("stage")=="ACTIVITY_RECREATE_ARMED")recreate()
  },500L)
 }
 private fun restorePhase093hCheckpoint(){
  val prefs=phase093hPreferences()
  val savedReport=prefs.getString(PHASE093H_REPORT_KEY,"").orEmpty()
  if(savedReport.isNotBlank())applyPhase093hReport(savedReport)
  val raw=prefs.getString(PHASE093H_CHECKPOINT_KEY,null)?:return
  val state=try{JSONObject(raw)}catch(error:Throwable){
   completePhase093hReport(JSONObject()
    .put("schema","peanuts-atmosphere-process-death-lifecycle-audit-v1")
    .put("testPhase","0.93H")
    .put("testPassed",false)
    .put("failureStage","invalidPersistedCheckpoint")
    .put("detail",error.message?:error.javaClass.simpleName)
    .put("finishedAtEpochMs",System.currentTimeMillis()))
   return
  }
  if(state.optInt("schema")!=1||state.optString("runId").isBlank()){
   completePhase093hReport(JSONObject()
    .put("schema","peanuts-atmosphere-process-death-lifecycle-audit-v1")
    .put("testPhase","0.93H")
    .put("testPassed",false)
    .put("failureStage","checkpointSchemaOrRunIdInvalid")
    .put("finishedAtEpochMs",System.currentTimeMillis()))
   return
  }
  when(state.optString("stage")){
   "ACTIVITY_RECREATE_ARMED"->{
    val processUnchanged=state.optString("controlOldProcessToken")==PROCESS_INSTANCE_TOKEN
    val pidUnchanged=state.optInt("controlOldPid")==android.os.Process.myPid()
    val activityChanged=state.optString("controlOldActivityToken").isNotBlank()&&state.optString("controlOldActivityToken")!=phase093hActivityInstanceToken
    val passed=processUnchanged&&pidUnchanged&&activityChanged&&state.optBoolean("controlExpectedSameProcess")&&state.optBoolean("controlExpectedNewActivity")
    if(passed){
     val updated=JSONObject(state.toString())
      .put("stage","CONTROL_PASSED")
      .put("activityControlPassed",true)
      .put("activityControlObservedAtEpochMs",System.currentTimeMillis())
      .put("controlNewProcessToken",PROCESS_INSTANCE_TOKEN)
      .put("controlNewActivityToken",phase093hActivityInstanceToken)
      .put("controlNewPid",android.os.Process.myPid())
      .put("controlPidUnchanged",pidUnchanged)
     if(prefs.edit().putString(PHASE093H_CHECKPOINT_KEY,updated.toString()).commit()){
      phase093hStartButton.isEnabled=false
      phase093hArmButton.isEnabled=true
      phase093hStatus.text="CONTROL PASS · Activity instance changed while the process token stayed the same. Arm the separate process-death stage."
     }else{
      completePhase093hReport(JSONObject()
       .put("schema","peanuts-atmosphere-process-death-lifecycle-audit-v1")
       .put("testPhase","0.93H").put("testRunId",state.optString("runId"))
       .put("testPassed",false).put("failureStage","activityControlCheckpointCommitFailed")
       .put("processInstanceUnchanged",processUnchanged).put("activityInstanceChanged",activityChanged)
       .put("finishedAtEpochMs",System.currentTimeMillis()))
     }
    }else{
     completePhase093hReport(JSONObject()
      .put("schema","peanuts-atmosphere-process-death-lifecycle-audit-v1")
      .put("testPhase","0.93H").put("testRunId",state.optString("runId"))
      .put("testPassed",false).put("failureStage","processChangedDuringActivityRecreationControl")
      .put("processInstanceUnchanged",processUnchanged).put("activityInstanceChanged",activityChanged)
      .put("pidUnchanged",pidUnchanged).put("finishedAtEpochMs",System.currentTimeMillis()))
    }
   }
   "CONTROL_PASSED"->{
    val sameProcess=state.optString("controlOldProcessToken")==PROCESS_INSTANCE_TOKEN&&state.optString("controlNewProcessToken")==PROCESS_INSTANCE_TOKEN
    if(sameProcess&&state.optBoolean("activityControlPassed")){
     phase093hStartButton.isEnabled=false
     phase093hArmButton.isEnabled=true
     phase093hStatus.text="CONTROL PASS restored · same process is still active. Arm process death when ready."
    }else{
     completePhase093hReport(JSONObject()
      .put("schema","peanuts-atmosphere-process-death-lifecycle-audit-v1")
      .put("testPhase","0.93H").put("testRunId",state.optString("runId"))
      .put("testPassed",false).put("failureStage","unexpectedProcessDeathBeforeKillWasArmed")
      .put("processInstanceChanged",!sameProcess).put("finishedAtEpochMs",System.currentTimeMillis()))
    }
   }
   "PROCESS_DEATH_ARMED","PROCESS_DEATH_KILL_REQUESTED"->{
    val oldProcessToken=state.optString("processDeathOldProcessToken")
    val oldActivityToken=state.optString("processDeathOldActivityToken")
    val processChanged=oldProcessToken.isNotBlank()&&oldProcessToken!=PROCESS_INSTANCE_TOKEN
    val activityChanged=oldActivityToken.isNotBlank()&&oldActivityToken!=phase093hActivityInstanceToken
    val auditStillIncomplete=state.optString("auditStatus")=="AUDIT_IN_PROGRESS"&&!state.optBoolean("auditCompleted")&&!state.has("auditCompletedAtEpochMs")&&
     state.optBoolean("auditWorkerStartedBeforeKill")&&state.optBoolean("auditWorkerWaitingAtKill")&&
     state.optBoolean("auditWorkerWaitUnreleasedAtKill")&&!state.optBoolean("auditWorkerCompletionObservedAtKill")
    val killRequested=state.optString("stage")=="PROCESS_DEATH_KILL_REQUESTED"
    val controlPassed=state.optBoolean("activityControlPassed")&&state.optString("controlOldProcessToken").isNotBlank()&&state.optString("controlOldProcessToken")==state.optString("controlNewProcessToken")
    val durableCheckpointRecovered=state.optBoolean("killRequestCheckpointCommitted")&&killRequested
    val passed=controlPassed&&processChanged&&activityChanged&&auditStillIncomplete&&durableCheckpointRecovered&&state.optString("killMechanism")=="android.os.Process.killProcess"
    val failure=when{
     !controlPassed->"activityRecreationControlWasNotPassed"
     !killRequested->"processDiedBeforeKillRequestCheckpoint"
     !processChanged->"processInstanceTokenDidNotChange"
     !activityChanged->"activityInstanceTokenDidNotChange"
     !auditStillIncomplete->"auditWasNotPersistedAsIncomplete"
     !durableCheckpointRecovered->"killCheckpointWasNotDurablyRecovered"
     else->"unknown"
    }
    val report=JSONObject()
     .put("schema","peanuts-atmosphere-process-death-lifecycle-audit-v1")
     .put("testPhase","0.93H").put("testRunId",state.optString("runId"))
     .put("appVersion",BuildConfig.VERSION_NAME).put("appVersionCode",BuildConfig.VERSION_CODE)
     .put("deviceManufacturer",android.os.Build.MANUFACTURER).put("deviceModel",android.os.Build.MODEL)
     .put("androidRelease",android.os.Build.VERSION.RELEASE).put("apiLevel",android.os.Build.VERSION.SDK_INT)
     .put("testSemantics","PASS means the same-process Activity-recreation control passed, then a committed process-death kill request was followed by a fresh process that recovered an AUDIT_IN_PROGRESS checkpoint and rejected it as incomplete. This is not a Vulkan workload or low-memory-killer test.")
     .put("expectedAuditOutcome","INTERRUPTED_BY_PROCESS_DEATH_AND_REJECTED")
     .put("testPassed",passed).put("failureStage",if(passed)"expectedProcessDeathInterruptedAuditRejected" else failure)
     .put("sameProcessActivityRecreationControlPassed",controlPassed)
     .put("controlProcessInstanceUnchanged",state.optString("controlOldProcessToken")==state.optString("controlNewProcessToken"))
     .put("controlActivityInstanceChanged",state.optString("controlOldActivityToken")!=state.optString("controlNewActivityToken"))
     .put("controlPidUnchanged",state.optBoolean("controlPidUnchanged"))
     .put("processDeathKillRequestObserved",killRequested)
     .put("killRequestCheckpointCommitted",durableCheckpointRecovered)
     .put("killMechanism",state.optString("killMechanism"))
     .put("processInstanceChangedAfterRelaunch",processChanged)
     .put("activityInstanceChangedAfterRelaunch",activityChanged)
     .put("pidChangedAfterRelaunch",state.optInt("processDeathOldPid")!=android.os.Process.myPid())
     .put("previousProcessId",state.optInt("processDeathOldPid"))
     .put("currentProcessId",android.os.Process.myPid())
     .put("auditStatusBeforeTermination",state.optString("auditStatus"))
     .put("auditCompletedBeforeTermination",state.optBoolean("auditCompleted"))
     .put("auditCompletionTimestampPresentBeforeTermination",state.has("auditCompletedAtEpochMs"))
     .put("auditWorkerStartedBeforeTermination",state.optBoolean("auditWorkerStartedBeforeKill"))
     .put("auditWorkerActuallyWaitingAtTermination",state.optBoolean("auditWorkerWaitingAtKill"))
     .put("auditWorkerWaitUnreleasedAtTermination",state.optBoolean("auditWorkerWaitUnreleasedAtKill"))
     .put("auditWorkerCompletionObservedBeforeTermination",state.optBoolean("auditWorkerCompletionObservedAtKill"))
     .put("incompleteAuditRecovered",auditStillIncomplete)
     .put("interruptedAuditWouldPass",false)
     .put("guardRejectedInterruptedAudit",passed)
     .put("durableCheckpointRecovered",raw.isNotBlank())
     .put("startedAtEpochMs",state.optLong("startedAtEpochMs"))
     .put("activityControlObservedAtEpochMs",state.optLong("activityControlObservedAtEpochMs"))
     .put("processDeathArmedAtEpochMs",state.optLong("processDeathArmedAtEpochMs"))
     .put("killRequestAtEpochMs",state.optLong("killRequestAtEpochMs"))
     .put("relaunchedAtEpochMs",System.currentTimeMillis()).put("finishedAtEpochMs",System.currentTimeMillis())
    completePhase093hReport(report)
   }
   else->completePhase093hReport(JSONObject()
    .put("schema","peanuts-atmosphere-process-death-lifecycle-audit-v1")
    .put("testPhase","0.93H").put("testRunId",state.optString("runId"))
    .put("testPassed",false).put("failureStage","unexpectedCheckpointStage:"+state.optString("stage"))
    .put("finishedAtEpochMs",System.currentTimeMillis()))
  }
 }
 private fun armPhase093hProcessDeath(button:Button){
  if(presentationRunning||phase091jRunning||phase091kActive||phase091lActive||phase091mActive||phase093gNegativeTestActive){
   phase093hStatus.text="Another lifecycle or Vulkan diagnostic became active. Finish it before arming process death."
   return
  }
  val prefs=phase093hPreferences()
  val raw=prefs.getString(PHASE093H_CHECKPOINT_KEY,null)
  val state=try{if(raw.isNullOrBlank())null else JSONObject(raw)}catch(_:Throwable){null}
  if(state==null||state.optString("stage")!="CONTROL_PASSED"||state.optString("controlOldProcessToken")!=PROCESS_INSTANCE_TOKEN||state.optString("controlNewProcessToken")!=PROCESS_INSTANCE_TOKEN||!state.optBoolean("activityControlPassed")){
   phase093hStatus.text="FAILED · a verified same-process Activity-recreation control is required before arming process death."
   phase093hArmButton.isEnabled=false
   return
  }
  val armed=JSONObject(state.toString())
   .put("stage","PROCESS_DEATH_ARMED")
   .put("processDeathOldPid",android.os.Process.myPid())
   .put("processDeathOldProcessToken",PROCESS_INSTANCE_TOKEN)
   .put("processDeathOldActivityToken",phase093hActivityInstanceToken)
   .put("processDeathArmedAtEpochMs",System.currentTimeMillis())
   .put("auditStatus","AUDIT_IN_PROGRESS").put("auditCompleted",false)
   .put("killMechanism","android.os.Process.killProcess")
   .put("killRequestCheckpointCommitted",false)
  if(!prefs.edit().putString(PHASE093H_CHECKPOINT_KEY,armed.toString()).commit()){
   phase093hStatus.text="FAILED · could not commit AUDIT_IN_PROGRESS checkpoint; process was not terminated."
   return
  }
  phase093hProcessDeathArmed=true
  val auditLatch=CountDownLatch(1)
  phase093hAuditLatch=auditLatch
  phase093hAuditWorkerStarted=false
  phase093hAuditWorkerReturned=false
  phase093hAuditWorker=thread(name="Peanuts-0.93H-Lifecycle-Audit"){
   phase093hAuditWorkerStarted=true
   try{
    auditLatch.await(60L,TimeUnit.SECONDS)
    phase093hAuditWorkerReturned=true
   }catch(_:InterruptedException){
    Thread.currentThread().interrupt()
    phase093hAuditWorkerReturned=true
   }
  }
  button.isEnabled=false
  phase093hStartButton.isEnabled=false
  phase093hStatus.text="AUDIT_IN_PROGRESS · background lifecycle-audit worker is waiting on an unreleased latch. The app will terminate; relaunch it from its icon."
  monitor.postDelayed({
   if(!phase093hProcessDeathArmed)return@postDelayed
   val workerState=phase093hAuditWorker?.state
   val workerWaiting=workerState==Thread.State.WAITING||workerState==Thread.State.TIMED_WAITING
   if(!phase093hAuditWorkerStarted||phase093hAuditWorkerReturned||!workerWaiting){
    phase093hProcessDeathArmed=false
    phase093hAuditLatch?.countDown()
    phase093hAuditLatch=null
    phase093hAuditWorker=null
    val controlState=prefs.getString(PHASE093H_CHECKPOINT_KEY,null)
    val parsed=try{if(controlState.isNullOrBlank())null else JSONObject(controlState)}catch(_:Throwable){null}
    if(parsed!=null&&parsed.optString("stage")=="PROCESS_DEATH_ARMED"){
     parsed.put("stage","CONTROL_PASSED")
     prefs.edit().putString(PHASE093H_CHECKPOINT_KEY,parsed.toString()).commit()
    }
    phase093hArmButton.isEnabled=true
    phase093hStatus.text="FAILED · lifecycle-audit worker did not remain blocked until the kill point; process was not terminated. You may retry."
    return@postDelayed
   }
   val latest=prefs.getString(PHASE093H_CHECKPOINT_KEY,null)
   val latestState=try{if(latest.isNullOrBlank())null else JSONObject(latest)}catch(_:Throwable){null}
   if(latestState==null||latestState.optString("stage")!="PROCESS_DEATH_ARMED"){
    phase093hProcessDeathArmed=false
    phase093hAuditLatch?.countDown()
    phase093hAuditLatch=null
    phase093hAuditWorker=null
    phase093hStatus.text="FAILED · process-death checkpoint changed before the kill request."
    return@postDelayed
   }
   val killRequested=JSONObject(latestState.toString())
    .put("stage","PROCESS_DEATH_KILL_REQUESTED")
    .put("killRequestAtEpochMs",System.currentTimeMillis())
    .put("killRequestCheckpointCommitted",true)
    .put("auditWorkerStartedBeforeKill",phase093hAuditWorkerStarted)
    .put("auditWorkerWaitingAtKill",workerWaiting)
     .put("auditWorkerWaitUnreleasedAtKill",!phase093hAuditWorkerReturned)
    .put("auditWorkerCompletionObservedAtKill",phase093hAuditWorkerReturned)
   if(!prefs.edit().putString(PHASE093H_CHECKPOINT_KEY,killRequested.toString()).commit()){
    phase093hProcessDeathArmed=false
    phase093hAuditLatch?.countDown()
    phase093hAuditLatch=null
    phase093hAuditWorker=null
    phase093hStatus.text="FAILED · kill-request checkpoint commit failed; process was not terminated."
    return@postDelayed
   }
   android.os.Process.killProcess(android.os.Process.myPid())
   phase093hProcessDeathArmed=false
   phase093hAuditLatch?.countDown()
   phase093hAuditLatch=null
   phase093hAuditWorker=null
   prefs.edit().putString(PHASE093H_CHECKPOINT_KEY,JSONObject(killRequested.toString()).put("stage","SELF_TERMINATION_RETURNED").toString()).commit()
   phase093hStatus.text="FAILED · killProcess returned without terminating the process."
  },1500L)
 }
private fun cancelPhase091j(){
  if(!phase091jRunning)return
  automationCancelRequested=true
  phase091jPauseLatch?.countDown()
  phase091jStopLatch?.countDown()
  phase091jStartLatch?.countDown()
  phase091jResumeLatch?.countDown()
  NativeVulkanProbe.stopSurface()
  presentationStatus.text="Phase 0.93F cancellation requested."
 }
 private fun startActivityDestructionNegativeControl(button:Button,status:TextView){
  if(presentationRunning||phase091jRunning||phase091kActive||phase091lActive||phase091mActive||phase093gNegativeTestActive){
   status.text="Another lifecycle or Vulkan diagnostic is active. Finish it before running the negative control."
   return
  }
  val prefs=getSharedPreferences(PHASE093G_PREFS,MODE_PRIVATE)
  val runId=UUID.randomUUID().toString()
  val pauseLatch=CountDownLatch(1)
  val stopLatch=CountDownLatch(1)
  val startLatch=CountDownLatch(1)
  val resumeLatch=CountDownLatch(1)
  phase093gNegativeTestActive=true
  phase093gLatchesReleasedByOnDestroy=false
  phase093gRecreateRequestedAtEpochMs=0L
  phase093gOnDestroyObservedAtEpochMs=0L
  phase093gLatchesReleasedAtEpochMs=0L
  phase093gChangingConfigurationsAtDestroy=false
  phase091jRunning=true
  phase091jAwaitingBackground=true
  phase091jInBackground=false
  phase091jPauseEvents=0
  phase091jStopEvents=0
  phase091jStartEvents=0
  phase091jResumeEvents=0
  phase091jSurfaceDestroyedDuringPause=0
  phase091jActivityDestroyedDuringTest=false
  phase091jLifecycleSequence=0
  phase091jPauseSequence=0
  phase091jStopSequence=0
  phase091jStartSequence=0
  phase091jResumeSequence=0
  phase091jPauseLatch=pauseLatch
  phase091jStopLatch=stopLatch
  phase091jStartLatch=startLatch
  phase091jResumeLatch=resumeLatch
  automationRunning=false
  automationCancelRequested=false
  presentationRunning=false
  val startedAtEpochMs=System.currentTimeMillis()
  val prepared=prefs.edit()
   .remove(PHASE093G_REPORT_KEY)
   .putString(PHASE093G_RUN_ID_KEY,runId)
   .putBoolean(PHASE093G_PENDING_KEY,true)
   .commit()
  if(!prepared){
   phase093gNegativeTestActive=false
   phase091jRunning=false
   phase091jAwaitingBackground=false
   phase091jPauseLatch=null
   phase091jStopLatch=null
   phase091jStartLatch=null
   phase091jResumeLatch=null
   status.text="Could not persist the negative-control start marker. Test was not run."
   return
  }
  button.isEnabled=false
  saveActivityDestructionNegativeButton.isEnabled=false
  status.text="Armed · Activity.recreate() will run shortly · waiting for real onDestroy latch release…"
  presentationStatus.text="Phase 0.93G · intentionally recreating Activity to test interrupted-audit rejection."
  thread(name="Peanuts-Activity-Destroy-Negative"){
   val deadline=System.currentTimeMillis()+12000L
   fun awaitBeforeDeadline(latch:CountDownLatch):Boolean{
    val remaining=deadline-System.currentTimeMillis()
    if(remaining<=0L)return false
    return try{latch.await(remaining,TimeUnit.MILLISECONDS)}catch(_:InterruptedException){
     Thread.currentThread().interrupt()
     false
    }
   }
   val pauseWaitReturned=awaitBeforeDeadline(pauseLatch)
   val stopWaitReturned=awaitBeforeDeadline(stopLatch)
   val startWaitReturned=awaitBeforeDeadline(startLatch)
   val resumeWaitReturned=awaitBeforeDeadline(resumeLatch)
   val allLatchWaitsReturned=pauseWaitReturned&&stopWaitReturned&&startWaitReturned&&resumeWaitReturned
   val pauseEvents=phase091jPauseEvents
   val stopEvents=phase091jStopEvents
   val startEvents=phase091jStartEvents
   val resumeEvents=phase091jResumeEvents
   val pauseSequence=phase091jPauseSequence
   val stopSequence=phase091jStopSequence
   val startSequence=phase091jStartSequence
   val resumeSequence=phase091jResumeSequence
   val callbackCountsComplete=pauseEvents>0&&stopEvents>0&&startEvents>0&&resumeEvents>0
   val callbackOrderValid=callbackCountsComplete&&pauseSequence>0&&pauseSequence<stopSequence&&stopSequence<startSequence&&startSequence<resumeSequence
   val destroyed=phase091jActivityDestroyedDuringTest
   val cancelled=automationCancelRequested
   val latchesReleasedByOnDestroy=phase093gLatchesReleasedByOnDestroy
   val interruptedAuditWouldPass=callbackCountsComplete&&callbackOrderValid&&!destroyed&&!cancelled
   val latchOnlyFalsePositiveRisk=allLatchWaitsReturned&&destroyed&&!callbackCountsComplete
   val guardRejectedInterruptedAudit=allLatchWaitsReturned&&latchesReleasedByOnDestroy&&destroyed&&cancelled&&
    !callbackCountsComplete&&!callbackOrderValid&&!interruptedAuditWouldPass&&startEvents==0&&resumeEvents==0
   val failureStage=when{
    guardRejectedInterruptedAudit->"expectedActivityDestructionRejected"
    !destroyed->"activityDestroyNotObserved"
    !latchesReleasedByOnDestroy->"onDestroyDidNotMarkLatchRelease"
    !allLatchWaitsReturned->"oneOrMoreLatchWaitsTimedOut"
    callbackCountsComplete||callbackOrderValid->"unexpectedCallbackCompletionAfterDestroy"
    else->"destroyGuardDidNotRejectInterruptedAudit"
   }
   val report=JSONObject()
    .put("schema","peanuts-atmosphere-activity-destruction-negative-v1")
    .put("testPhase","0.93G")
    .put("testRunId",runId)
    .put("appVersion",BuildConfig.VERSION_NAME)
    .put("appVersionCode",BuildConfig.VERSION_CODE)
    .put("deviceManufacturer",android.os.Build.MANUFACTURER)
    .put("deviceModel",android.os.Build.MODEL)
    .put("androidRelease",android.os.Build.VERSION.RELEASE)
    .put("apiLevel",android.os.Build.VERSION.SDK_INT)
    .put("testSemantics","PASS means Activity destruction interrupted the lifecycle audit and the guard correctly rejected it. This is an expected negative-control outcome, not a normal lifecycle pass.")
    .put("expectedAuditOutcome","REJECTED_ACTIVITY_DESTROYED")
    .put("testPassed",guardRejectedInterruptedAudit)
    .put("failureStage",failureStage)
    .put("startedAtEpochMs",startedAtEpochMs)
    .put("recreateRequestedAtEpochMs",phase093gRecreateRequestedAtEpochMs)
    .put("onDestroyObservedAtEpochMs",phase093gOnDestroyObservedAtEpochMs)
    .put("latchesReleasedAtEpochMs",phase093gLatchesReleasedAtEpochMs)
    .put("activityChangingConfigurationsAtDestroy",phase093gChangingConfigurationsAtDestroy)
    .put("activityDestroyedDuringTest",destroyed)
    .put("cancellationRequested",cancelled)
    .put("latchesReleasedByOnDestroy",latchesReleasedByOnDestroy)
    .put("pauseLatchWaitReturned",pauseWaitReturned)
    .put("stopLatchWaitReturned",stopWaitReturned)
    .put("startLatchWaitReturned",startWaitReturned)
    .put("resumeLatchWaitReturned",resumeWaitReturned)
    .put("allLatchWaitsReturned",allLatchWaitsReturned)
    .put("onPauseCallbacks",pauseEvents)
    .put("onStopCallbacks",stopEvents)
    .put("onStartCallbacks",startEvents)
    .put("onResumeCallbacks",resumeEvents)
    .put("pauseSequence",pauseSequence)
    .put("stopSequence",stopSequence)
    .put("startSequence",startSequence)
    .put("resumeSequence",resumeSequence)
    .put("callbackCountsComplete",callbackCountsComplete)
    .put("callbackOrderValid",callbackOrderValid)
    .put("latchOnlyFalsePositiveRisk",latchOnlyFalsePositiveRisk)
    .put("interruptedAuditWouldPass",interruptedAuditWouldPass)
    .put("guardRejectedInterruptedAudit",guardRejectedInterruptedAudit)
    .put("finishedAtEpochMs",System.currentTimeMillis())
   prefs.edit()
    .putString(PHASE093G_REPORT_KEY,report.toString(2))
    .putBoolean(PHASE093G_PENDING_KEY,false)
    .commit()
   phase093gNegativeTestActive=false
   phase091jRunning=false
   phase091jAwaitingBackground=false
   phase091jPauseLatch=null
   phase091jStopLatch=null
   phase091jStartLatch=null
   phase091jResumeLatch=null
  }
  monitor.postDelayed({
   if(phase093gNegativeTestActive&&phase091jRunning){
    phase093gRecreateRequestedAtEpochMs=System.currentTimeMillis()
    recreate()
   }
  },750L)
 }
 private fun startActivityLifecycleStress(button:Button,status:TextView){
  if(presentationRunning||phase091jRunning){
   status.text="Another Vulkan lifecycle test is already running."
   return
  }
  val initialSurface=activeSurface
  if(initialSurface==null||!initialSurface.isValid||surfaceWidth<=0||surfaceHeight<=0){
   status.text="Surface not ready. Wait for the app surface, then retry."
   return
  }
  phase091jRunning=true
  phase091jAwaitingBackground=false
  phase091jInBackground=false
  phase091jPauseEvents=0
  phase091jStopEvents=0
  phase091jStartEvents=0
  phase091jResumeEvents=0
  phase091jSurfaceDestroyedDuringPause=0
  phase091jActivityDestroyedDuringTest=false
  phase091jLifecycleSequence=0
  phase091jPauseSequence=0
  phase091jStopSequence=0
  phase091jStartSequence=0
  phase091jResumeSequence=0
  automationRunning=false
  automationCancelRequested=false
  presentationRunning=true
  maxThermalStatus=currentThermalStatus()
  button.isEnabled=false
  saveActivityLifecycleButton.isEnabled=false
  status.text="Preparing Phase 0.93F baseline · one initial Vulkan session before the first Home/return cycle…"
  presentationStatus.text="Phase 0.93F · Activity background/foreground recovery test running."
  monitor.post(monitorTask)
  thread(name="Peanuts-Activity-Lifecycle-Stress"){
   val requestedCycles=3
   val expectedRendererSessions=requestedCycles+1
   var cyclesCompleted=0
   var rendererSessions=0
   var totalPresentRequests=0L
   var totalVkErrors=0L
   var surfaceRecreatedAfterBackground=0
   var surfaceRetainedAcrossBackground=0
   var callbackOrderValidCycles=0
   var failureStage=""
   var failureDetail=""
   var success=false
   var instanceCreatedDelta=0L
   var instanceDestroyedDelta=0L
   var deviceCreatedDelta=0L
   var deviceDestroyedDelta=0L
   var windowAcquiredDelta=0L
   var windowReleasedDelta=0L
   var cleanupFailureDelta=0L
   var finalNativeStats=JSONObject()
   val cycleReports=JSONArray()
   val rendererSessionReports=JSONArray()
   var lastRendererSessionReport=JSONObject()

   fun nativeSessionIsClean(before:JSONObject,after:JSONObject):Boolean{
    return !after.optBoolean("running")&&
     after.optLong("activeVulkanInstances")==0L&&
     after.optLong("activeVulkanDevices")==0L&&
     after.optLong("activeNativeWindows")==0L&&
     after.optLong("pendingGpuSubmissions")==0L&&
     after.optLong("vulkanInstancesCreatedTotal")-before.optLong("vulkanInstancesCreatedTotal")==1L&&
     after.optLong("vulkanInstancesDestroyedTotal")-before.optLong("vulkanInstancesDestroyedTotal")==1L&&
     after.optLong("vulkanDevicesCreatedTotal")-before.optLong("vulkanDevicesCreatedTotal")==1L&&
     after.optLong("vulkanDevicesDestroyedTotal")-before.optLong("vulkanDevicesDestroyedTotal")==1L&&
     after.optLong("nativeWindowsAcquiredTotal")-before.optLong("nativeWindowsAcquiredTotal")==1L&&
     after.optLong("nativeWindowsReleasedTotal")-before.optLong("nativeWindowsReleasedTotal")==1L&&
     after.optLong("surfaceCleanupFailures")-before.optLong("surfaceCleanupFailures")==0L
   }

   fun renderSession(stage:String):Boolean{
    if(automationCancelRequested){
     failureStage="cancelledAt:"+stage
     return false
    }
    val targetSurface=activeSurface
    val width=surfaceWidth
    val height=surfaceHeight
    if(targetSurface==null||!targetSurface.isValid||width<=0||height<=0){
     failureStage="surfaceUnavailableAt:"+stage
     return false
    }
    val nativeBefore=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
     JSONObject().put("statsReadFailed",true).put("detail",error.message?:error.javaClass.simpleName)
    }
    if(nativeBefore.optBoolean("running")||
       nativeBefore.optLong("activeVulkanInstances")!=0L||
       nativeBefore.optLong("activeVulkanDevices")!=0L||
       nativeBefore.optLong("activeNativeWindows")!=0L){
     failureStage="nativeRendererBusyBefore:"+stage
     failureDetail=nativeBefore.toString()
     return false
    }
    val report=try{
     JSONObject(NativeVulkanProbe.present(
      targetSurface,width,height,1,selectedPresentMode,selectedImageCount,selectedRefreshRateHz))
    }catch(error:Throwable){
     JSONObject().put("ok",false).put("stage","rendererException")
      .put("detail",error.message?:error.javaClass.simpleName)
    }
    val nativeAfter=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
     JSONObject().put("statsReadFailed",true).put("detail",error.message?:error.javaClass.simpleName)
    }
    val requests=report.optLong("presentRequestsSubmitted")
    val errors=report.optLong("vkErrors")
    val nativeClean=nativeSessionIsClean(nativeBefore,nativeAfter)
    val sessionPassed=report.optBoolean("ok")&&requests>0L&&errors==0L&&nativeClean
    rendererSessions++
    totalPresentRequests+=requests
    totalVkErrors+=errors
    lastRendererSessionReport=JSONObject()
     .put("stage",stage)
     .put("surfaceWidth",width)
     .put("surfaceHeight",height)
     .put("surfaceIdentity",System.identityHashCode(targetSurface))
     .put("rendererReport",report)
     .put("nativeStatsBefore",nativeBefore)
     .put("nativeStatsAfter",nativeAfter)
     .put("nativeSessionCleanAfterReturn",nativeClean)
     .put("passed",sessionPassed)
    rendererSessionReports.put(lastRendererSessionReport)
    if(!report.optBoolean("ok")){
     failureStage="rendererFailedAt:"+stage+":"+report.optString("stage","unknown")
     failureDetail=report.toString()
     return false
    }
    if(requests<=0L||errors!=0L){
     failureStage="rendererAcceptanceAt:"+stage
     failureDetail=report.toString()
     return false
    }
    if(!nativeClean){
     failureStage="nativeSessionNotCleanAfter:"+stage
     failureDetail=nativeAfter.toString()
     return false
    }
    return true
   }

   try{
    val baseline=JSONObject(NativeVulkanProbe.surfaceStats())
    if(baseline.optBoolean("running")||
       baseline.optLong("activeVulkanInstances")!=0L||
       baseline.optLong("activeVulkanDevices")!=0L||
       baseline.optLong("activeNativeWindows")!=0L||
       baseline.optLong("pendingGpuSubmissions")!=0L){
     failureStage="nativeRendererNotIdleAtBaseline"
     failureDetail=baseline.toString()
     throw IllegalStateException("native renderer was not idle before the Activity lifecycle test")
    }
    val baselineInstances=baseline.optLong("vulkanInstancesCreatedTotal")
    val baselineDevices=baseline.optLong("vulkanDevicesCreatedTotal")
    val baselineWindows=baseline.optLong("nativeWindowsAcquiredTotal")
    val baselineCleanupFailures=baseline.optLong("surfaceCleanupFailures")
    val startedAtEpochMs=System.currentTimeMillis()

    if(!renderSession("initialForeground")){
     throw IllegalStateException("initial Vulkan session did not pass: "+failureStage)
    }

    for(cycle in 1..requestedCycles){
     if(automationCancelRequested){failureStage="cancelledBeforeBackgroundCycle"+cycle;break}
     val generationBefore=phase091jSurfaceGeneration
     val destroyedBefore=phase091jSurfaceDestroyedDuringPause
     val pauseCountBefore=phase091jPauseEvents
     val stopCountBefore=phase091jStopEvents
     val startCountBefore=phase091jStartEvents
     val resumeCountBefore=phase091jResumeEvents
     val sequenceBefore=phase091jLifecycleSequence
     val surfaceBefore=activeSurface
     val surfaceIdentityBefore=if(surfaceBefore!=null)System.identityHashCode(surfaceBefore) else 0
     val widthBefore=surfaceWidth
     val heightBefore=surfaceHeight
     val pauseLatch=CountDownLatch(1)
     val stopLatch=CountDownLatch(1)
     val startLatch=CountDownLatch(1)
     val resumeLatch=CountDownLatch(1)
     phase091jPauseLatch=pauseLatch
     phase091jStopLatch=stopLatch
     phase091jStartLatch=startLatch
     phase091jResumeLatch=resumeLatch
     phase091jInBackground=false
     phase091jAwaitingBackground=true
     val cycleStartedAt=System.currentTimeMillis()
     val cycleReport=JSONObject()
      .put("cycle",cycle)
      .put("surfaceGenerationBefore",generationBefore)
      .put("surfaceIdentityBefore",surfaceIdentityBefore)
      .put("surfaceWidthBefore",widthBefore)
      .put("surfaceHeightBefore",heightBefore)
      .put("startedAtEpochMs",cycleStartedAt)
     runOnUiThread{
      status.text="Cycle "+cycle+"/3 · PRESS HOME, wait for the launcher, then reopen Peanuts Atmosphere."
      presentationStatus.text="Waiting for Android onPause/onStop · cycle "+cycle+"/3."
     }
     if(!pauseLatch.await(45,TimeUnit.SECONDS)){
      failureStage="onPauseTimeoutCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     val stopDeadline=System.currentTimeMillis()+20000L
     var stopObserved=false
     while(System.currentTimeMillis()<stopDeadline&&!automationCancelRequested){
      if(stopLatch.count==0L){
       stopObserved=true
       break
      }
      if(resumeLatch.count==0L){
       failureStage="activityResumedBeforeStopCycle"+cycle
       break
      }
      stopLatch.await(100,TimeUnit.MILLISECONDS)
     }
     if(!stopObserved){
      if(failureStage.isEmpty())failureStage="onStopTimeoutCycle"+cycle
      cycleReport.put("onPauseCallbacksAtStopWait",phase091jPauseEvents-pauseCountBefore)
       .put("onStopCallbacksAtStopWait",phase091jStopEvents-stopCountBefore)
       .put("onStartCallbacksAtStopWait",phase091jStartEvents-startCountBefore)
       .put("onResumeCallbacksAtStopWait",phase091jResumeEvents-resumeCountBefore)
       .put("pauseSequenceAtStopWait",phase091jPauseSequence)
       .put("stopSequenceAtStopWait",phase091jStopSequence)
       .put("startSequenceAtStopWait",phase091jStartSequence)
       .put("resumeSequenceAtStopWait",phase091jResumeSequence)
       .put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     if(automationCancelRequested){
      failureStage="cancelledWhileBackgroundedCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     if(!startLatch.await(120,TimeUnit.SECONDS)){
      failureStage="onStartTimeoutCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     if(!resumeLatch.await(20,TimeUnit.SECONDS)){
      failureStage="onResumeTimeoutCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     phase091jAwaitingBackground=false
     if(automationCancelRequested){
      failureStage="cancelledAfterResumeCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }

     val pauseDelta=phase091jPauseEvents-pauseCountBefore
     val stopDelta=phase091jStopEvents-stopCountBefore
     val startDelta=phase091jStartEvents-startCountBefore
     val resumeDelta=phase091jResumeEvents-resumeCountBefore
     val pauseSequence=phase091jPauseSequence
     val stopSequence=phase091jStopSequence
     val startSequence=phase091jStartSequence
     val resumeSequence=phase091jResumeSequence
     val callbackOrderValid=pauseSequence>sequenceBefore&&
      pauseSequence<stopSequence&&stopSequence<startSequence&&startSequence<resumeSequence
     cycleReport.put("onPauseCallbacks",pauseDelta)
      .put("onStopCallbacks",stopDelta)
      .put("onStartCallbacks",startDelta)
      .put("onResumeCallbacks",resumeDelta)
      .put("pauseSequence",pauseSequence)
      .put("stopSequence",stopSequence)
      .put("startSequence",startSequence)
      .put("resumeSequence",resumeSequence)
      .put("callbackOrderValid",callbackOrderValid)
     if(pauseDelta<1||stopDelta<1||startDelta<1||resumeDelta<1||!callbackOrderValid){
      failureStage="activityCallbackOrderInvalidCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     callbackOrderValidCycles++

     val destroyedThisCycle=phase091jSurfaceDestroyedDuringPause-destroyedBefore
     val deadline=System.currentTimeMillis()+10000L
     var resumedSurface:Surface?=null
     var resumedWidth=0
     var resumedHeight=0
     while(System.currentTimeMillis()<deadline&&!automationCancelRequested){
      val candidate=activeSurface
      val candidateWidth=surfaceWidth
      val candidateHeight=surfaceHeight
      if(candidate!=null&&candidate.isValid&&candidateWidth>0&&candidateHeight>0){
       resumedSurface=candidate
       resumedWidth=candidateWidth
       resumedHeight=candidateHeight
       break
      }
      Thread.sleep(100L)
     }
     if(automationCancelRequested){
      failureStage="cancelledWaitingForSurfaceCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     if(resumedSurface==null||resumedWidth<=0||resumedHeight<=0){
      failureStage="surfaceNotReadyAfterResumeCycle"+cycle
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }
     val generationAfter=phase091jSurfaceGeneration
     val surfaceDisposition=if(destroyedThisCycle>0){
      if(generationAfter<=generationBefore){
       failureStage="surfaceDestroyedWithoutReplacementCallbackCycle"+cycle
       "DESTROYED_WITHOUT_REPLACEMENT"
      }else{
       surfaceRecreatedAfterBackground++
       "DESTROYED_AND_RECREATED"
      }
     }else if(generationAfter>generationBefore){
      surfaceRecreatedAfterBackground++
      "RECREATED_WITHOUT_OBSERVED_DESTROY"
     }else{
      surfaceRetainedAcrossBackground++
      "RETAINED"
     }
     cycleReport.put("surfaceDestroyedCallbacksDuringBackground",destroyedThisCycle)
      .put("surfaceGenerationAfter",generationAfter)
      .put("surfaceIdentityAfter",System.identityHashCode(resumedSurface))
      .put("surfaceWidthAfter",resumedWidth)
      .put("surfaceHeightAfter",resumedHeight)
      .put("surfaceValidAfterResume",resumedSurface.isValid)
      .put("surfaceDisposition",surfaceDisposition)
     if(failureStage.isNotEmpty()){
      cycleReport.put("failureStage",failureStage)
      cycleReports.put(cycleReport)
      break
     }

     val rendererPassed=renderSession("foregroundAfterResumeCycle"+cycle)
     cycleReport.put("rendererSessionPassed",rendererPassed)
      .put("rendererSession",lastRendererSessionReport)
      .put("finishedAtEpochMs",System.currentTimeMillis())
     cycleReports.put(cycleReport)
     if(!rendererPassed)break

     cyclesCompleted++
     runOnUiThread{
      status.text="Cycle "+cyclesCompleted+"/3 resumed · ordered lifecycle callbacks verified · Vulkan session recovered."
     }
     phase091jPauseLatch=null
     phase091jStopLatch=null
     phase091jStartLatch=null
     phase091jResumeLatch=null
    }

    finalNativeStats=JSONObject(NativeVulkanProbe.surfaceStats())
    instanceCreatedDelta=finalNativeStats.optLong("vulkanInstancesCreatedTotal")-baselineInstances
    instanceDestroyedDelta=finalNativeStats.optLong("vulkanInstancesDestroyedTotal")-baseline.optLong("vulkanInstancesDestroyedTotal")
    deviceCreatedDelta=finalNativeStats.optLong("vulkanDevicesCreatedTotal")-baselineDevices
    deviceDestroyedDelta=finalNativeStats.optLong("vulkanDevicesDestroyedTotal")-baseline.optLong("vulkanDevicesDestroyedTotal")
    windowAcquiredDelta=finalNativeStats.optLong("nativeWindowsAcquiredTotal")-baselineWindows
    windowReleasedDelta=finalNativeStats.optLong("nativeWindowsReleasedTotal")-baseline.optLong("nativeWindowsReleasedTotal")
    cleanupFailureDelta=finalNativeStats.optLong("surfaceCleanupFailures")-baselineCleanupFailures

    if(failureStage.isEmpty()&&cyclesCompleted==requestedCycles){
     val countsValid=!automationCancelRequested&&!phase091jActivityDestroyedDuringTest&&
      callbackOrderValidCycles==requestedCycles&&
      phase091jPauseEvents>=requestedCycles&&phase091jStopEvents>=requestedCycles&&
      phase091jStartEvents>=requestedCycles&&phase091jResumeEvents>=requestedCycles&&
      rendererSessions==expectedRendererSessions&&totalPresentRequests>0L&&totalVkErrors==0L
     val lifetimesValid=instanceCreatedDelta==expectedRendererSessions.toLong()&&
      instanceDestroyedDelta==expectedRendererSessions.toLong()&&deviceCreatedDelta==expectedRendererSessions.toLong()&&
      deviceDestroyedDelta==expectedRendererSessions.toLong()&&windowAcquiredDelta==expectedRendererSessions.toLong()&&
      windowReleasedDelta==expectedRendererSessions.toLong()&&
      finalNativeStats.optLong("activeVulkanInstances")==0L&&finalNativeStats.optLong("activeVulkanDevices")==0L&&
      finalNativeStats.optLong("activeNativeWindows")==0L&&finalNativeStats.optLong("pendingGpuSubmissions")==0L&&
      cleanupFailureDelta==0L&&!finalNativeStats.optBoolean("running")
     if(countsValid&&lifetimesValid)success=true
     else{
      failureStage="lifecycleOrNativeCleanupAssertions"
      failureDetail="pause/stop/start/resume="+phase091jPauseEvents+"/"+phase091jStopEvents+"/"+phase091jStartEvents+"/"+phase091jResumeEvents+
       ", ordered cycles="+callbackOrderValidCycles+"/"+requestedCycles+
       ", sessions="+rendererSessions+", presents="+totalPresentRequests+", VulkanErrors="+totalVkErrors+
       ", instance create/destroy="+instanceCreatedDelta+"/"+instanceDestroyedDelta+
       ", device create/destroy="+deviceCreatedDelta+"/"+deviceDestroyedDelta+
       ", nativeWindow acquire/release="+windowAcquiredDelta+"/"+windowReleasedDelta+
       ", active instance/device/window="+finalNativeStats.optLong("activeVulkanInstances")+"/"+finalNativeStats.optLong("activeVulkanDevices")+"/"+finalNativeStats.optLong("activeNativeWindows")+
       ", pending GPU="+finalNativeStats.optLong("pendingGpuSubmissions")+
       ", cleanupFailures="+cleanupFailureDelta+
       ", ActivityDestroyed="+phase091jActivityDestroyedDuringTest
     }
    }else if(failureStage.isEmpty()){
     failureStage=if(phase091jActivityDestroyedDuringTest)"activityDestroyedDuringTest" else "incompleteBackgroundForegroundCycles"
    }
   }catch(error:Throwable){
    if(failureStage.isEmpty())failureStage=if(automationCancelRequested)"cancelled" else "activityLifecycleStressException"
    if(failureDetail.isEmpty())failureDetail=error.message?:error.javaClass.simpleName
    finalNativeStats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(_:Throwable){JSONObject().put("statsReadFailed",true)}
   }finally{
    phase091jAwaitingBackground=false
    phase091jInBackground=false
    phase091jPauseLatch=null
    phase091jStopLatch=null
    phase091jStartLatch=null
    phase091jResumeLatch=null
    val rendererStillActive=finalNativeStats.optBoolean("running")||
     finalNativeStats.optLong("activeVulkanInstances")!=0L||
     finalNativeStats.optLong("activeVulkanDevices")!=0L||
     finalNativeStats.optLong("activeNativeWindows")!=0L
    val report=JSONObject()
     .put("schema","peanuts-atmosphere-activity-background-foreground-v1")
     .put("testPhase","0.93F")
     .put("appVersion",BuildConfig.VERSION_NAME)
     .put("appVersionCode",BuildConfig.VERSION_CODE)
     .put("deviceManufacturer",android.os.Build.MANUFACTURER)
     .put("deviceModel",android.os.Build.MODEL)
     .put("device",android.os.Build.DEVICE)
     .put("androidRelease",android.os.Build.VERSION.RELEASE)
     .put("apiLevel",android.os.Build.VERSION.SDK_INT)
     .put("presentModePolicy","CURRENT_SELECTION_NO_RUNTIME_CHANGE")
     .put("refreshRateTargetPolicy","SYSTEM_CURRENT_NO_RUNTIME_TARGET_SWITCH")
     .put("cyclesRequested",requestedCycles)
     .put("cyclesCompleted",cyclesCompleted)
     .put("onPauseCallbacks",phase091jPauseEvents)
     .put("onStopCallbacks",phase091jStopEvents)
     .put("onStartCallbacks",phase091jStartEvents)
     .put("onResumeCallbacks",phase091jResumeEvents)
     .put("callbackOrderValidCycles",callbackOrderValidCycles)
     .put("surfaceDestroyedDuringBackground",phase091jSurfaceDestroyedDuringPause)
     .put("surfacesRecreatedAfterBackground",surfaceRecreatedAfterBackground)
     .put("surfacesRetainedAcrossBackground",surfaceRetainedAcrossBackground)
     .put("rendererSessionsCompleted",rendererSessions)
     .put("presentRequests",totalPresentRequests)
     .put("vkErrors",totalVkErrors)
     .put("instanceCreatedDelta",instanceCreatedDelta)
     .put("instanceDestroyedDelta",instanceDestroyedDelta)
     .put("deviceCreatedDelta",deviceCreatedDelta)
     .put("deviceDestroyedDelta",deviceDestroyedDelta)
     .put("nativeWindowsAcquiredDelta",windowAcquiredDelta)
     .put("nativeWindowsReleasedDelta",windowReleasedDelta)
     .put("cleanupFailuresDelta",cleanupFailureDelta)
     .put("activityDestroyedDuringTest",phase091jActivityDestroyedDuringTest)
     .put("rendererStillActiveAtReport",rendererStillActive)
     .put("failureStage",failureStage)
     .put("failureDetail",failureDetail)
     .put("rendererSessionReports",rendererSessionReports)
     .put("cycleReports",cycleReports)
     .put("finalNativeStats",finalNativeStats)
     .put("testPassed",success&&!rendererStillActive)
     .put("finishedAtEpochMs",System.currentTimeMillis())
    latestActivityLifecycleJson=report.toString(2)
    runOnUiThread{
     phase091jRunning=false
     presentationRunning=rendererStillActive
     automationRunning=false
     monitor.removeCallbacks(monitorTask)
     button.isEnabled=!rendererStillActive
     saveActivityLifecycleButton.isEnabled=true
     if(success&&!rendererStillActive){
      status.text="PASS · 3/3 Home/background/foreground cycles · ordered callbacks verified · "+surfaceRecreatedAfterBackground+" surfaces recreated · "+surfaceRetainedAcrossBackground+" surfaces retained · 4 Vulkan sessions clean"
      presentationStatus.text="Phase 0.93F PASS · renderer recovered after all Android foreground returns."
      liveStats.text="Pause/stop/start/resume: "+phase091jPauseEvents+"/"+phase091jStopEvents+"/"+phase091jStartEvents+"/"+phase091jResumeEvents+
       " · ordered cycles: "+callbackOrderValidCycles+"/3 · Surface destroyed/recreated: "+phase091jSurfaceDestroyedDuringPause+"/"+surfaceRecreatedAfterBackground+
       " · retained: "+surfaceRetainedAcrossBackground+
       " · sessions: "+rendererSessions+" · present requests: "+totalPresentRequests+
       " · native handle create/destroy: instance "+instanceCreatedDelta+"/"+instanceDestroyedDelta+
       ", device "+deviceCreatedDelta+"/"+deviceDestroyedDelta+", window "+windowAcquiredDelta+"/"+windowReleasedDelta+
       " · cleanup failures: "+cleanupFailureDelta
     }else{
      status.text="FAILED · "+(if(failureStage.isEmpty())"lifecycleAssertions" else failureStage)+
       " · cycles "+cyclesCompleted+"/3 · callback order "+callbackOrderValidCycles+"/3 · renderer sessions "+rendererSessions+"/4 · "+failureDetail
      presentationStatus.text="Phase 0.93F FAILED · inspect and save the Activity lifecycle JSON."
      liveStats.text="Partial Activity lifecycle report · cycles "+cyclesCompleted+"/3 · callback order "+callbackOrderValidCycles+
       " · native renderer still active "+rendererStillActive+" · cleanup failures "+cleanupFailureDelta
     }
    }
   }
  }
 }
override fun surfaceCreated(holder:SurfaceHolder){
  if(holder===surfaceView?.holder){
   activeSurface=holder.surface
   surfaceWidth=holder.surfaceFrame.width()
   surfaceHeight=holder.surfaceFrame.height()
   phase091jSurfaceGeneration++
   if(phase091kActive&&phase091kCurrentActivityRestored&&!phase091kSurfaceCreatedThisActivity){
    phase091kSurfaceCreatedThisActivity=true
    phase091kSurfaceCreatedCallbacks++
    persistPhase091kState()
   }
   if(phase091lActive&&phase091lAwaitingSurface&&!phase091lSurfaceCreatedThisProcess){
    phase091lSurfaceCreatedThisProcess=true
   }
   if(phase091mActive&&phase091mAwaitingSurface)phase091mSurfaceCreated=true
   captureCurrentDisplayMode()
  }
  if(holder===expectedSurfaceCreatedHolder&&holder.surface.isValid&&holder.surfaceFrame.width()>0&&holder.surfaceFrame.height()>0){
   expectedSurfaceCreatedLatch?.countDown()
  }
 }
 override fun surfaceChanged(holder:SurfaceHolder,format:Int,width:Int,height:Int){
  if(holder===surfaceView?.holder){
   activeSurface=holder.surface
   surfaceWidth=width
   surfaceHeight=height
   if(phase091kActive&&phase091kCurrentActivityRestored&&!phase091kSurfaceChangedThisActivity){
    phase091kSurfaceChangedThisActivity=true
    phase091kSurfaceChangedCallbacks++
    persistPhase091kState()
   }
   if(phase091lActive&&phase091lAwaitingSurface&&!phase091lSurfaceChangedThisProcess&&holder.surface.isValid&&width>0&&height>0){
    phase091lSurfaceChangedThisProcess=true
    phase091lStatus?.text="New process "+(phase091lSessionsCompleted+1)+"/4 · SurfaceView created and changed · validating native state and restarting Vulkan…"
   }
   if(phase091mActive&&phase091mAwaitingSurface&&holder.surface.isValid&&width>0&&height>0){
    phase091mSurfaceChanged=true
    phase091mStatus?.text="Fresh process · new SurfaceView created and changed · checking renderer recovery…"
   }
   captureCurrentDisplayMode()
   if(phase091lActive&&phase091lAwaitingSurface&&phase091lSurfaceCreatedThisProcess&&
      phase091lSurfaceChangedThisProcess&&holder.surface.isValid&&width>0&&height>0){
    phase091lAwaitingSurface=false
    monitor.removeCallbacks(phase091lSurfaceTimeout)
    val freshStats=try{JSONObject(NativeVulkanProbe.surfaceStats())}catch(error:Throwable){
     failPhase091l("newProcessSurfaceStatsFailed",error.message?:error.javaClass.simpleName)
     return
    }
    if(!phase091lNativeCountersAreFresh(freshStats)){
     failPhase091l("newProcessNativeCountersNotZero",freshStats.toString())
     return
    }
    phase091lCurrentBaseline=freshStats
    beginPhase091lRendererSession("coldRelaunchProcess"+(phase091lProcessDeaths+1))
   }
   if(phase091mActive&&phase091mAwaitingSurface&&phase091mSurfaceCreated&&phase091mSurfaceChanged&&holder.surface.isValid&&width>0&&height>0){
    beginPhase091mRecoverySession()
   }
   if(phase091kActive&&phase091kAwaitingSurface&&holder.surface.isValid&&width>0&&height>0){
    phase091kAwaitingSurface=false
    monitor.removeCallbacks(phase091kSurfaceTimeout)
    phase091kStatus?.text="Activity "+phase091kRecreatedActivities+"/3 restored · valid replacement SurfaceView · starting Vulkan recovery…"
    beginPhase091kRendererSession("afterActivityRecreation"+phase091kRecreatedActivities)
   }
  }
  if(holder===expectedSurfaceCreatedHolder&&holder.surface.isValid&&width>0&&height>0){
   expectedSurfaceCreatedLatch?.countDown()
  }
 }
 override fun surfaceDestroyed(holder:SurfaceHolder){
  val currentView=surfaceView
  if(holder===currentView?.holder){
   activeSurface=null
   surfaceWidth=0
   surfaceHeight=0
   if(phase091jRunning&&phase091jInBackground)phase091jSurfaceDestroyedDuringPause++
   // Activity pause can destroy only the window while this view remains attached.
   // Clear the owner only when the actual SurfaceView has been detached from its parent.
   if(currentView?.parent==null)surfaceView=null
   
   // Phase 0.93E removes the view while native presents are active.
   // Request stop from the real callback, not from the preceding UI post.
   if(phase093eActive&&phase093eRendererActive){
    phase093eStopRequestedBySurfaceDestroyed=true
    NativeVulkanProbe.stopSurface()
   }
if(presentationRunning&&phase091mActive&&phase091mStage=="RECOVERY_RUNNING"){
    NativeVulkanProbe.stopSurface()
    failPhase091m("recoverySurfaceDestroyed","SurfaceView was destroyed during recovery rendering.")
   }
   if(presentationRunning&&!surfaceLifecycleStressRunning&&!phase091jRunning&&!phase091kActive&&!phase091lActive&&!phase091mActive){
    automationCancelRequested=true
    NativeVulkanProbe.stopSurface()
   }
  }
  if(holder===expectedSurfaceDestroyedHolder)expectedSurfaceDestroyedLatch?.countDown()
 }
 private fun requestHighRefreshRateForUi(){
  if(android.os.Build.VERSION.SDK_INT<android.os.Build.VERSION_CODES.M)return
  val maximumRefreshRate=runCatching{
   windowManager.defaultDisplay.supportedModes.maxOfOrNull{it.refreshRate}
    ?:windowManager.defaultDisplay.refreshRate
  }.getOrDefault(60f)
  val requestedRefreshRate=if(maximumRefreshRate>=119f)120f else maximumRefreshRate
  if(requestedRefreshRate>60f){
   runCatching{
    val attributes=window.attributes
    attributes.preferredRefreshRate=requestedRefreshRate
    window.attributes=attributes
   }.onFailure{error->
    PeanutsLogStore.info("Display refresh preference unavailable: ${error.javaClass.simpleName}")
   }
  }
 }

 override fun onTrimMemory(level:Int){
  super.onTrimMemory(level)
  // Trim on RUNNING_LOW / RUNNING_CRITICAL as well as background pressure.
  // Vulkan and guest-memory owners release only rebuildable, unreferenced data.
  if(level<10||!NativeVulkanProbe.isLoaded)return
  // Snapshot the volatile handle before leaving the UI callback. Rust
  // serializes the trim with guest CPU slices and session teardown.
  val titleHandle=authenticatedTitleSessionHandle
  thread(name="Peanuts-Memory-Pressure-Trim",isDaemon=true){
   val sample=AndroidHostProfile.collect(applicationContext)
   try{
    NativeVulkanProbe.setRustShellMemoryPoolSample(
     sample.totalMemoryBytes,sample.availableMemoryBytes,sample.memoryThresholdBytes,
     sample.lowMemory,sample.lowRamDevice)
   }catch(_:Throwable){}
   try{NativeVulkanProbe.trimMemory(level)}catch(_:Throwable){}
   if(titleHandle>0L){
    try{
     NativeVulkanProbe.applyAuthenticatedTitleSessionMemoryPressure(
      titleHandle,sample.totalMemoryBytes,sample.availableMemoryBytes,
      sample.memoryThresholdBytes,sample.lowMemory,sample.lowRamDevice)
    }catch(_:Throwable){}
    if(authenticatedTitleSessionHandle==titleHandle
      && zstdRecompressionScheduled.compareAndSet(false,true)){
     thread(name="Peanuts-Zstd-Recompression",isDaemon=true){
      AndroidCpuAffinity.bindEfficiencyThread()
      try{
       runCatching{
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_LOWEST)
       }
       try{
        Thread.sleep(15_000L)
       }catch(_:InterruptedException){
        return@thread
       }
       if(authenticatedTitleSessionHandle==titleHandle){
        runCatching{
         NativeVulkanProbe.recompressAuthenticatedTitleSessionZstd(titleHandle,32)
        }.onFailure{error->
         PeanutsLogStore.info("Deferred Zstandard guest-page sweep skipped: ${error.javaClass.simpleName}")
        }
       }
      }finally{
       zstdRecompressionScheduled.set(false)
      }
     }
    }
   }
  }
 }
 private fun buildSwitchHomeState()=SwitchHomeState(
  games=buildCurrentGamesList(),
  activeGameUri=selectedPackageUri?.toString().orEmpty(),
  packageSelected=selectedPackageUri!=null,
  packageFormat=selectedPackageFormat,
  prodKeysSelected=selectedHeaderKeysUri!=null,
  titleKeysSelected=selectedTitleKeysUri!=null,
  gameFolderLabel=gameFolderLabel,
  customTurnipName=selectedTurnipLibraryName,
  nativeLoaded=NativeVulkanProbe.isLoaded,
  sessionActive=authenticatedTitleSessionHandle!=0L,
  audioMuted=audioMutedPref,
  touchControlsEnabled=touchControlsPref,
  packageSummary=packageSelectionStatus.text?.toString().orEmpty(),
  prodKeysSummary=headerKeysSelectionStatus.text?.toString().orEmpty(),
  titleKeysSummary=titleKeysSelectionStatus.text?.toString().orEmpty(),
  turnipSummary=turnipDriverStatus.text?.toString().orEmpty(),
  sessionSummary=authenticatedTitleSessionStatus.text?.toString().orEmpty(),
  consoleSummary=unifiedStatus.text?.toString().orEmpty(),
  testSummaryText=latestSettingsTestSummary,
  testRunning=fullDiagnosticSuiteRunning,
  exportLogStatus=exportLogStatus,
  deviceSummary=switchDeviceSummary,
  appVersion="Peanuts Atmosphere · ${BuildConfig.VERSION_NAME} (code ${BuildConfig.VERSION_CODE})",
  updatesDlcSummary=updatesDlcSummary,
 )
 private fun scheduleSwitchHomeRefresh(){
  if(switchRefreshPending.compareAndSet(false,true)){
   monitor.post{
    switchRefreshPending.set(false)
    refreshSwitchHome()
   }
  }
 }
 private fun refreshSwitchHome(){
  if(!isFinishing&&!isDestroyed){
   switchHomeView?.updateState(buildSwitchHomeState())
  }
 }
 override fun onPause(){
  switchHomeView?.releaseTransientUiResources()
  switchHomeView?.stopAnimations()
  if(phase091mActive&&(phase091mStage=="RENDERING_FOR_KILL"||phase091mStage=="RECOVERY_PENDING"||phase091mStage=="RECOVERY_RUNNING"||phase091mStage=="IN_FLIGHT_RENDERER_OBSERVED")){
   automationCancelRequested=true
   if(phase091mStage=="RENDERING_FOR_KILL"||phase091mStage=="RECOVERY_RUNNING")NativeVulkanProbe.stopSurface()
   failPhase091m("unexpectedBackground","Do not background the app while the in-flight process-kill test or recovery surface is active.")
  }
  if(phase091lActive&&phase091lStage!="READY_FOR_BACKGROUND_KILL"&&phase091lStage!="SESSION_COMPLETE_AWAITING_ARM"){
   if(phase091lStage=="SESSION_RUNNING"){
    automationCancelRequested=true
    NativeVulkanProbe.stopSurface()
    failPhase091l("unexpectedBackgroundDuringRenderer","Do not background the app while a Vulkan process-recovery session is running.")
   }else if(phase091lStage=="WAITING_FOR_SURFACE"){
    failPhase091l("unexpectedBackgroundBeforeSurfaceReady","The new process was backgrounded before its replacement SurfaceView became ready.")
   }
  }
  if(phase091kActive&&phase091kPendingRecreate){
   phase091kPauseCallbacks++
   persistPhase091kState()
  }else if(phase091kActive&&phase091kSessionRunning){
   automationCancelRequested=true
   NativeVulkanProbe.stopSurface()
  }else if(phase091kActive&&phase091kAwaitingSurface){
   failPhase091k("unexpectedBackgroundWhileWaitingForSurface","The Activity was backgrounded before the recreated SurfaceView became ready.")
  }
  if(phase091jRunning&&phase091jAwaitingBackground){
   phase091jInBackground=true
   phase091jPauseEvents++
   phase091jPauseSequence=++phase091jLifecycleSequence
   phase091jPauseLatch?.countDown()
  }
  if(presentationRunning&&surfaceLifecycleStressRunning){
   automationCancelRequested=true
   NativeVulkanProbe.stopSurface()
  }
  super.onPause()
 }
 override fun onStop(){
  super.onStop()
  if(phase091kActive&&phase091kPendingRecreate){
   phase091kStopCallbacks++
   persistPhase091kState()
  }
  if(phase091jRunning&&phase091jAwaitingBackground){
   phase091jStopEvents++
   phase091jStopSequence=++phase091jLifecycleSequence
   phase091jStopLatch?.countDown()
  }
 }
 override fun onStart(){
  super.onStart()
  if(phase091kActive&&phase091kCurrentActivityRestored&&!phase091kStartCountedThisActivity){
   phase091kStartCountedThisActivity=true
   phase091kStartCallbacks++
   persistPhase091kState()
  }
  if(phase091jRunning&&phase091jAwaitingBackground){
   phase091jStartEvents++
   phase091jStartSequence=++phase091jLifecycleSequence
   phase091jStartLatch?.countDown()
  }
 }
 override fun onWindowFocusChanged(hasFocus:Boolean){
  super.onWindowFocusChanged(hasFocus)
  if(hasFocus)applyImmersiveMode()
 }
 @Suppress("DEPRECATION")
 private fun applyImmersiveMode(){
  runCatching{
   if(android.os.Build.VERSION.SDK_INT>=android.os.Build.VERSION_CODES.R){
    window.setDecorFitsSystemWindows(false)
    window.insetsController?.let{ctl->
     ctl.hide(android.view.WindowInsets.Type.statusBars() or android.view.WindowInsets.Type.navigationBars())
     ctl.systemBarsBehavior=android.view.WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }
   }else{
    window.decorView.systemUiVisibility=(
     android.view.View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
      or android.view.View.SYSTEM_UI_FLAG_LAYOUT_STABLE
      or android.view.View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
      or android.view.View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
      or android.view.View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
      or android.view.View.SYSTEM_UI_FLAG_FULLSCREEN
    )
   }
  }
 }
 override fun onResume(){
  super.onResume()
  requestHighRefreshRateForUi()
  applyImmersiveMode()
  if(NativeVulkanProbe.isLoaded&&authenticatedTitleSessionWorker?.isAlive!=true){
   val active=runCatching{NativeVulkanProbe.activeTitleSessionHandle()}.getOrDefault(0L)
   if(authenticatedTitleSessionHandle!=0L&&active==0L){
    authenticatedTitleSessionHandle=0L
    activeTitleSessionTitleId=""
    authenticatedTitleSessionStartButton.isEnabled=true
    authenticatedTitleSessionStopButton.isEnabled=false
    val shellStatus=runCatching{JSONObject(NativeVulkanProbe.getRustShellStatus())}.getOrNull()
    val exitReason=shellStatus?.optString("exitReason","").orEmpty()
    val lastErr=shellStatus?.optString("lastError","").orEmpty()
    val msg=when{
     exitReason.isNotBlank()->exitReason
     lastErr.isNotBlank()->"Game session ended with error: $lastErr"
     else->"Game session exited cleanly."
    }
    authenticatedTitleSessionStatus.text=msg
    PeanutsLogStore.info("Returned from game shell: $msg")
    if(msg.contains("fault",true)||msg.contains("failed",true)||msg.contains("error",true)){
     showLaunchErrorDialog("Game Session Ended",msg)
    }
   }
  }
  switchHomeView?.startAnimations()
  switchHomeView?.refreshAppletPoolUsage()
  refreshSwitchHome()
  val phase093gPrefs=getSharedPreferences(PHASE093G_PREFS,MODE_PRIVATE)
  if(phase093gPrefs.getBoolean(PHASE093G_PENDING_KEY,false)){
   phase093gReportPollAttempts=0
   monitor.removeCallbacks(phase093gReportPoll)
   monitor.postDelayed(phase093gReportPoll,100L)
  }
  if(phase091kActive&&phase091kCurrentActivityRestored&&!phase091kResumeCountedThisActivity){
   phase091kResumeCountedThisActivity=true
   phase091kResumeCallbacks++
   persistPhase091kState()
  }
  if(phase091jRunning&&phase091jAwaitingBackground){
   phase091jResumeEvents++
   phase091jResumeSequence=++phase091jLifecycleSequence
   phase091jInBackground=false
   // Keep the cycle armed until the worker validates callback order. An early
   // onResume must not hide a late onStop/onStart callback from the audit.
   phase091jResumeLatch?.countDown()
  }
 }
 override fun onSaveInstanceState(outState:Bundle){
  super.onSaveInstanceState(outState)
  if(phase091kActive){
   val state=phase091kSnapshot()
   outState.putBundle(PHASE091K_STATE_KEY,state)
   phase091kProcessState=Bundle(state)
  }
 }
 override fun onDestroy(){
  authenticatedTitleSessionStopRequested=true
  contentVerificationCancelFlag?.set(true)
  ncaDecryptRequestGeneration.advance()
  packageSelectionGeneration.advance()
  if(phase091kActive){
   if(phase091kPendingRecreate){
    phase091kDestroyCallbacks++
    persistPhase091kState()
   }else if(!phase091kSessionRunning){
    persistPhase091kState()
   }
  }
  if(phase093gNegativeTestActive){
   phase093gLatchesReleasedByOnDestroy=true
   phase093gOnDestroyObservedAtEpochMs=System.currentTimeMillis()
   phase093gChangingConfigurationsAtDestroy=isChangingConfigurations
  }
  if(phase091jRunning){
   phase091jActivityDestroyedDuringTest=true
   automationCancelRequested=true
   NativeVulkanProbe.stopSurface()
  }
  if(presentationRunning){automationCancelRequested=true;NativeVulkanProbe.stopSurface()}
  monitor.removeCallbacks(phase091kSurfaceTimeout)
  monitor.removeCallbacks(phase091mSurfaceTimeout)
  monitor.removeCallbacks(phase093gReportPoll)
  phase091jPauseLatch?.countDown()
  phase091jStopLatch?.countDown()
  phase091jStartLatch?.countDown()
  phase091jResumeLatch?.countDown()
  if(phase093gNegativeTestActive)phase093gLatchesReleasedAtEpochMs=System.currentTimeMillis()
  expectedSurfaceCreatedLatch?.countDown()
  expectedSurfaceDestroyedLatch?.countDown()
  monitor.removeCallbacks(monitorTask)
  durationStopper?.let{monitor.removeCallbacks(it)}
  titleInputManager?.unregisterInputDeviceListener(titleInputDeviceListener)
  titleInputManager=null
  switchHomeView?.dispose()
  switchHomeView=null
  super.onDestroy()
 }
 @Deprecated("Deprecated in API 33")
 override fun onBackPressed(){
  if(switchHomeView?.handleBackPressed()==true)return
  super.onBackPressed()
 }

 private fun normalizePackageFormat(raw:String):String{
  val up=raw.trim().uppercase(Locale.US)
  return if(up=="NSP"||up=="PFS0")"PFS0" else up.ifBlank{"unknown"}
 }

 private fun queryDocumentMeta(uri:Uri):Pair<String,Long>{
  var name=""
  var size=0L
  runCatching{
   contentResolver.query(uri,arrayOf(OpenableColumns.DISPLAY_NAME,OpenableColumns.SIZE),null,null,null)?.use{c->
    if(c.moveToFirst()){
     val ni=c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
     val si=c.getColumnIndex(OpenableColumns.SIZE)
     if(ni>=0)name=c.getString(ni).orEmpty()
     if(si>=0&&!c.isNull(si))size=c.getLong(si)
    }
   }
  }
  if(name.isBlank()){
   name=uri.lastPathSegment?.substringAfterLast('/')?.substringAfterLast(':').orEmpty().ifBlank{"Switch Title"}
  }
  return name.removeSuffix(".nsp").removeSuffix(".NSP").removeSuffix(".xci").removeSuffix(".XCI") to size
 }

 private fun revalidateRestoredPackageAsync(uri:Uri){
  if(!NativeVulkanProbe.isLoaded)return
  thread(name="Peanuts-Revalidate-Package"){
   val detected=runCatching{
    contentResolver.openFileDescriptor(uri,"r")?.use{d->
     val j=JSONObject(NativeVulkanProbe.validateSwitchPackageFileDescriptor(d.fd))
     if(j.optBoolean("ok"))normalizePackageFormat(j.optString("format","unknown")) else "unknown"
    }?:"unknown"
   }.getOrDefault("unknown")
   if(detected!="unknown"){
    selectedPackageFormat=detected
    PeanutsLogStore.info("Restored package format verified as $detected")
    runOnUiThread{refreshSwitchHome()}
   }
  }
 }

 private data class ScannedPackage(
  val uri:String,
  val rawStem:String,
  val cleanName:String,
  val format:String,
  val sizeBytes:Long,
  val titleId:Long?,
  val baseId:Long?,
  val version:Long?,
  val kind:String, // BASE, UPDATE, DLC
 )

 private data class ScannedControlPresentation(
  val title:String,
  val publisher:String,
  val displayVersion:String,
  val iconFileName:String,
 )

 private fun parseTitlePackageMeta(uri:String,filename:String,format:String,sizeBytes:Long):ScannedPackage{
  val stem=filename.substringBeforeLast('.')
  val tidRegex=Regex("\\[([0-9A-Fa-f]{16})\\]")
  val verRegex=Regex("\\[[vV](\\d+)\\]")
  val tidHex=tidRegex.find(stem)?.groupValues?.get(1)
  val tid=tidHex?.toULongOrNull(16)?.toLong()
  val ver=verRegex.find(stem)?.groupValues?.get(1)?.toLongOrNull()
  val clean=stem.replace(tidRegex,"").replace(verRegex,"").replace(Regex("\\s+")," ").trim().ifBlank{stem.trim()}
  val offset=if(tid!=null)(tid and 0x1FFFL) else 0L
  val kind=when{
   tid==null->"BASE"
   offset==0x0800L->"UPDATE"
   offset>=0x1000L->"DLC"
   else->"BASE"
  }
  val baseId=if(tid!=null)(tid and 0x1FFFL.inv()) else null
  return ScannedPackage(uri,stem,clean,format,sizeBytes,tid,baseId,ver,kind)
 }

 private fun scanGameLibraryFolderAsync(treeUri:Uri){
  // Compatibility entry point for existing callers; index all selected roots together.
  scanGameLibraryFoldersAsync()
 }

 private fun persistLibraryTreeReadPermission(treeUri:Uri,label:String):Boolean{
  return runCatching{
   contentResolver.takePersistableUriPermission(treeUri,Intent.FLAG_GRANT_READ_URI_PERMISSION)
   true
  }.getOrElse{error->
   showLaunchErrorDialog(
    "$label Folder Permission",
    "Android did not grant persistent read access. Re-select this folder and grant read permission so it remains available after reboot. ${error.message?:error.javaClass.simpleName}"
   )
   false
  }
 }

 private fun releaseLibraryTreeReadPermission(treeUri:Uri?){
  if(treeUri==null)return
  runCatching{
   contentResolver.releasePersistableUriPermission(
    treeUri,Intent.FLAG_GRANT_READ_URI_PERMISSION
   )
  }
 }

 private fun openLibraryFolderPicker(requestCode:Int,label:String){
  val picker=Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply{
   addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
  }
  runCatching{startActivityForResult(picker,requestCode)}.onFailure{err->
   showLaunchErrorDialog("Could Not Open $label Folder Picker",err.message?:err.javaClass.simpleName)
  }
 }

 private fun normalizeModTitleId(raw:String):String?{
  val value=raw.trim().removePrefix("0x").removePrefix("0X").uppercase(Locale.US)
  return value.takeIf{it.length==16&&it.all{ch->ch in '0'..'9'||ch in 'A'..'F'}}
 }

 private fun modFolderPrefsKey(titleId:String)="layeredfs_mod_folder_$titleId"

 private fun cheatFilePrefsKey(titleId:String)="atmosphere_cheat_file_$titleId"

 private fun openCheatFilePicker(game:GameLibraryItem){
  val titleId=normalizeModTitleId(game.titleId)
  if(titleId==null){
   showLaunchErrorDialog("Title Identity Missing","This library item has no authenticated 16-digit title ID. Scan and verify the game package first.")
   return
  }
  pendingCheatFileTitleId=titleId
  val picker=Intent(Intent.ACTION_OPEN_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE)
   type="text/plain"
   addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
  }
  runCatching{startActivityForResult(picker,9073)}.onFailure{error->
   pendingCheatFileTitleId=""
   showLaunchErrorDialog("Could Not Open Cheat File Picker",error.message?:error.javaClass.simpleName)
  }
 }

 private fun setActiveTitleCheatsPaused(game:GameLibraryItem,paused:Boolean){
  val requestedTitleId=normalizeModTitleId(game.titleId)
  val activeTitleId=activeTitleSessionTitleId
  val handle=authenticatedTitleSessionHandle
  if(requestedTitleId==null||requestedTitleId!=activeTitleId||handle<=0L){
   showLaunchErrorDialog(
    "No Matching Active Game",
    "Cheat pause controls only affect the currently running title. Launch this game first, then retry."
   )
   return
  }
  if(!NativeVulkanProbe.isLoaded){
   showLaunchErrorDialog("Native Runtime Unavailable","The Rust runtime is not loaded, so cheat controls cannot reach the active title.")
   return
  }
  runCatching{
   JSONObject(NativeVulkanProbe.setAuthenticatedTitleCheatPaused(handle,paused))
  }.onSuccess{report->
   if(report.optBoolean("ok")){
    val state=if(paused)"paused" else "resumed"
    authenticatedTitleSessionStatus.text="Atmosphère cheats $state for active title $activeTitleId."
    PeanutsLogStore.info("Atmosphère cheats $state for active title $activeTitleId")
   }else{
    showLaunchErrorDialog(
     "Cheat Control Failed",
     report.optString("stage","setCheatPaused")+" · "+report.optString("error",report.optString("status","unknown"))
    )
   }
  }.onFailure{error->
   showLaunchErrorDialog("Cheat Control Failed",error.message?:error.javaClass.simpleName)
  }
 }

 private fun clearCheatFileForGame(game:GameLibraryItem){
  val titleId=normalizeModTitleId(game.titleId)?:return
  getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
   .remove(cheatFilePrefsKey(titleId)).apply()
  if(selectedCheatFileTitleId==titleId)selectedCheatFileUri=null
  PeanutsLogStore.info("Cleared Atmosphère cheat file for title $titleId")
  refreshSwitchHome()
 }

 /**
  * Parse Atmosphère's text cheat format as 32-bit VM words.
  * Section names/comments are ignored; malformed tokens fail closed.
  */
 private fun parseAtmosphereCheatFile(uri:Uri):IntArray{
  val maximumTextBytes=2*1024*1024
  val text=contentResolver.openInputStream(uri)?.use{input->
   val output=ByteArrayOutputStream()
   val buffer=ByteArray(8192)
   var total=0
   while(true){
    val count=input.read(buffer)
    if(count<0)break
    total+=count
    if(total>maximumTextBytes)throw IllegalStateException("Atmosphère cheat file exceeds 2 MiB")
    output.write(buffer,0,count)
   }
   String(output.toByteArray(),Charsets.UTF_8)
  }?:throw IllegalStateException("Could not read the selected Atmosphère cheat file")
  val words=ArrayList<Int>()
  text.lineSequence().forEachIndexed{lineIndex,line->
   val clean=line.substringBefore("//").substringBefore('#').substringBefore(';').trim()
   if(clean.isEmpty()||(clean.startsWith("[")&&clean.endsWith("]")))return@forEachIndexed
   val tokens=clean.split(Regex("\\s+"))
   for(token in tokens){
    if(!token.matches(Regex("[0-9A-Fa-f]{8}"))){
     throw IllegalStateException("Invalid cheat opcode word at line ${lineIndex+1}: '$token'")
    }
    if(words.size>=16*1024)throw IllegalStateException("Atmosphère cheat program exceeds 16,384 words")
    words.add(token.toLong(16).toInt())
   }
  }
  if(words.isEmpty())throw IllegalStateException("No Atmosphère cheat opcode words were found")
  return words.toIntArray()
 }

 private fun openModFolderPicker(game:GameLibraryItem){
  val titleId=normalizeModTitleId(game.titleId)
  if(titleId==null){
   showLaunchErrorDialog("Title Identity Missing","This library item has no authenticated 16-digit title ID. Scan and verify the game package first.")
   return
  }
  pendingModFolderTitleId=titleId
  val picker=Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply{
   addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
  }
  runCatching{startActivityForResult(picker,9072)}.onFailure{error->
   pendingModFolderTitleId=""
   showLaunchErrorDialog("Could Not Open Mods Folder Picker",error.message?:error.javaClass.simpleName)
  }
 }

 private fun clearModFolderForGame(game:GameLibraryItem){
  val titleId=normalizeModTitleId(game.titleId)?:return
  getSharedPreferences(PACKAGE_SELECTION_PREFS,MODE_PRIVATE).edit()
   .remove(modFolderPrefsKey(titleId)).apply()
  if(selectedModFolderTitleId==titleId)selectedModFolderUri=null
  java.io.File(java.io.File(filesDir,"layeredfs-mods"),titleId).deleteRecursively()
  PeanutsLogStore.info("Cleared LayeredFS mods for title $titleId")
  refreshSwitchHome()
 }

 /**
  * Copy the selected SAF RomFS directory into bounded app-private staging.
  * The native Rust LayeredFS reader receives a stable filesystem path, never
  * a provider URI or file descriptor whose lifetime could expire mid-session.
  */
 private fun stageLayeredFsModDirectory(treeUri:Uri,titleId:String):java.io.File{
  val parent=java.io.File(filesDir,"layeredfs-mods")
  if(!parent.exists()&&!parent.mkdirs())throw IllegalStateException("Could not create private LayeredFS staging directory")
  val target=java.io.File(parent,titleId)
  val staging=java.io.File(parent,".$titleId.staging")
  staging.deleteRecursively()
  if(!staging.mkdirs())throw IllegalStateException("Could not create temporary LayeredFS mod staging directory")
  var fileCount=0
  var totalBytes=0L
  val maximumFiles=20000
  val maximumBytes=2L*1024L*1024L*1024L
  val projection=arrayOf(
   DocumentsContract.Document.COLUMN_DOCUMENT_ID,
   DocumentsContract.Document.COLUMN_DISPLAY_NAME,
   DocumentsContract.Document.COLUMN_SIZE,
   DocumentsContract.Document.COLUMN_MIME_TYPE,
  )
  fun safeChild(parentDir:java.io.File,name:String):java.io.File{
   if(name.isBlank()||name=="."||name==".."||name.contains('/')||name.contains('\\')||name.indexOf('\u0000')>=0){
    throw IllegalStateException("Invalid filename in selected mod folder")
   }
   val child=java.io.File(parentDir,name)
   val root=staging.canonicalFile.toPath()
   if(!child.canonicalFile.toPath().startsWith(root))throw IllegalStateException("LayeredFS folder escaped its staging root")
   return child
  }
  fun copyDirectory(documentId:String,destination:java.io.File,depth:Int){
   if(depth>32)throw IllegalStateException("LayeredFS mod folder nesting exceeds 32 levels")
   if(!destination.exists()&&!destination.mkdirs())throw IllegalStateException("Could not create mod subdirectory")
   val childUri=DocumentsContract.buildChildDocumentsUriUsingTree(treeUri,documentId)
   val cursor=contentResolver.query(childUri,projection,null,null,null)
    ?:throw IllegalStateException("Could not enumerate a selected mod directory")
   cursor.use{rows->
    while(rows.moveToNext()){
     val childId=rows.getString(0)?:continue
     val name=rows.getString(1)?:continue
     val mime=rows.getString(3).orEmpty()
     val output=safeChild(destination,name)
     if(mime==DocumentsContract.Document.MIME_TYPE_DIR){
      copyDirectory(childId,output,depth+1)
     }else{
      fileCount++
      if(fileCount>maximumFiles)throw IllegalStateException("LayeredFS mod has more than $maximumFiles files")
      val advertised=if(rows.isNull(2))-1L else rows.getLong(2)
      if(advertised>512L*1024L*1024L)throw IllegalStateException("A LayeredFS mod file exceeds 512 MiB")
      val documentUri=DocumentsContract.buildDocumentUriUsingTree(treeUri,childId)
      val input=contentResolver.openInputStream(documentUri)
       ?:throw IllegalStateException("Could not read mod file '$name'")
      input.use{source->
       java.io.FileOutputStream(output).use{sink->
        val buffer=ByteArray(64*1024)
        while(true){
         val count=source.read(buffer)
         if(count<0)break
         totalBytes+=count
         if(totalBytes>maximumBytes)throw IllegalStateException("LayeredFS mod exceeds the 2 GiB staging limit")
         sink.write(buffer,0,count)
        }
        sink.fd.sync()
       }
      }
      if(advertised>=0&&output.length()!=advertised){
       throw IllegalStateException("Mod file '$name' changed while staging (expected $advertised bytes, received ${output.length()})")
      }
     }
    }
   }
  }
  try{
   val rootId=DocumentsContract.getTreeDocumentId(treeUri)
   copyDirectory(rootId,staging,0)
   if(fileCount==0)throw IllegalStateException("The selected mod folder contains no files")
   val existingBackup=java.io.File(parent,".$titleId.previous")
   existingBackup.deleteRecursively()
   if(target.exists()&&!target.renameTo(existingBackup)){
    throw IllegalStateException("Could not rotate the previous LayeredFS mod cache")
   }
   if(!staging.renameTo(target)){
    if(existingBackup.exists())existingBackup.renameTo(target)
    throw IllegalStateException("Could not publish the staged LayeredFS mod folder")
   }
   existingBackup.deleteRecursively()
   PeanutsLogStore.info("Staged $fileCount LayeredFS files ($totalBytes bytes) for $titleId")
   return target
  }catch(error:Exception){
   staging.deleteRecursively()
   throw error
  }
 }

 private fun restoreLibraryTreeUri(prefs:android.content.SharedPreferences,key:String):Uri?{
  val saved=prefs.getString(key,null)?:return null
  val uri=Uri.parse(saved)
  return if(contentResolver.persistedUriPermissions.any{it.uri==uri&&it.isReadPermission})uri else{
   prefs.edit().remove(key).apply()
   null
  }
 }

 private fun scanGameLibraryFoldersAsync(){
  thread(name="Peanuts-Scan-Library"){
   AndroidCpuAffinity.bindEfficiencyThread()
   val raw=mutableListOf<ScannedPackage>()
   val controlByBase=LinkedHashMap<Long,ScannedControlPresentation>()
   val sources=listOfNotNull(
    gameLibraryTreeUri?.let{it to "GAMES"},
    updateLibraryTreeUri?.let{it to "UPDATES"},
    dlcLibraryTreeUri?.let{it to "DLC"},
   )
   val folderLabels=mutableListOf<String>()
   var unverifiedPackages=0
   var folderRoleMismatches=0
   val keysUriSnapshot=selectedHeaderKeysUri
   val titleKeysUriSnapshot=selectedTitleKeysUri
   var prodKeys:ByteArray?=null
   var titleKeys:ByteArray?=null
   try{
    prodKeys=keysUriSnapshot?.let{runCatching{readBoundedKeyDocument(it,1024*1024)}.getOrNull()}
    titleKeys=titleKeysUriSnapshot?.let{runCatching{readBoundedKeyDocument(it,1024*1024)}.getOrNull()}
    sources.forEach{(treeUri,role)->
     val label=treeUri.lastPathSegment?.substringAfterLast(':').orEmpty().ifBlank{role.lowercase(Locale.US)}
     folderLabels+="$role: $label"
     runCatching{
      val rootId=DocumentsContract.getTreeDocumentId(treeUri)
      val childrenUri=DocumentsContract.buildChildDocumentsUriUsingTree(treeUri,rootId)
      val proj=arrayOf(
       DocumentsContract.Document.COLUMN_DOCUMENT_ID,
       DocumentsContract.Document.COLUMN_DISPLAY_NAME,
       DocumentsContract.Document.COLUMN_SIZE,
       DocumentsContract.Document.COLUMN_MIME_TYPE,
      )
      contentResolver.query(childrenUri,proj,null,null,null)?.use{cursor->
       while(cursor.moveToNext()){
        val docId=cursor.getString(0)?:continue
        val name=cursor.getString(1)?:continue
        val size=if(cursor.isNull(2))0L else cursor.getLong(2)
        val lower=name.lowercase(Locale.US)
        if(!lower.endsWith(".nsp")&&!lower.endsWith(".xci"))continue
        val docUri=DocumentsContract.buildDocumentUriUsingTree(treeUri,docId)
        val fmt=if(lower.endsWith(".xci"))"XCI" else "NSP"
        val parsedName=parseTitlePackageMeta(docUri.toString(),name,fmt,size)
        val keys=prodKeys
        if(!NativeVulkanProbe.isLoaded||keys==null){
         unverifiedPackages++
         raw+=parsedName.copy(titleId=null,baseId=null,version=null,kind="UNVERIFIED")
         continue
        }
        val report=runCatching{
         contentResolver.openFileDescriptor(docUri,"r")?.use{descriptor->
          val json=if(fmt=="XCI"){
           NativeVulkanProbe.inspectVerifiedCnmtFromXci(descriptor.fd,keys,titleKeys)
          }else{
           NativeVulkanProbe.inspectVerifiedCnmtFromPfs0(descriptor.fd,keys,titleKeys)
          }
          JSONObject(json)
         }?:JSONObject().put("ok",false).put("stage","documentOpen")
        }.getOrElse{JSONObject().put("ok",false).put("stage","cnmtInspection").put("error",it.javaClass.simpleName)}
        if(!report.optBoolean("ok")){
         unverifiedPackages++
         PeanutsLogStore.info("Package metadata not accepted: $name (${report.optString("stage")}, ${report.optInt("errorCode")})")
         raw+=parsedName.copy(titleId=null,baseId=null,version=null,kind="UNVERIFIED")
         continue
        }
        val kind=report.optString("kind").uppercase(Locale.US)
        val expectedKind=when(role){"UPDATES"->"UPDATE";"DLC"->"DLC";else->"BASE"}
        if(kind!=expectedKind){
         folderRoleMismatches++
         PeanutsLogStore.info("Rejected $name: binary CNMT type $kind does not belong in the $role folder")
         raw+=parsedName.copy(titleId=null,baseId=null,version=null,kind="WRONG_FOLDER")
         continue
        }
        val titleId=report.optString("titleId").toULongOrNull(16)?.toLong()
        val baseId=report.optString("baseApplicationId").toULongOrNull(16)?.toLong()
        val version=if(report.has("version"))report.optLong("version") else null
        if(titleId==null||baseId==null||baseId==0L||version==null){
         unverifiedPackages++
         raw+=parsedName.copy(titleId=null,baseId=null,version=null,kind="UNVERIFIED")
         continue
        }
        if(role=="GAMES"&&kind=="BASE"){
         val control=runCatching{
          contentResolver.openFileDescriptor(docUri,"r")?.use{controlDescriptor->
           if(fmt=="XCI"){
            NativeVulkanProbe.extractControlMetadataFromXci(
             controlDescriptor.fd,keys,titleKeys,intArrayOf(0)
            )
           }else{
            NativeVulkanProbe.extractControlMetadataFromPfs0(
             controlDescriptor.fd,keys,titleKeys,intArrayOf(0)
            )
           }
          }
         }.getOrNull()
         if(control?.getBoolean("ok",false)==true){
          val controlTitleId=control.getLong("titleId")
          if(controlTitleId==baseId){
           val iconBytes=control.getByteArray("iconBytes")
           val iconFile=if(iconBytes!=null&&iconBytes.isNotEmpty()){
            runCatching{
             GameLibraryStore.saveIcon(
              applicationContext,controlTitleId,control.getInt("titleVersion"),iconBytes
             )
            }.getOrDefault("")
           }else ""
           controlByBase[baseId]=ScannedControlPresentation(
            title=control.getString("title").orEmpty(),
            publisher=control.getString("publisher").orEmpty(),
            displayVersion=control.getString("displayVersion").orEmpty(),
            iconFileName=iconFile,
           )
          }else{
           PeanutsLogStore.warn("Ignored Control metadata with mismatched title identity for $name")
          }
         }else{
          PeanutsLogStore.info("Control NACP/icon metadata unavailable for $name")
         }
        }
        raw+=parsedName.copy(titleId=titleId,baseId=baseId,version=version,kind=kind)
       }
      }
     }.onFailure{err->PeanutsLogStore.error("Failed scanning $role library folder $treeUri",err)}
    }
   }finally{
    prodKeys?.let{java.util.Arrays.fill(it,0.toByte())}
    titleKeys?.let{java.util.Arrays.fill(it,0.toByte())}
   }
   val bases=LinkedHashMap<Long,ScannedPackage>()
   val standalone=mutableListOf<ScannedPackage>()
   val updatesByBase=mutableMapOf<Long,MutableList<ScannedPackage>>()
   val dlcByBase=mutableMapOf<Long,MutableList<ScannedPackage>>()
   var orphanedUpdates=0
   var orphanedDlc=0
   raw.forEach{pkg->
    when(pkg.kind){
     "BASE"->{val bid=pkg.baseId;if(bid!=null){if(!bases.containsKey(bid))bases[bid]=pkg}else standalone+=pkg}
     "UPDATE"->{val bid=pkg.baseId;if(bid!=null)updatesByBase.getOrPut(bid){mutableListOf()}+=pkg else orphanedUpdates++}
     "DLC"->{val bid=pkg.baseId;if(bid!=null)dlcByBase.getOrPut(bid){mutableListOf()}+=pkg else orphanedDlc++}
     "UNVERIFIED","WRONG_FOLDER"->standalone+=pkg
    }
   }
   val grouped=mutableListOf<GameLibraryItem>()
   var totalUpdates=0
   var totalDlc=0
   bases.forEach{(bid,base)->
    val upds=updatesByBase[bid].orEmpty().groupBy{it.version?:0L}.values.map{it.maxBy{pkg->pkg.sizeBytes}}.sortedBy{it.version?:0L}
    val dlcs=dlcByBase[bid].orEmpty().groupBy{it.titleId}.values.map{it.maxBy{pkg->pkg.version?:0L}}.sortedBy{it.titleId?:0L}
    totalUpdates+=upds.size
    totalDlc+=dlcs.size
    val latestVer=upds.lastOrNull()?.version?.let{formatCnmtVersion(it)}.orEmpty()
    val mountableUpdates=upds.filter{
     it.format=="NSP"||it.format=="PFS0"||(base.format=="XCI"&&it.format=="XCI")
    }
    val latestMountableUpdate=mountableUpdates.maxByOrNull{it.version?:Long.MIN_VALUE}
    val updateOptions=mountableUpdates.mapNotNull{candidate->
     val candidateVersion=candidate.version?:return@mapNotNull null
     GameUpdateOption(candidate.uri,candidateVersion,formatCnmtVersion(candidateVersion))
    }.sortedBy{it.version}
    val mountableDlcPackages=dlcs.filter{it.format=="NSP"||it.format=="PFS0"}
    val control=controlByBase[bid]
    grouped+=GameLibraryItem(
     uri=base.uri,
     displayName=control?.title?.takeIf{it.isNotBlank()}?:base.cleanName,
     format=base.format,sizeBytes=base.sizeBytes,
     fromFolder=true,titleId=base.titleId?.toULong()?.toString(16)?.uppercase(Locale.US)?.padStart(16,'0').orEmpty(),
     versionTag=base.version?.let{formatCnmtVersion(it)}.orEmpty(),updateCount=upds.size,
     latestUpdateLabel=latestVer,dlcCount=dlcs.size,
     publisher=control?.publisher.orEmpty(),
     displayVersion=control?.displayVersion.orEmpty(),
     iconFileName=control?.iconFileName.orEmpty(),
     latestUpdateUri=latestMountableUpdate?.uri.orEmpty(),
     updateOptions=updateOptions,
     dlcPackageUris=mountableDlcPackages.map{it.uri},
    )
   }
   updatesByBase.keys.filter{!bases.containsKey(it)}.forEach{baseId->
    val orphaned=updatesByBase[baseId].orEmpty()
    orphanedUpdates+=orphaned.size
    orphaned.forEach{standalone+=it.copy(kind="ORPHAN_UPDATE")}
   }
   dlcByBase.keys.filter{!bases.containsKey(it)}.forEach{baseId->
    val orphaned=dlcByBase[baseId].orEmpty()
    orphanedDlc+=orphaned.size
    orphaned.forEach{standalone+=it.copy(kind="ORPHAN_DLC")}
   }
   standalone.forEach{pkg->
    val diagnostic=when(pkg.kind){
     "UNVERIFIED"->"UNVERIFIED"
     "WRONG_FOLDER"->"WRONG FOLDER"
     "ORPHAN_UPDATE"->"ORPHAN UPDATE"
     "ORPHAN_DLC"->"ORPHAN DLC"
     else->"VERIFIED"
    }
    grouped+=GameLibraryItem(
     uri=pkg.uri,displayName=pkg.cleanName,format=pkg.format,
     sizeBytes=pkg.sizeBytes,fromFolder=true,verificationStatus=diagnostic
    )
   }
   val deduped=LinkedHashMap<String,GameLibraryItem>()
   grouped.sortedBy{it.displayName.lowercase(Locale.US)}.forEach{item->
    val sig="${item.displayName.lowercase(Locale.US)}|${item.format}|${item.sizeBytes}"
    if(!deduped.containsKey(sig))deduped[sig]=item
   }
   val found=deduped.values.toList()
   runCatching{GameLibraryStore.save(applicationContext,found)}
    .onFailure{PeanutsLogStore.warn("Could not persist game library index: ${it.javaClass.simpleName}")}
   updatesDlcSummary=buildString{
    append("Indexed: $totalUpdates verified update version(s), $totalDlc distinct verified DLC title(s)")
    if(orphanedUpdates>0||orphanedDlc>0)append(" · unpaired: $orphanedUpdates update(s), $orphanedDlc DLC package(s)")
    if(unverifiedPackages>0)append(" · $unverifiedPackages package(s) need valid keys or verified CNMT metadata")
    if(folderRoleMismatches>0)append(" · rejected $folderRoleMismatches package(s) in the wrong folder")
    if(folderLabels.isNotEmpty())append("\nFolders: ${folderLabels.joinToString(" · ")}")
    append("\nIdentity, content type, parent Application ID and version are read from authenticated binary CNMT, not filenames.")
    append("\nMounting status: authenticated NSP/PFS0 and XCI secure-partition bases can mount verified NSP/PFS0 updates through BKTR; verified DLC packages are authenticated and attached to the title AOC namespace.")
   }
   gameFolderLabel=gameLibraryTreeUri?.let{uri->"Games: "+(uri.lastPathSegment?.substringAfterLast(':')?: "Selected Folder")}.orEmpty()
   folderGames=found
   PeanutsLogStore.info("Scanned ${sources.size} library roots: ${found.size} base/diagnostic entries, $totalUpdates updates, $totalDlc DLC, $unverifiedPackages unverified, $folderRoleMismatches wrong-folder")
   runOnUiThread{refreshSwitchHome()}
  }
 }

 private fun formatCnmtVersion(version:Long):String{
  val major=(version ushr 26) and 0x3f
  val minor=(version ushr 20) and 0x3f
  val micro=(version ushr 16) and 0x0f
  return "v$major.$minor.$micro"
 }
 private fun buildCurrentGamesList():List<GameLibraryItem>{
  val byUri=LinkedHashSet<String>()
  val bySignature=LinkedHashSet<String>()
  val result=mutableListOf<GameLibraryItem>()
  fun addUnique(item:GameLibraryItem){
   val sig="${item.displayName.lowercase(Locale.US)}|${item.format.uppercase(Locale.US)}|${item.sizeBytes}"
   if(byUri.contains(item.uri)||bySignature.contains(sig))return
   byUri+=item.uri
   bySignature+=sig
   result+=item
  }
  folderGames.forEach{addUnique(it)}
  selectedPackageUri?.let{uri->
   val fmt=if(selectedPackageFormat=="PFS0")"NSP" else selectedPackageFormat.uppercase(Locale.US)
   val safeFmt=if(fmt=="UNKNOWN")"NSP" else fmt
   addUnique(
    GameLibraryItem(
     uri=uri.toString(),
     displayName=selectedPackageDisplayName.substringBeforeLast('.').ifBlank{"Selected Title"},
     format=safeFmt,
     sizeBytes=selectedPackageSizeBytes,
     fromFolder=false,
     verificationStatus="UNVERIFIED",
    )
   )
  }
  return result
 }

 private fun buildRequiredFilesSummary():String=buildString{
  appendLine("Game Folder: ${if(gameFolderLabel.isBlank())"MISSING" else gameFolderLabel}")
  appendLine("Single Package: ${if(selectedPackageUri==null)"MISSING" else "$selectedPackageDisplayName ($selectedPackageFormat)"}")
  appendLine("prod.keys: ${if(selectedHeaderKeysUri==null)"MISSING" else "LOADED (URI persisted; raw keys wiped)"}")
  appendLine("title.keys: ${if(selectedTitleKeysUri==null)"OPTIONAL / NOT SET" else "LOADED"}")
  appendLine("Turnip Driver: ${if(selectedTurnipLibraryName.isBlank())"System Vulkan" else selectedTurnipLibraryName}")
  appendLine("Updates & DLC: ${updatesDlcSummary.replace('\n',' ')}")
  appendLine("Firmware / Shared Fonts: NOT LOADED (pure-Rust core synthesizes system version 17.0.0)")
 }

 private fun showLaunchErrorDialog(title:String,message:String){
  if(isFinishing||isDestroyed)return
  AlertDialog.Builder(this)
   .setTitle(title)
   .setMessage(message)
   .setPositiveButton("Open Settings"){_,_->switchHomeView?.showOverlay(org.peanuts.atmosphere.ui.OverlayMode.SETTINGS)}
   .setNeutralButton("Export Logs"){_,_->beginExportLogs()}
   .setNegativeButton("Close",null)
   .show()
 }

 private fun beginExportLogs(){
  val stamp=SimpleDateFormat("yyyyMMdd-HHmmss",Locale.US).format(Date())
  val intent=Intent(Intent.ACTION_CREATE_DOCUMENT).apply{
   addCategory(Intent.CATEGORY_OPENABLE)
   type="text/plain"
   putExtra(Intent.EXTRA_TITLE,"peanuts-a059-logs-$stamp.log")
  }
  runCatching{startActivityForResult(intent,9069)}.onFailure{err->
   exportLogStatus="Could not open file saver: ${err.message ?: err.javaClass.simpleName}"
   refreshSwitchHome()
  }
 }

 companion object {
  private const val PACKAGE_SELECTION_PREFS="peanuts.package-selection"
  private const val PACKAGE_SELECTION_URI_KEY="selected_document_uri"
  private const val HEADER_KEY_URI_KEY="selected_header_keys_document_uri"
  private const val TITLE_KEY_URI_KEY="selected_title_keys_document_uri"
  private const val GAME_FOLDER_URI_KEY="selected_game_folder_tree_uri"
  private const val UPDATE_FOLDER_URI_KEY="selected_update_folder_tree_uri"
  private const val DLC_FOLDER_URI_KEY="selected_dlc_folder_tree_uri"
  private const val TURNIP_LIB_NAME_KEY="selected_turnip_library_name"
  private const val PACKAGE_PERMISSION_TEST_KEY="permission_revocation_test_pending"
  private const val PHASE091K_STATE_KEY="peanuts.phase091k.state"
  private const val PHASE091L_PREFS="peanuts.phase091l.process"
  private const val PHASE091L_STATE_KEY="checkpoint"
  private const val PHASE091L_REPORT_KEY="report"
  private const val PHASE091M_PREFS="peanuts.phase091m.process"
  private const val PHASE091M_STATE_KEY="checkpoint"
  private const val PHASE091M_REPORT_KEY="report"
  private const val PHASE093G_PREFS="peanuts.phase093g.activity-destroy-negative"
  private const val PHASE093H_PREFS="peanuts.phase093h.process-death-lifecycle"
  private const val PHASE093H_CHECKPOINT_KEY="checkpoint"
  private const val PHASE093H_REPORT_KEY="report"
  private const val PHASE093G_REPORT_KEY="report"
  private const val PHASE093G_PENDING_KEY="pending"
  private const val PHASE093G_RUN_ID_KEY="run_id"
  private val PROCESS_INSTANCE_TOKEN=UUID.randomUUID().toString()
  @Volatile private var phase091kProcessState:Bundle?=null
 }
}
