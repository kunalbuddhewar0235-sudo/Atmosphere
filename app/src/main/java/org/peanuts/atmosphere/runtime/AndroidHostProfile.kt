package org.peanuts.atmosphere.runtime

import android.app.ActivityManager
import android.content.Context
import android.os.Build

data class AndroidHostProfile(
    val manufacturer: String,
    val model: String,
    val androidRelease: String,
    val apiLevel: Int,
    val supportedAbis: List<String>,
    val memoryClassMb: Int,
    val largeMemoryClassMb: Int,
    val lowRamDevice: Boolean,
    val totalSystemMemoryMb: Long,
    val availableSystemMemoryMb: Long,
    val memoryThresholdMb: Long,
    val lowMemory: Boolean
) {
    companion object {
        fun collect(context: Context): AndroidHostProfile {
            val activityManager = context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val memoryInfo = ActivityManager.MemoryInfo()
            activityManager.getMemoryInfo(memoryInfo)
            val mebibyte = 1024L * 1024L
            return AndroidHostProfile(
                manufacturer = Build.MANUFACTURER.orEmpty(),
                model = Build.MODEL.orEmpty(),
                androidRelease = Build.VERSION.RELEASE.orEmpty(),
                apiLevel = Build.VERSION.SDK_INT,
                supportedAbis = Build.SUPPORTED_ABIS.toList(),
                memoryClassMb = activityManager.memoryClass,
                largeMemoryClassMb = activityManager.largeMemoryClass,
                lowRamDevice = activityManager.isLowRamDevice,
                totalSystemMemoryMb = memoryInfo.totalMem / mebibyte,
                availableSystemMemoryMb = memoryInfo.availMem / mebibyte,
                memoryThresholdMb = memoryInfo.threshold / mebibyte,
                lowMemory = memoryInfo.lowMemory
            )
        }
    }
}
