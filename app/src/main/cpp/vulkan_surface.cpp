#include <jni.h>
#include <vulkan/vulkan.h>
#include <vulkan/vulkan_android.h>
#include <android/native_window.h>
#include <android/native_window_jni.h>
#include <algorithm>
#include <chrono>
#include <sstream>
#include <string>
#include <vector>

namespace {
std::string err(const char* stage,VkResult r){return std::string("{\"ok\":false,\"stage\":\"")+stage+"\",\"vkResult\":"+std::to_string(r)+"}";}
bool hasExt(VkPhysicalDevice p,const char* name){uint32_t n=0;vkEnumerateDeviceExtensionProperties(p,nullptr,&n,nullptr);std::vector<VkExtensionProperties> e(n);if(n)vkEnumerateDeviceExtensionProperties(p,nullptr,&n,e.data());for(auto&x:e)if(std::string(x.extensionName)==name)return true;return false;}
struct SurfaceRun {
 ANativeWindow* window=nullptr; VkInstance instance=VK_NULL_HANDLE; VkSurfaceKHR surface=VK_NULL_HANDLE;
 VkPhysicalDevice physical=VK_NULL_HANDLE; VkDevice device=VK_NULL_HANDLE; VkQueue queue=VK_NULL_HANDLE;
 uint32_t family=0; VkSwapchainKHR swapchain=VK_NULL_HANDLE; VkFormat format=VK_FORMAT_UNDEFINED;
 VkExtent2D extent{}; VkCommandPool pool=VK_NULL_HANDLE; std::vector<VkCommandBuffer> commands;
 std::vector<VkImage> images; std::vector<VkSemaphore> acquired,finished; std::vector<VkFence> fences;
};
void cleanup(SurfaceRun&g){
 if(g.device)vkDeviceWaitIdle(g.device);
 if(g.device){for(auto x:g.fences)if(x)vkDestroyFence(g.device,x,nullptr);for(auto x:g.acquired)if(x)vkDestroySemaphore(g.device,x,nullptr);for(auto x:g.finished)if(x)vkDestroySemaphore(g.device,x,nullptr);if(g.pool)vkDestroyCommandPool(g.device,g.pool,nullptr);if(g.swapchain)vkDestroySwapchainKHR(g.device,g.swapchain,nullptr);vkDestroyDevice(g.device,nullptr);}
 if(g.surface&&g.instance)vkDestroySurfaceKHR(g.instance,g.surface,nullptr);
 if(g.instance)vkDestroyInstance(g.instance,nullptr);
 if(g.window)ANativeWindow_release(g.window);
}
}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderSurface(JNIEnv* env,jobject,jobject javaSurface,jint requestedFrames){
 SurfaceRun g;g.window=ANativeWindow_fromSurface(env,javaSurface);if(!g.window)return env->NewStringUTF("{\"ok\":false,\"stage\":\"ANativeWindow_fromSurface\"}");
 const char* ie[]={VK_KHR_SURFACE_EXTENSION_NAME,VK_KHR_ANDROID_SURFACE_EXTENSION_NAME};
 VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};app.pApplicationName="Peanuts Atmosphere Presentation";app.apiVersion=VK_API_VERSION_1_0;
 VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};ici.pApplicationInfo=&app;ici.enabledExtensionCount=2;ici.ppEnabledExtensionNames=ie;
 VkResult r=vkCreateInstance(&ici,nullptr,&g.instance);if(r){cleanup(g);auto s=err("vkCreateInstance",r);return env->NewStringUTF(s.c_str());}
 VkAndroidSurfaceCreateInfoKHR sci{VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR};sci.window=g.window;r=vkCreateAndroidSurfaceKHR(g.instance,&sci,nullptr,&g.surface);if(r){cleanup(g);auto s=err("vkCreateAndroidSurfaceKHR",r);return env->NewStringUTF(s.c_str());}
 uint32_t pn=0;r=vkEnumeratePhysicalDevices(g.instance,&pn,nullptr);if(r||!pn){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"physicalDevices\"}");}
 std::vector<VkPhysicalDevice> ps(pn);vkEnumeratePhysicalDevices(g.instance,&pn,ps.data());bool selected=false;
 for(auto p:ps){if(!hasExt(p,VK_KHR_SWAPCHAIN_EXTENSION_NAME))continue;uint32_t qn=0;vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,nullptr);std::vector<VkQueueFamilyProperties> qs(qn);vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,qs.data());for(uint32_t q=0;q<qn;q++){VkBool32 present=VK_FALSE;vkGetPhysicalDeviceSurfaceSupportKHR(p,q,g.surface,&present);if(qs[q].queueCount&&(qs[q].queueFlags&VK_QUEUE_GRAPHICS_BIT)&&present){g.physical=p;g.family=q;selected=true;break;}}if(selected)break;}
 if(!selected){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"selectPresentQueue\",\"error\":\"No graphics queue supports this Android surface and swapchain\"}");}
 float priority=1.f;VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};qci.queueFamilyIndex=g.family;qci.queueCount=1;qci.pQueuePriorities=&priority;const char* de[]={VK_KHR_SWAPCHAIN_EXTENSION_NAME};VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};dci.queueCreateInfoCount=1;dci.pQueueCreateInfos=&qci;dci.enabledExtensionCount=1;dci.ppEnabledExtensionNames=de;
 r=vkCreateDevice(g.physical,&dci,nullptr,&g.device);if(r){cleanup(g);auto s=err("vkCreateDevice",r);return env->NewStringUTF(s.c_str());}vkGetDeviceQueue(g.device,g.family,0,&g.queue);
 VkSurfaceCapabilitiesKHR caps{};r=vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g.physical,g.surface,&caps);if(r){cleanup(g);auto s=err("surfaceCapabilities",r);return env->NewStringUTF(s.c_str());}
 if(!(caps.supportedUsageFlags&VK_IMAGE_USAGE_TRANSFER_DST_BIT)){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceUsage\",\"error\":\"Surface does not support transfer-destination swapchain images\"}");}
 uint32_t fn=0;r=vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,g.surface,&fn,nullptr);if(r||!fn){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceFormats\"}");}std::vector<VkSurfaceFormatKHR> formats(fn);vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,g.surface,&fn,formats.data());
 VkSurfaceFormatKHR chosen=formats[0];for(auto f:formats)if(f.format==VK_FORMAT_R8G8B8A8_UNORM||f.format==VK_FORMAT_B8G8R8A8_UNORM){chosen=f;break;}g.format=chosen.format;
 if(caps.currentExtent.width!=UINT32_MAX)g.extent=caps.currentExtent;else{g.extent.width=std::clamp(uint32_t(std::max(1,ANativeWindow_getWidth(g.window))),caps.minImageExtent.width,caps.maxImageExtent.width);g.extent.height=std::clamp(uint32_t(std::max(1,ANativeWindow_getHeight(g.window))),caps.minImageExtent.height,caps.maxImageExtent.height);}
 uint32_t imageCount=std::max(caps.minImageCount+1,2u);if(caps.maxImageCount&&imageCount>caps.maxImageCount)imageCount=caps.maxImageCount;
 VkSwapchainCreateInfoKHR sw{VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};sw.surface=g.surface;sw.minImageCount=imageCount;sw.imageFormat=chosen.format;sw.imageColorSpace=chosen.colorSpace;sw.imageExtent=g.extent;sw.imageArrayLayers=1;sw.imageUsage=VK_IMAGE_USAGE_TRANSFER_DST_BIT;sw.imageSharingMode=VK_SHARING_MODE_EXCLUSIVE;sw.preTransform=caps.currentTransform;sw.compositeAlpha=(caps.supportedCompositeAlpha&VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR)?VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR:VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;sw.presentMode=VK_PRESENT_MODE_FIFO_KHR;sw.clipped=VK_TRUE;
 r=vkCreateSwapchainKHR(g.device,&sw,nullptr,&g.swapchain);if(r){cleanup(g);auto s=err("vkCreateSwapchainKHR",r);return env->NewStringUTF(s.c_str());}
 uint32_t actual=0;vkGetSwapchainImagesKHR(g.device,g.swapchain,&actual,nullptr);g.images.resize(actual);r=vkGetSwapchainImagesKHR(g.device,g.swapchain,&actual,g.images.data());if(r||!actual){cleanup(g);auto s=err("getSwapchainImages",r);return env->NewStringUTF(s.c_str());}
 VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};pci.queueFamilyIndex=g.family;pci.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;r=vkCreateCommandPool(g.device,&pci,nullptr,&g.pool);if(r){cleanup(g);auto s=err("commandPool",r);return env->NewStringUTF(s.c_str());}
 const uint32_t slots=2;g.commands.resize(slots);g.acquired.resize(slots);g.finished.resize(actual);g.fences.resize(slots);VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};cai.commandPool=g.pool;cai.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY;cai.commandBufferCount=slots;r=vkAllocateCommandBuffers(g.device,&cai,g.commands.data());if(r){cleanup(g);auto s=err("allocateCommandBuffers",r);return env->NewStringUTF(s.c_str());}
 VkSemaphoreCreateInfo sem{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};fci.flags=VK_FENCE_CREATE_SIGNALED_BIT;
 for(uint32_t i=0;i<slots;i++){r=vkCreateSemaphore(g.device,&sem,nullptr,&g.acquired[i]);if(!r)r=vkCreateFence(g.device,&fci,nullptr,&g.fences[i]);if(r){cleanup(g);auto s=err("createFrameSync",r);return env->NewStringUTF(s.c_str());}}
 for(uint32_t i=0;i<actual;i++){r=vkCreateSemaphore(g.device,&sem,nullptr,&g.finished[i]);if(r){cleanup(g);auto s=err("createPresentSemaphore",r);return env->NewStringUTF(s.c_str());}}
 std::vector<bool> initialized(actual,false);uint32_t completed=0;auto start=std::chrono::steady_clock::now();uint32_t frames=std::clamp(requestedFrames,1,600);
 for(uint32_t frame=0;frame<frames;frame++){uint32_t slot=frame%slots;r=vkWaitForFences(g.device,1,&g.fences[slot],VK_TRUE,10000000000ULL);if(r)break;uint32_t index=0;r=vkAcquireNextImageKHR(g.device,g.swapchain,10000000000ULL,g.acquired[slot],VK_NULL_HANDLE,&index);if(r==VK_ERROR_OUT_OF_DATE_KHR)break;if(r!=VK_SUCCESS&&r!=VK_SUBOPTIMAL_KHR)break;vkResetFences(g.device,1,&g.fences[slot]);vkResetCommandBuffer(g.commands[slot],0);
  VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};bi.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;r=vkBeginCommandBuffer(g.commands[slot],&bi);if(r)break;
  VkImageMemoryBarrier toClear{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};toClear.srcAccessMask=initialized[index]?VK_ACCESS_MEMORY_READ_BIT:0;toClear.dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;toClear.oldLayout=initialized[index]?VK_IMAGE_LAYOUT_PRESENT_SRC_KHR:VK_IMAGE_LAYOUT_UNDEFINED;toClear.newLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;toClear.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toClear.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toClear.image=g.images[index];toClear.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};vkCmdPipelineBarrier(g.commands[slot],initialized[index]?VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT:VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,nullptr,0,nullptr,1,&toClear);
  float phase=float(frame%120)/120.f;VkClearColorValue color{{0.04f+0.12f*phase,0.16f,0.30f+0.25f*(1.f-phase),1.f}};VkImageSubresourceRange range{VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};vkCmdClearColorImage(g.commands[slot],g.images[index],VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,&color,1,&range);
  VkImageMemoryBarrier toPresent{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};toPresent.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;toPresent.dstAccessMask=0;toPresent.oldLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;toPresent.newLayout=VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;toPresent.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toPresent.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toPresent.image=g.images[index];toPresent.subresourceRange=range;vkCmdPipelineBarrier(g.commands[slot],VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,0,0,nullptr,0,nullptr,1,&toPresent);
  r=vkEndCommandBuffer(g.commands[slot]);if(r)break;VkPipelineStageFlags waitStage=VK_PIPELINE_STAGE_TRANSFER_BIT;VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};submit.waitSemaphoreCount=1;submit.pWaitSemaphores=&g.acquired[slot];submit.pWaitDstStageMask=&waitStage;submit.commandBufferCount=1;submit.pCommandBuffers=&g.commands[slot];submit.signalSemaphoreCount=1;submit.pSignalSemaphores=&g.finished[index];r=vkQueueSubmit(g.queue,1,&submit,g.fences[slot]);if(r)break;
  VkPresentInfoKHR present{VK_STRUCTURE_TYPE_PRESENT_INFO_KHR};present.waitSemaphoreCount=1;present.pWaitSemaphores=&g.finished[index];present.swapchainCount=1;present.pSwapchains=&g.swapchain;present.pImageIndices=&index;VkResult pr=vkQueuePresentKHR(g.queue,&present);if(pr!=VK_SUCCESS&&pr!=VK_SUBOPTIMAL_KHR){r=pr;break;}initialized[index]=true;completed++;
 }
 if(r==VK_SUCCESS||r==VK_SUBOPTIMAL_KHR)r=vkDeviceWaitIdle(g.device);auto elapsed=std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-start).count();uint32_t width=g.extent.width,height=g.extent.height;uint32_t count=uint32_t(g.images.size());std::string stage=(completed==frames)?"complete":"presentLoop";
 cleanup(g);if(completed==0||r!=VK_SUCCESS){auto s=err(stage.c_str(),r==VK_SUCCESS?VK_ERROR_UNKNOWN:r);return env->NewStringUTF(s.c_str());}
 std::ostringstream out;out<<"{\"ok\":true,\"renderer\":\"Android Vulkan swapchain clear/present\",\"framesPresented\":"<<completed<<",\"requestedFrames\":"<<frames<<",\"width\":"<<width<<",\"height\":"<<height<<",\"swapchainImages\":"<<count<<",\"frameSlots\":2,\"presentMode\":\"FIFO\",\"elapsedMs\":"<<elapsed<<",\"averageCpuFrameMs\":"<<(elapsed/completed)<<",\"surface\":\"ANativeWindow\"}";auto result=out.str();return env->NewStringUTF(result.c_str());
}
