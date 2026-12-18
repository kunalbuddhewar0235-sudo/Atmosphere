#include <jni.h>
#include "maxwell_decoder.h"
#include "maxwell_register_state.h"
#include "maxwell_method_dispatch.h"
#include "maxwell_command_stream.h"
#include "maxwell_guest_command_processor.h"
#include "maxwell_b_state.h"
#include "guest_gpu_memory.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"
#include <sstream>
#include <iomanip>
#include <vector>
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_decodeMaxwellPushbuffer(JNIEnv* env,jobject) {
 // Synthetic diagnostic stream only: SET-like incrementing writes, one-increment,
 // non-incrementing FIFO data, and an immediate method. No game buffer is submitted.
 const std::vector<uint32_t> sample={
  (1u<<29)|(2u<<16)|(0u<<13)|(0x100u>>2), 0x11223344u,0x55667788u,
  (3u<<29)|(1u<<16)|(1u<<13)|(0x200u>>2), 0xaabbccddu,
  (5u<<29)|(2u<<16)|(2u<<13)|(0x300u>>2), 0x10u,0x20u,
  (4u<<29)|(0x123u<<16)|(3u<<13)|(0x400u>>2)
 };
 auto r=peanuts::maxwell::decodePushbuffer(sample.data(),sample.size());
 std::ostringstream o;
 o<<"{\"ok\":"<<(r.ok?"true":"false")<<",\"stage\":\""<<(r.ok?"decoded":"decoder")<<"\",\"packets\":"<<r.packets<<",\"methodWrites\":"<<r.writes.size()<<",\"syntheticInput\":true,\"submittedToGpu\":false,\"error\":\""<<r.error<<"\",\"sample\":[";
 for(size_t i=0;i<r.writes.size();++i){if(i)o<<",";const auto&w=r.writes[i];o<<"{\"subchannel\":"<<unsigned(w.subchannel)<<",\"method\":"<<w.method<<",\"value\":"<<w.value<<"}";}
 o<<"]}";
 auto s=o.str();return env->NewStringUTF(s.c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_validateMaxwellRegisterState(JNIEnv* env,jobject) {
 const std::vector<uint32_t> sample={
  (1u<<29)|(2u<<16)|(0u<<13)|(0x100u>>2), 0x11223344u,0x55667788u,
  (3u<<29)|(1u<<16)|(1u<<13)|(0x200u>>2), 0xaabbccddu,
  (5u<<29)|(2u<<16)|(2u<<13)|(0x300u>>2), 0x10u,0x20u,
  (4u<<29)|(0x123u<<16)|(3u<<13)|(0x400u>>2)
 };
 const auto decoded=peanuts::maxwell::decodePushbuffer(sample.data(),sample.size());
 peanuts::maxwell::RegisterState state;
 const bool applied=state.apply(decoded);
 std::ostringstream out;
 out<<"{\"ok\":"<<(applied?"true":"false")
    <<",\"stage\":\"genericRegisterState\",\"syntheticInput\":true"
    <<",\"registers\":"<<state.registerCount()
    <<",\"writes\":"<<state.writeCount()
    <<",\"gpuSubmission\":false,\"error\":\""<<state.error()<<"\"}";
 const auto json=out.str();
 return env->NewStringUTF(json.c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_validateMaxwellMethodDispatch(JNIEnv* env,jobject) {
 const std::vector<uint32_t> sample={
  (1u<<29)|(2u<<16)|(0u<<13)|(0x100u>>2),0x11223344u,0x55667788u,
  (3u<<29)|(1u<<16)|(1u<<13)|(0x200u>>2),0xaabbccddu,
  (5u<<29)|(2u<<16)|(2u<<13)|(0x300u>>2),0x10u,0x20u,
  (4u<<29)|(0x123u<<16)|(3u<<13)|(0x400u>>2)
 };
 const auto decoded=peanuts::maxwell::decodePushbuffer(sample.data(),sample.size());
 peanuts::maxwell::RegisterState state;peanuts::maxwell::MethodDispatcher dispatcher;
 const bool bound=dispatcher.bind(0,0x100,"diagnostic.method_a")&&dispatcher.bind(1,0x200,"diagnostic.method_b");
 const auto report=bound?dispatcher.dispatch(decoded,state):peanuts::maxwell::DispatchReport{};
 std::ostringstream out;
 out<<"{\"ok\":"<<(report.ok?"true":"false")<<",\"stage\":\"genericMethodDispatch\",\"syntheticInput\":true"
 <<",\"writes\":"<<report.writes<<",\"matched\":"<<report.matched<<",\"unhandled\":"<<report.unhandled
 <<",\"registers\":"<<state.registerCount()<<",\"bindings\":"<<dispatcher.bindingCount()
 <<",\"expectedUnmatched\":4,\"gpuSubmission\":false,\"error\":\""<<report.error<<"\"}";
 const auto json=out.str();return env->NewStringUTF(json.c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_validateMappedMaxwellCommandStream(JNIEnv* env,jobject) {
    using namespace peanuts;
    const auto putWord=[](std::vector<uint8_t>& bytes,size_t index,uint32_t value) {
        const size_t offset=index*sizeof(uint32_t);
        bytes[offset]=static_cast<uint8_t>(value);
        bytes[offset+1]=static_cast<uint8_t>(value>>8u);
        bytes[offset+2]=static_cast<uint8_t>(value>>16u);
        bytes[offset+3]=static_cast<uint8_t>(value>>24u);
    };
    const auto oneIncrement=[](uint16_t method) {
        return (5u<<29u)|(1u<<16u)|(static_cast<uint32_t>(method)>>2u);
    };
    gpu::TegraGpuAddressSpace addressSpace;
    gpu::GuestGpuMemory memory;
    std::vector<uint8_t> backing(0x1000,0);
    putWord(backing,0,oneIncrement(0x0000));
    putWord(backing,1,maxwell::kMaxwellBClassId);
    putWord(backing,2,oneIncrement(0x1c00));
    putWord(backing,3,12u|(1u<<12u));
    // The backing allocation owns the authoritative generation. Register
    // that exact generation in the GPU address space so later reads cannot
    // accidentally resolve a stale handle after allocation reuse.
    const auto allocation = memory.mapAllocation(21,backing.data(),backing.size());
    uint64_t guestVa=0;
    const bool mapped=allocation.ok && allocation.generation!=0 &&
        addressSpace.addVaRegion(0x10000000,0x1000,1) &&
        addressSpace.registerMemory(21,backing.size(),allocation.generation) &&
        addressSpace.allocateSpace(1,0x1000,0x1000,guestVa) &&
        addressSpace.mapBufferAt(21,0,backing.size(),guestVa);
    maxwell::GuestCommandProcessReport processed{};
    std::string error;
    if(mapped) {
        gpu::TegraGpuBufferValidation validation(addressSpace,&memory);
        maxwell::MaxwellGuestCommandProcessor processor(validation);
        const auto firstBatch=processor.process(guestVa,2);
        if(!firstBatch.ok) {
            processed=firstBatch;
            error=firstBatch.error;
        } else {
            processed=processor.process(guestVa+2u*sizeof(uint32_t),2);
            processed.commandPackets+=firstBatch.commandPackets;
            processed.methodWrites+=firstBatch.methodWrites;
            processed.recognizedMethods+=firstBatch.recognizedMethods;
            processed.unhandledMethods+=firstBatch.unhandledMethods;
            processed.commandStateUpdated=processed.commandStateUpdated&&firstBatch.commandStateUpdated;
            if(!processed.ok) error=processed.error;
        }
        const auto& state=processor.state();
        const bool stateMatches=state.objectClass(0)==maxwell::kMaxwellBClassId &&
            state.vertexStream(0,0).enabled &&
            state.vertexStream(0,0).stride==12;
        if(processed.ok && !stateMatches) error="processedMaxwellStateMismatch";
    } else {
        error="syntheticGuestAllocationSetupFailed";
    }
    const bool ok=mapped && processed.ok && error.empty();
    std::ostringstream out;
    out<<"{\"ok\":"<<(ok?"true":"false")
       <<",\"stage\":\"statefulMappedMaxwellCommandProcessor\""
       <<",\"syntheticInput\":true,\"gpuSubmission\":false"
       <<",\"source\":\"guestGpuVaBackedAllocation\""
       <<",\"packets\":"<<processed.commandPackets
       <<",\"methodWrites\":"<<processed.methodWrites
       <<",\"recognizedMethods\":"<<processed.recognizedMethods
       <<",\"unhandledMethods\":"<<processed.unhandledMethods
       <<",\"drawCommands\":"<<processed.drawCommands
       <<",\"readyDraws\":"<<processed.readyDraws
       <<",\"rejectedDraws\":"<<processed.rejectedDraws
       <<",\"registerStateRetained\":"<<(processed.commandStateUpdated?"true":"false")
       <<",\"drawValidationComplete\":"<<(processed.drawValidationComplete?"true":"false")
       <<",\"error\":\""<<error<<"\"}";
    const auto json=out.str();
    return env->NewStringUTF(json.c_str());
}
