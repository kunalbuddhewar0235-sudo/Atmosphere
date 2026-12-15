package org.peanuts.atmosphere.runtime
/** Advisory only: this is not a reservation or a guarantee of future availability. */
object GuestMemoryBudget{
 const val MAX_GUEST_RESIDENT_BYTES=4L*1024L*1024L*1024L
 const val MINIMUM_HOST_HEADROOM_BYTES=512L*1024L*1024L
 data class Plan(val sampleValid:Boolean,val totalBytes:Long,val availableBytes:Long,
  val hostReserveBytes:Long,val recommendedMaximumGuestResidentBytes:Long,val lowMemory:Boolean)
 fun calculate(totalBytes:Long,availableBytes:Long,thresholdBytes:Long,lowMemory:Boolean):Plan{
  if(totalBytes<=0L||availableBytes<0L||thresholdBytes<0L)
   return Plan(false,totalBytes,availableBytes,MINIMUM_HOST_HEADROOM_BYTES,0L,lowMemory)
  val available=availableBytes.coerceAtMost(totalBytes)
  val reserve=maxOf(MINIMUM_HOST_HEADROOM_BYTES,thresholdBytes)
  val pressure=lowMemory||available<=reserve
  val recommended=if(pressure)0L else (available-reserve).coerceAtMost(MAX_GUEST_RESIDENT_BYTES)
  return Plan(true,totalBytes,available,reserve,recommended,pressure)
 }
}
