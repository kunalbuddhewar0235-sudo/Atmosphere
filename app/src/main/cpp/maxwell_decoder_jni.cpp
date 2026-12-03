#include <jni.h>
#include "maxwell_decoder.h"
#include "maxwell_register_state.h"
#include "maxwell_method_dispatch.h"
#include <sstream>
#include <iomanip>
#include <vector>
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_decodeMaxwellPushbuffer(JNIEnv* env,jobject) {
 // Synthetic diagnostic stream only: SET-like incrementing writes, one-increment,
 // non-incrementing FIFO data, and an immediate method. No game buffer is submitted.
 const std::vector<uint32_t> sample={
  (1u<<29)|(2u<<16)|(0u<<13)|(0x100u>>2), 0x11223344u,0x55667788u,
  (3u<<29)|(0u<<16)|(1u<<13)|(0x200u>>2), 0xaabbccddu,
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
  (3u<<29)|(0u<<16)|(1u<<13)|(0x200u>>2), 0xaabbccddu,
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
  (3u<<29)|(0u<<16)|(1u<<13)|(0x200u>>2),0xaabbccddu,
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
