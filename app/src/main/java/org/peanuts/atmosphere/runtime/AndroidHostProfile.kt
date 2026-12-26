package org.peanuts.atmosphere.runtime

import android.app.ActivityManager
import android.content.Context
import android.os.Build
import java.io.File

data class AndroidHostProfile(
 val manufacturer:String,val model:String,val androidRelease:String,val apiLevel:Int,
 val supportedAbis:List<String>,val memoryClassMb:Int,val largeMemoryClassMb:Int,val lowRamDevice:Boolean,
 val totalMemoryBytes:Long,val availableMemoryBytes:Long,val memoryThresholdBytes:Long,val lowMemory:Boolean
){
 companion object{
  /**
   * Read MemAvailable from procfs where Android permits it, then intersect it
   * with ActivityManager's estimate. This intentionally chooses the lower
   * sample so the guest allocator never treats procfs as extra free RAM.
   */
  private fun readProcMemInfoBytes(field:String):Long?=runCatching{
   File("/proc/meminfo").useLines{lines->
    val row=lines.firstOrNull{it.startsWith("$field:")}?:return@useLines null
    val kiloBytes=row.substringAfter(':').trim().substringBefore(' ')
     .toLongOrNull()?.takeIf{it>=0L}
    kiloBytes?.times(1024L)
   }
  }.getOrNull()

  fun collect(context:Context):AndroidHostProfile{
   val manager=context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
   val memory=ActivityManager.MemoryInfo()
   manager.getMemoryInfo(memory)
   val procAvailable=readProcMemInfoBytes("MemAvailable")
   val available=procAvailable?.let{minOf(it,memory.availMem)}?:memory.availMem
   return AndroidHostProfile(
    Build.MANUFACTURER.orEmpty(),Build.MODEL.orEmpty(),Build.VERSION.RELEASE.orEmpty(),
    Build.VERSION.SDK_INT,Build.SUPPORTED_ABIS.toList(),manager.memoryClass,manager.largeMemoryClass,
    manager.isLowRamDevice,memory.totalMem,available,memory.threshold,memory.lowMemory)
  }
 }
}
