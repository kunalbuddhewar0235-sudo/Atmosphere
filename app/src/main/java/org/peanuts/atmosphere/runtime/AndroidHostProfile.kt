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
    // Android memoryClass values describe the app's managed Java heap class,
    // not total physical device RAM or native C++ address-space capacity.
    val memoryClassMb: Int,
    val largeMemoryClassMb: Int,
    val physicalMemoryMb: Long,
    val availableMemoryMb: Long,
    val lowMemory: Boolean,
    val lowRamDevice: Boolean
) {
    companion object {
        fun collect(context: Context): AndroidHostProfile {
            val activityManager =
                context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
            val memoryInfo = ActivityManager.MemoryInfo()
            activityManager.getMemoryInfo(memoryInfo)
            return AndroidHostProfile(
                manufacturer = Build.MANUFACTURER.orEmpty(),
                model = Build.MODEL.orEmpty(),
                androidRelease = Build.VERSION.RELEASE.orEmpty(),
                apiLevel = Build.VERSION.SDK_INT,
                supportedAbis = Build.SUPPORTED_ABIS.toList(),
                memoryClassMb = activityManager.memoryClass,
                largeMemoryClassMb = activityManager.largeMemoryClass,
                physicalMemoryMb = memoryInfo.totalMem / (1024L * 1024L),
                availableMemoryMb = memoryInfo.availMem / (1024L * 1024L),
                lowMemory = memoryInfo.lowMemory,
                lowRamDevice = activityManager.isLowRamDevice
            )
        }
    }
}
