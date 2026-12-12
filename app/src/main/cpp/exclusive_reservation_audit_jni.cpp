#include "dynarmic_a64_adapter.h"
#include "guest_process_executor.h"
#include "mapped_guest_address_space.h"
#include <jni.h>
#include <dynarmic/interface/exclusive_monitor.h>
#include <array>
#include <atomic>
#include <cstdint>
#include <cstring>
#include <sstream>
#include <stdexcept>
#include <string>
#include <thread>

namespace {
using namespace peanuts::cpu;
template<size_t N> void put32(std::array<uint8_t,N>& b,size_t o,uint32_t v){
 if(o>b.size()||b.size()-o<4)throw std::runtime_error("instruction bounds");
 for(size_t i=0;i<4;++i)b[o+i]=static_cast<uint8_t>(v>>(8*i));
}
A64ThreadState stateAt(uint64_t pc){A64ThreadState s{};s.pc=pc;s.sp=0x7000;s.pstate=0xA0000000;return s;}
uint64_t read64(const uint8_t* b){uint64_t v=0;for(size_t i=0;i<8;++i)v|=uint64_t{b[i]}<<(8*i);return v;}
std::string escapeJson(const std::string& s){std::string o;for(unsigned char c:s){if(c=='"'||c=='\\'){o.push_back('\\');o.push_back(char(c));}else if(c=='\n')o+="\\n";else if(c>=0x20)o.push_back(char(c));}return o;}
}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runA64ExclusiveReservationAudit(JNIEnv* env,jobject){
 int requested=0,passed=0;
 bool same=false,sameGranule=false,distinctGranules=false,unrelated=false,slotReuse=false,casWidths=false,scopedMemoryAccess=false;
 std::string stage="reservation-competition",detail;
 auto check=[&](bool ok,const char* why){++requested;if(ok)++passed;else throw std::runtime_error(why);};
 try {
  const auto rx=GuestMemoryPermission::Read|GuestMemoryPermission::Execute;
  const auto rw=GuestMemoryPermission::Read|GuestMemoryPermission::Write;
  {
   MappedGuestAddressSpace mem(4096);
   std::array<uint8_t,16> c0{},c1{};std::array<uint8_t,128> initial{};initial[0]=5;initial[8]=6;initial[64]=7;
   for(auto* c:{&c0,&c1}){put32(*c,0,0xC85F7C20);put32(*c,4,0x14000001);put32(*c,8,0xC8027C23);put32(*c,12,0xD4000001);}
   check(mem.map(0x1000,16,rx,c0.data()),"core 0 code map failed");
   check(mem.map(0x2000,16,rx,c1.data()),"core 1 code map failed");
   check(mem.map(0x3000,initial.size(),rw,initial.data()),"shared data map failed");
   Dynarmic::ExclusiveMonitor monitor(2);
   DynarmicA64Adapter a(mem,&monitor,0),b(mem,&monitor,1);
   auto pair=[&](uint64_t va,uint64_t vb,uint64_t da,uint64_t db,bool secondWins){
    check(mem.write(0x3000,initial.data(),initial.size()),"data reset failed");
    auto sa=stateAt(0x1000);sa.x[1]=va;sa.x[3]=da;
    auto sb=stateAt(0x2000);sb.x[1]=vb;sb.x[3]=db;
    check(a.restoreThread(sa)&&b.restoreThread(sb),"state restore failed");
    check(a.runSlice(2).kind==ExitKind::SliceBudgetExhausted,"core 0 LDXR did not yield");
    check(b.runSlice(2).kind==ExitKind::SliceBudgetExhausted,"core 1 LDXR did not yield");
    A64ThreadState xa{},xb{};
    check(a.saveThread(xa)&&xa.pc==0x1008,"core 0 reservation state lost");
    check(b.saveThread(xb)&&xb.pc==0x2008,"core 1 reservation state lost");
    check(a.restoreThread(xa)&&a.runSlice(100).kind==ExitKind::SupervisorCall,"core 0 STXR failed to execute");
    check(a.saveThread(xa)&&xa.x[2]==0,"first STXR did not succeed");
    check(b.restoreThread(xb)&&b.runSlice(100).kind==ExitKind::SupervisorCall,"core 1 STXR failed to execute");
    check(b.saveThread(xb)&&((xb.x[2]==0)==secondWins),"second STXR result mismatch");
    std::array<uint8_t,128> got{};
    check(mem.read(0x3000,got.data(),got.size()),"reservation readback failed");
    const auto valueAt=[&](const std::array<uint8_t,128>& bytes,uint64_t address){
     if(address<0x3000||address-0x3000>bytes.size()-8)throw std::runtime_error("reservation address out of bounds");
     return read64(bytes.data()+static_cast<size_t>(address-0x3000));
    };
    check(valueAt(got,va)==da,"first STXR data mismatch");
    const uint64_t expectedSecond=secondWins?db:(va==vb?da:valueAt(initial,vb));
    check(valueAt(got,vb)==expectedSecond,"second STXR data mismatch");
   };
   stage="same-address-reservation-competition";pair(0x3000,0x3000,11,22,false);same=true;
   stage="same-granule-different-address-competition";pair(0x3000,0x3008,33,44,false);sameGranule=true;
   stage="independent-64-byte-reservation-granules";pair(0x3000,0x3040,55,66,true);distinctGranules=true;
  }
  stage="conservative-unrelated-store-invalidation";
  {
   MappedGuestAddressSpace mem(4096);std::array<uint8_t,16> ex{},ordinary{};std::array<uint8_t,256> initial{};initial[0]=5;initial[0x80]=6;
   put32(ex,0,0xC85F7C20);put32(ex,4,0x14000001);put32(ex,8,0xC8027C23);put32(ex,12,0xD4000001);
   put32(ordinary,0,0xF9000024);put32(ordinary,4,0xD4000001);
   check(mem.map(0x4000,16,rx,ex.data()),"exclusive code map failed");
   check(mem.map(0x5000,8,rx,ordinary.data()),"ordinary code map failed");
   check(mem.map(0x6000,initial.size(),rw,initial.data()),"ordinary data map failed");
   Dynarmic::ExclusiveMonitor monitor(2);DynarmicA64Adapter a(mem,&monitor,0),b(mem,&monitor,1);
   auto sa=stateAt(0x4000);sa.x[1]=0x6000;sa.x[3]=77;
   auto sb=stateAt(0x5000);sb.x[1]=0x6080;sb.x[4]=99;
   check(a.restoreThread(sa)&&a.runSlice(2).kind==ExitKind::SliceBudgetExhausted,"reservation load failed");
   A64ThreadState saved{};check(a.saveThread(saved)&&saved.x[0]==5,"reservation load value mismatch");
   check(b.restoreThread(sb)&&b.runSlice(100).kind==ExitKind::SupervisorCall,"unrelated ordinary store failed");
   check(a.restoreThread(saved)&&a.runSlice(100).kind==ExitKind::SupervisorCall,"post-store STXR did not execute");
   check(a.saveThread(saved)&&saved.x[2]!=0,"unrelated store did not conservatively clear reservation");
   std::array<uint8_t,256> got{};check(mem.read(0x6000,got.data(),got.size()),"ordinary data read failed");
   check(got[0]==5&&read64(got.data()+0x80)==99,"ordinary store result mismatch");unrelated=true;
  }
  stage="processor-slot-reuse";
  {
   auto mem=std::make_unique<MappedGuestAddressSpace>(4096);std::array<uint8_t,8> first{},reuse{},initial{};
   put32(first,0,0xC85F7C20);put32(first,4,0x14000001);put32(reuse,0,0xC8027C23);put32(reuse,4,0xD4000001);
   const uint64_t value=0x1122334455667788ull;for(size_t i=0;i<8;++i)initial[i]=uint8_t(value>>(8*i));
   check(mem->map(0x7000,8,rx,first.data()),"first slot code map failed");
   check(mem->map(0x8000,8,rx,reuse.data()),"reused slot code map failed");
   check(mem->map(0x9000,8,rw,initial.data()),"slot data map failed");
   peanuts::runtime::GuestProcessExecutor process;
   check(process.create(std::move(mem))&&process.beginLoading()&&process.finishLoading(),"slot process setup failed");
   auto a=stateAt(0x7000);a.x[1]=0x9000;a.x[3]=1;
   check(process.addThread(1,a)&&process.activeProcessorSlotCount()==1,"first processor slot allocation failed");
   check(process.runSlice(1,2).kind==ExitKind::SliceBudgetExhausted,"first thread did not establish reservation");
   check(process.terminateThread(1),"reservation owner termination failed");
   check(process.activeAdapterCount()==0&&process.activeProcessorSlotCount()==0,"terminated adapter/slot not released");
   auto b=stateAt(0x8000);b.x[1]=0x9000;b.x[3]=0xAABBCCDDEEFF0011ull;
   check(process.addThread(2,b)&&process.activeProcessorSlotCount()==1,"processor slot was not reused");
   check(process.runSlice(2,100).kind==ExitKind::SupervisorCall,"reused-slot STXR failed to execute");
   peanuts::runtime::GuestProcessExecutor::ThreadRecord saved{};
   check(process.thread(2,saved)&&saved.context.x[2]!=0,"reused slot inherited old reservation");
   std::array<uint8_t,8> got{};const bool readBack=process.withAddressSpace([&](GuestAddressSpace& memory){return memory.read(0x9000,got.data(),got.size());});check(readBack&&got==initial,"failed reused-slot STXR modified memory");
   uint8_t missing = 0;
   const bool unmappedReadAccepted=process.withAddressSpace([&](GuestAddressSpace& memory){return memory.read(0xA000,&missing,sizeof(missing));});
   check(!unmappedReadAccepted,"scoped memory callback hid a failed unmapped read");
   scopedMemoryAccess=true;
   check(process.requestStop(),"slot process stop failed");process.reset();slotReuse=true;
  }
  stage="compare-write-width-atomicity";
  {
   MappedGuestAddressSpace mem(4096);const std::array<size_t,5> widths{{1,2,4,8,16}};
   for(size_t n=0;n<widths.size();++n){
    const size_t width=widths[n];const uint64_t address=0x1000+n*0x100;
    std::array<uint8_t,16> initial{},da{},db{};da.fill(uint8_t(0xA0+n));db.fill(uint8_t(0xB0+n));
    check(mem.map(address,width,rw,initial.data()),"compare-write map failed");
    std::atomic<int> ready{0},ra{-1},rb{-1};std::atomic<bool> go{false};
    std::thread ta([&]{ready.fetch_add(1);while(!go.load())std::this_thread::yield();ra.store(int(mem.compareWrite(address,initial.data(),da.data(),width)));});
    std::thread tb([&]{ready.fetch_add(1);while(!go.load())std::this_thread::yield();rb.store(int(mem.compareWrite(address,initial.data(),db.data(),width)));});
    while(ready.load()!=2)std::this_thread::yield();go.store(true);ta.join();tb.join();
    const int ex=int(GuestCompareWriteResult::Exchanged),mm=int(GuestCompareWriteResult::Mismatch);
    check((ra.load()==ex&&rb.load()==mm)||(ra.load()==mm&&rb.load()==ex),"compare-write did not have exactly one winner");
    std::array<uint8_t,16> got{};check(mem.read(address,got.data(),width)&&
      (std::memcmp(got.data(),da.data(),width)==0||std::memcmp(got.data(),db.data(),width)==0),
      "compare-write final data mismatch");
   }casWidths=true;
  }
  stage="complete";
 }catch(const std::exception& e){detail=e.what();}catch(...){detail="unknown native exception";}
 const bool ok=detail.empty()&&requested==passed&&same&&sameGranule&&distinctGranules&&unrelated&&slotReuse&&casWidths&&scopedMemoryAccess;
 std::ostringstream o;o<<"{\"ok\":"<<(ok?"true":"false")
 <<",\"stage\":\""<<escapeJson(stage)<<"\",\"detail\":\""<<escapeJson(detail)<<"\""
 <<",\"checksRequested\":"<<requested<<",\"checksPassed\":"<<passed
 <<",\"sameAddressCompetition\":"<<(same?"true":"false")
 <<",\"sameGranuleDifferentAddressCompetition\":"<<(sameGranule?"true":"false")
 <<",\"distinctGranuleReservations\":"<<(distinctGranules?"true":"false")
 <<",\"unrelatedStoreInvalidation\":"<<(unrelated?"true":"false")
 <<",\"processorSlotReuse\":"<<(slotReuse?"true":"false")
 <<",\"compareWriteWidthsVerified\":"<<(casWidths?"true":"false")
 <<",\"scopedMemoryAccessResultVerified\":"<<(scopedMemoryAccess?"true":"false")
 <<",\"compareWriteWidths\":\"1,2,4,8,16\""
 <<",\"reservationGranuleBytes\":64"
 <<",\"guestCpuProfile\":\"Cortex-A57 CTR_EL0.ERG=4\""
 <<",\"reservationSemantics\":\"64-byte granules on pinned Dynarmic monitor\""
 <<",\"executionModel\":\"cooperative guest slices plus bounded host concurrency tests\""
 <<",\"horizonMemoryModel\":false,\"parallelGuestExecution\":false}";
 return env->NewStringUTF(o.str().c_str());
}
