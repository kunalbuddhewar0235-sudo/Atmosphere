package org.peanuts.atmosphere.runtime
import org.junit.Assert.*
import org.junit.Test
class GuestMemoryBudgetTest{
 private val gib=1024L*1024L*1024L
 private val mib=1024L*1024L
 @Test fun reservesSystemThresholdAndCapsAtFourGib(){
  val p=GuestMemoryBudget.calculate(8*gib,4*gib,1*gib,false)
  assertTrue(p.sampleValid);assertEquals(1*gib,p.hostReserveBytes);assertEquals(3*gib,p.recommendedMaximumGuestResidentBytes)
 }
 @Test fun minimumHostReserveAndHardCap(){
  val p=GuestMemoryBudget.calculate(8*gib,7*gib,256*mib,false)
  assertEquals(GuestMemoryBudget.MINIMUM_HOST_HEADROOM_BYTES,p.hostReserveBytes)
  assertEquals(GuestMemoryBudget.MAX_GUEST_RESIDENT_BYTES,p.recommendedMaximumGuestResidentBytes)
 }
 @Test fun lowMemoryFailsClosed(){
  val p=GuestMemoryBudget.calculate(8*gib,6*gib,512*mib,true)
  assertTrue(p.sampleValid);assertTrue(p.lowMemory);assertEquals(0L,p.recommendedMaximumGuestResidentBytes)
 }
 @Test fun belowReserveProducesZero(){
  assertEquals(0L,GuestMemoryBudget.calculate(8*gib,256*mib,1*gib,false).recommendedMaximumGuestResidentBytes)
 }
 @Test fun invalidSamplesFailClosed(){
  val list=listOf(GuestMemoryBudget.calculate(0,1,1,false),GuestMemoryBudget.calculate(8*gib,-1,1,false),GuestMemoryBudget.calculate(8*gib,1,-1,false))
  list.forEach{assertFalse(it.sampleValid);assertEquals(0L,it.recommendedMaximumGuestResidentBytes)}
 }
 @Test fun availableMemoryCannotExceedTotal(){
  val p=GuestMemoryBudget.calculate(4*gib,8*gib,512*mib,false)
  assertEquals(4*gib,p.availableBytes)
  assertEquals(GuestMemoryBudget.MAX_GUEST_RESIDENT_BYTES-512*mib,p.recommendedMaximumGuestResidentBytes)
 }
}
