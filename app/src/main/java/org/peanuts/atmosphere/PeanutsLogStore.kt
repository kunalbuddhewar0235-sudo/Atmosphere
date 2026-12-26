package org.peanuts.atmosphere

import android.content.Context
import android.app.ActivityManager
import android.os.Build
import android.util.Log
import org.peanuts.atmosphere.graphics.NativeVulkanProbe
import java.io.File
import java.text.SimpleDateFormat
import java.util.ArrayDeque
import java.util.Date
import java.util.Locale

/**
 * Process-wide structured log ring buffer and crash-trace persistence for
 * Peanuts Atmosphere. Mirrors key events to Logcat and generates a single
 * exportable `.log` file combining device/driver info, runtime/shell logs,
 * crash traces, and the latest "Run All Tests" breakdown.
 */
object PeanutsLogStore {
    private const val TAG = "PeanutsApp"
    private const val MAX_LINES = 600
    private const val CRASH_FILE_NAME = "last_crash.log"

    private val lock = Any()
    private val lines = ArrayDeque<String>(MAX_LINES)
    private val timeFormat = SimpleDateFormat("yyyy-MM-dd HH:mm:ss.SSS", Locale.US)
    @Volatile private var crashHandlerInstalled = false
    @Volatile private var appFilesDir: File? = null

    fun installCrashHandler(context: Context) {
        appFilesDir = context.applicationContext.filesDir
        if (crashHandlerInstalled) return
        crashHandlerInstalled = true
        val previous = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, error ->
            val trace = Log.getStackTraceString(error)
            val entry = "UNCAUGHT EXCEPTION on thread=${thread.name}:\n$trace"
            error(entry)
            runCatching {
                val dir = File(appFilesDir ?: context.filesDir, "logs")
                dir.mkdirs()
                val crashText = "[${now()}] $entry\n"
                val crashLimit = dynamicCrashBufferBytes(context)
                File(dir, CRASH_FILE_NAME).writeText(boundedUtf8Tail(crashText, crashLimit))
            }
            previous?.uncaughtException(thread, error)
        }
    }

    private fun now(): String = synchronized(timeFormat) { timeFormat.format(Date()) }

    private const val MIN_CRASH_BUFFER_BYTES = 64 * 1024
    private const val MAX_CRASH_BUFFER_BYTES = 512 * 1024

    private fun dynamicCrashBufferBytes(context: Context): Int {
        val manager = context.getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager
            ?: return MIN_CRASH_BUFFER_BYTES
        val memory = ActivityManager.MemoryInfo()
        return runCatching {
            manager.getMemoryInfo(memory)
            if (memory.lowMemory) return@runCatching MIN_CRASH_BUFFER_BYTES
            val safeAvailable = (memory.availMem - memory.threshold).coerceAtLeast(0L)
            (safeAvailable / 2048L).toInt().coerceIn(MIN_CRASH_BUFFER_BYTES, MAX_CRASH_BUFFER_BYTES)
        }.getOrDefault(MIN_CRASH_BUFFER_BYTES)
    }

    private fun boundedUtf8Tail(text: String, maximumBytes: Int): String {
        val bytes = text.toByteArray(Charsets.UTF_8)
        if (bytes.size <= maximumBytes) return text
        var start = bytes.size - maximumBytes
        while (start < bytes.size && (bytes[start].toInt() and 0xC0) == 0x80) start++
        return "[crash trace truncated to the last $maximumBytes UTF-8 bytes]\\n" +
            String(bytes, start, bytes.size - start, Charsets.UTF_8)
    }

    fun info(message: String) {
        append("I", message)
        Log.i(TAG, message)
    }

    fun warn(message: String) {
        append("W", message)
        Log.w(TAG, message)
    }

    fun error(message: String, throwable: Throwable? = null) {
        val full = if (throwable != null) {
            "$message\n${Log.getStackTraceString(throwable)}"
        } else {
            message
        }
        append("E", full)
        Log.e(TAG, full)
    }

    private fun append(level: String, message: String) {
        val line = "[${now()}] [$level] $message"
        synchronized(lock) {
            while (lines.size >= MAX_LINES) {
                lines.removeFirst()
            }
            lines.addLast(line)
        }
    }

    fun readLastCrashLog(context: Context): String {
        val file = File(File(context.filesDir, "logs"), CRASH_FILE_NAME)
        return if (file.exists()) runCatching { file.readText() }.getOrDefault("") else ""
    }

    fun clearLastCrashLog(context: Context) {
        val file = File(File(context.filesDir, "logs"), CRASH_FILE_NAME)
        if (file.exists()) runCatching { file.delete() }
    }

    fun readLastRustCrashLog(context: Context): String {
        val file = File(File(context.filesDir, "logs"), "last_rust_crash.log")
        return if (file.isFile && file.length() in 1..MAX_CRASH_BUFFER_BYTES.toLong()) {
            runCatching { file.readText(Charsets.UTF_8) }.getOrDefault("")
        } else ""
    }

    fun clearLastRustCrashLog(context: Context) {
        val file = File(File(context.filesDir, "logs"), "last_rust_crash.log")
        if (file.exists()) runCatching { file.delete() }
    }

    fun snapshotAppLogs(): String = synchronized(lock) { lines.joinToString("\n") }

    fun gameModeLabel(context: Context): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return "UNSUPPORTED (API < 31)"
        return runCatching {
            val gm = context.getSystemService(android.app.GameManager::class.java)
            when (gm?.gameMode) {
                android.app.GameManager.GAME_MODE_PERFORMANCE -> "PERFORMANCE"
                android.app.GameManager.GAME_MODE_BATTERY -> "BATTERY"
                android.app.GameManager.GAME_MODE_STANDARD -> "STANDARD"
                else -> "UNSUPPORTED"
            }
        }.getOrElse { "ERROR (${it.message ?: "unknown"})" }
    }

    fun buildStructuredExport(
        context: Context,
        deviceSummary: String,
        requiredFilesSummary: String,
        latestTestReportJson: String,
        latestTestSummaryText: String,
        refreshRateHz: Int,
        displaySize: String,
        turnipName: String,
        audioMuted: Boolean,
        touchControlsEnabled: Boolean,
    ): String = buildString(16384) {
        appendLine("======================================================================")
        appendLine("Peanuts Atmosphere — Diagnostic & Runtime Log Export")
        appendLine("Exported: ${now()}")
        appendLine("App Version: ${BuildConfig.VERSION_NAME} (code ${BuildConfig.VERSION_CODE})")
        appendLine("======================================================================")
        appendLine()
        appendLine("[DEVICE & OS]")
        appendLine("Manufacturer / Model: ${Build.MANUFACTURER} / ${Build.MODEL} (${Build.DEVICE})")
        appendLine("Hardware / Board / SoC: ${Build.HARDWARE} / ${Build.BOARD}")
        appendLine("Android: ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT})")
        appendLine("Supported ABIs: ${Build.SUPPORTED_ABIS.joinToString()}")
        appendLine("Display: $displaySize @ ${refreshRateHz} Hz (Viewport: 16:9 Aspect Fit)")
        val cpuClusters = runCatching {
            val n = Runtime.getRuntime().availableProcessors()
            (0 until n).mapNotNull { i ->
                val f = File("/sys/devices/system/cpu/cpu$i/cpufreq/cpuinfo_max_freq")
                if (f.canRead()) "cpu$i=${f.readText().trim().toLongOrNull()?.div(1000) ?: 0}MHz" else null
            }.joinToString(", ")
        }.getOrDefault("")
        if (cpuClusters.isNotBlank()) {
            appendLine("CPU Cores (${Runtime.getRuntime().availableProcessors()}): $cpuClusters")
        }
        val modeSummary = runCatching {
            val wm = context.getSystemService(Context.WINDOW_SERVICE) as? android.view.WindowManager
            @Suppress("DEPRECATION")
            val d = wm?.defaultDisplay
            d?.supportedModes?.joinToString(", ") {
                "${it.physicalWidth}x${it.physicalHeight}@${"%.0f".format(Locale.US, it.refreshRate)}Hz"
            }.orEmpty()
        }.getOrDefault("")
        if (modeSummary.isNotBlank()) {
            appendLine("Supported Display Modes: $modeSummary")
        }
        appendLine("Android Game Mode: ${gameModeLabel(context)}")
        appendLine("Audio Muted Pref: $audioMuted | On-Screen Touch Controls Pref: $touchControlsEnabled")
        appendLine(deviceSummary)
        appendLine()
        appendLine("[GRAPHICS BACKEND & RUST CORE]")
        appendLine("Selected Driver: ${if (turnipName.isBlank()) "System Vulkan" else "Turnip ($turnipName)"}")
        if (NativeVulkanProbe.isLoaded) {
            appendLine("Rust Core Status: ${runCatching { NativeVulkanProbe.getRustCoreStatus() }.getOrElse { it.message ?: "error" }}")
            appendLine("Vulkan Query (System): ${runCatching { NativeVulkanProbe.run() }.getOrElse { it.message ?: "error" }}")
            if (turnipName.isNotBlank()) {
                val activeDir = File(context.filesDir, "turnip/active").absolutePath
                val hookDir = context.applicationInfo.nativeLibraryDir
                val turnipProbe = runCatching { NativeVulkanProbe.queryCustomTurnip(activeDir, hookDir) }
                    .getOrElse { it.message ?: "error" }
                appendLine("Turnip Driver Probe: $turnipProbe")
            }
            appendLine("Rust Shell Runtime Status: ${runCatching { NativeVulkanProbe.getRustShellStatus() }.getOrElse { it.message ?: "error" }}")
        } else {
            appendLine("Native Library: NOT LOADED (${NativeVulkanProbe.loadFailure ?: "unknown"})")
        }
        appendLine()
        appendLine("[REQUIRED FILES STATUS]")
        appendLine(requiredFilesSummary)
        appendLine()
        appendLine("[GAMEPLAY READINESS CHECK (ALL-IN-ONE)]")
        appendLine(latestTestSummaryText.ifBlank { "Not run in this session yet." })
        if (latestTestReportJson.isNotBlank()) {
            appendLine()
            appendLine("--- Full Test Report JSON ---")
            appendLine(latestTestReportJson)
        }
        appendLine()
        val lastCrash = readLastCrashLog(context)
        if (lastCrash.isNotBlank()) {
            appendLine("[PREVIOUS ANDROID UNCAUGHT CRASH TRACE]")
            appendLine(lastCrash)
            appendLine()
        }
        val lastRustCrash = readLastRustCrashLog(context)
        if (lastRustCrash.isNotBlank()) {
            appendLine("[PREVIOUS RUST NATIVEACTIVITY PANIC TRACE]")
            appendLine(lastRustCrash)
            appendLine()
        }
        appendLine("[RUST NATIVEACTIVITY SHELL LOGS]")
        val shellLogs = if (NativeVulkanProbe.isLoaded) {
            runCatching { NativeVulkanProbe.getRustShellLogs() }.getOrElse { "Failed reading shell logs: ${it.message}" }
        } else {
            "(native library not loaded)"
        }
        appendLine(shellLogs.ifBlank { "(no Rust shell logs recorded yet)" })
        appendLine()
        appendLine("[ANDROID APP RUNTIME LOGS]")
        appendLine(snapshotAppLogs().ifBlank { "(empty)" })
    }
}
