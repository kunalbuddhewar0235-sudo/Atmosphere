package org.peanuts.atmosphere.runtime
import android.app.ActivityManager
import android.content.Context
import android.os.Build
data class AndroidHostProfile(
 val manufacturer:String,val model:String,val androidRelease:String,val apiLevel:Int,
 val supportedAbis:List<String>,val memoryClassMb:Int,val largeMemoryClassMb:Int,val lowRamDevice:Boolean,
 val totalMemoryBytes:Long,val availableMemoryBytes:Long,val memoryThresholdBytes:Long,val lowMemory:Boolean
){
 companion object{
  fun collect(context:Context):AndroidHostProfile{
   val manager=context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
   val memory=ActivityManager.MemoryInfo()
   manager.getMemoryInfo(memory)
   return AndroidHostProfile(
    Build.MANUFACTURER.orEmpty(),Build.MODEL.orEmpty(),Build.VERSION.RELEASE.orEmpty(),
    Build.VERSION.SDK_INT,Build.SUPPORTED_ABIS.toList(),manager.memoryClass,manager.largeMemoryClass,
    manager.isLowRamDevice,memory.totalMem,memory.availMem,memory.threshold,memory.lowMemory)
  }
 }
}
