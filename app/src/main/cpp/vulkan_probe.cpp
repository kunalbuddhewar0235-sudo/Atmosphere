#include <jni.h>
#include <vulkan/vulkan.h>
#include <algorithm>
#include <sstream>
#include <string>
#include <vector>
namespace {
std::string versionString(uint32_t v) { std::ostringstream s; s << VK_VERSION_MAJOR(v) << "." << VK_VERSION_MINOR(v) << "." << VK_VERSION_PATCH(v); return s.str(); }
std::string escapeJson(const char* p) {
 std::string o; if (!p) return o;
 for (unsigned char c : std::string(p)) { if (c == '"' || c == '\\') { o += '\\'; o += static_cast<char>(c); } else if (c == '\n') o += "\\n"; else if (c == '\r') o += "\\r"; else if (c >= 0x20) o += static_cast<char>(c); }
 return o;
}
std::string errorJson(const char* stage, VkResult r) { std::ostringstream s; s << "{\"ok\":false,\"stage\":\"" << stage << "\",\"vkResult\":" << r << "}"; return s.str(); }
}
extern "C" JNIEXPORT jstring JNICALL Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_query(JNIEnv* env, jobject) {
 uint32_t loaderVersion = VK_API_VERSION_1_0;
 auto enumerateVersion = reinterpret_cast<PFN_vkEnumerateInstanceVersion>(vkGetInstanceProcAddr(VK_NULL_HANDLE, "vkEnumerateInstanceVersion"));
 if (enumerateVersion) enumerateVersion(&loaderVersion);
 VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO}; app.pApplicationName="Peanuts Atmosphere"; app.applicationVersion=1; app.pEngineName="Peanuts Vulkan Probe"; app.engineVersion=1; app.apiVersion=std::min(loaderVersion, static_cast<uint32_t>(VK_API_VERSION_1_1));
 VkInstanceCreateInfo ci{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO}; ci.pApplicationInfo=&app;
 VkInstance instance=VK_NULL_HANDLE; VkResult r=vkCreateInstance(&ci,nullptr,&instance);
 if (r!=VK_SUCCESS) { auto s=errorJson("vkCreateInstance",r); return env->NewStringUTF(s.c_str()); }
 uint32_t count=0; r=vkEnumeratePhysicalDevices(instance,&count,nullptr);
 if (r!=VK_SUCCESS || count==0) { vkDestroyInstance(instance,nullptr); std::string s=r==VK_SUCCESS ? "{\"ok\":false,\"stage\":\"vkEnumeratePhysicalDevices\",\"error\":\"No Vulkan devices found\"}" : errorJson("vkEnumeratePhysicalDevices",r); return env->NewStringUTF(s.c_str()); }
 std::vector<VkPhysicalDevice> devices(count); r=vkEnumeratePhysicalDevices(instance,&count,devices.data());
 if (r!=VK_SUCCESS) { vkDestroyInstance(instance,nullptr); auto s=errorJson("vkEnumeratePhysicalDevices",r); return env->NewStringUTF(s.c_str()); }
 std::ostringstream out; out << "{\"ok\":true,\"loaderVersion\":\"" << versionString(loaderVersion) << "\",\"deviceCount\":" << count << ",\"devices\":[";
 for (uint32_t i=0;i<count;++i) {
  if(i) out<<","; VkPhysicalDeviceProperties p{}; vkGetPhysicalDeviceProperties(devices[i],&p);
  VkPhysicalDeviceMemoryProperties m{}; vkGetPhysicalDeviceMemoryProperties(devices[i],&m);
  uint32_t qc=0; vkGetPhysicalDeviceQueueFamilyProperties(devices[i],&qc,nullptr); std::vector<VkQueueFamilyProperties> queues(qc); if(qc) vkGetPhysicalDeviceQueueFamilyProperties(devices[i],&qc,queues.data());
  uint32_t ec=0; VkResult er=vkEnumerateDeviceExtensionProperties(devices[i],nullptr,&ec,nullptr); std::vector<VkExtensionProperties> exts;
  if(er==VK_SUCCESS && ec) { exts.resize(ec); er=vkEnumerateDeviceExtensionProperties(devices[i],nullptr,&ec,exts.data()); }
  out<<"{\"name\":\""<<escapeJson(p.deviceName)<<"\",\"deviceType\":"<<static_cast<int>(p.deviceType)<<",\"vendorId\":"<<p.vendorID<<",\"deviceId\":"<<p.deviceID<<",\"apiVersion\":\""<<versionString(p.apiVersion)<<"\",\"driverVersionRaw\":"<<p.driverVersion<<",\"maxImageDimension2D\":"<<p.limits.maxImageDimension2D<<",\"maxBoundDescriptorSets\":"<<p.limits.maxBoundDescriptorSets<<",\"maxPerStageDescriptorSamplers\":"<<p.limits.maxPerStageDescriptorSamplers<<",\"maxPushConstantsSize\":"<<p.limits.maxPushConstantsSize<<",\"maxUniformBufferRange\":"<<p.limits.maxUniformBufferRange<<",\"maxStorageBufferRange\":"<<p.limits.maxStorageBufferRange<<",\"queueFamilies\":[";
  for(uint32_t q=0;q<qc;++q){if(q)out<<",";out<<"{\"index\":"<<q<<",\"queueCount\":"<<queues[q].queueCount<<",\"graphics\":"<<((queues[q].queueFlags&VK_QUEUE_GRAPHICS_BIT)?"true":"false")<<",\"compute\":"<<((queues[q].queueFlags&VK_QUEUE_COMPUTE_BIT)?"true":"false")<<",\"transfer\":"<<((queues[q].queueFlags&VK_QUEUE_TRANSFER_BIT)?"true":"false")<<"}";}
  out<<"],\"memoryHeaps\":[";
  for(uint32_t h=0;h<m.memoryHeapCount;++h){if(h)out<<",";out<<"{\"sizeBytes\":"<<m.memoryHeaps[h].size<<",\"deviceLocal\":"<<((m.memoryHeaps[h].flags&VK_MEMORY_HEAP_DEVICE_LOCAL_BIT)?"true":"false")<<"}";}
  out<<"],\"extensions\":[";
  if(er==VK_SUCCESS){for(size_t e=0;e<exts.size();++e){if(e)out<<",";out<<"\""<<escapeJson(exts[e].extensionName)<<"\"";}}
  out<<"],\"extensionEnumerationOk\":"<<(er==VK_SUCCESS?"true":"false")<<"}";
 }
 out<<"]}"; vkDestroyInstance(instance,nullptr); const std::string report=out.str(); return env->NewStringUTF(report.c_str());
}