#include <jni.h>
#include <vulkan/vulkan.h>
#include <vulkan/vulkan_android.h>
#include "triangle_shaders.h"
#include <android/native_window.h>
#include <android/native_window_jni.h>
#include <algorithm>
#include <chrono>
#include <cmath>
#include <sstream>
#include <string>
#include <vector>
#include <atomic>
#include <cstring>
#include <cstdint>

namespace {
std::atomic<bool> g_stopRequested{false};
std::atomic<bool> g_testRunning{false};
std::atomic<uint64_t> g_framesPresented{0};
std::atomic<uint64_t> g_vkErrors{0};
std::atomic<int64_t> g_elapsedMs{0};
std::atomic<int> g_lastVkResult{VK_SUCCESS};
const char* vkResultName(VkResult r){switch(r){case VK_SUCCESS:return "VK_SUCCESS";case VK_SUBOPTIMAL_KHR:return "VK_SUBOPTIMAL_KHR";case VK_ERROR_OUT_OF_DATE_KHR:return "VK_ERROR_OUT_OF_DATE_KHR";case VK_ERROR_SURFACE_LOST_KHR:return "VK_ERROR_SURFACE_LOST_KHR";case VK_ERROR_DEVICE_LOST:return "VK_ERROR_DEVICE_LOST";case VK_TIMEOUT:return "VK_TIMEOUT";case VK_NOT_READY:return "VK_NOT_READY";default:return "VK_OTHER_ERROR";}}
std::string err(const char* stage,VkResult r){return std::string("{\"ok\":false,\"stage\":\"")+stage+"\",\"vkResult\":"+std::to_string(r)+",\"vkResultName\":\""+vkResultName(r)+"\"}";}
double percentileMs(std::vector<double> values,double percentile){if(values.empty())return 0.0;std::sort(values.begin(),values.end());const size_t index=static_cast<size_t>(std::ceil((percentile/100.0)*static_cast<double>(values.size())))-1;return values[std::min(index,values.size()-1)];}
bool hasExt(VkPhysicalDevice p,const char* name){uint32_t n=0;vkEnumerateDeviceExtensionProperties(p,nullptr,&n,nullptr);std::vector<VkExtensionProperties> e(n);if(n)vkEnumerateDeviceExtensionProperties(p,nullptr,&n,e.data());for(auto&x:e)if(std::string(x.extensionName)==name)return true;return false;}
struct SurfaceRun {
 ANativeWindow* window=nullptr; VkInstance instance=VK_NULL_HANDLE; VkSurfaceKHR surface=VK_NULL_HANDLE;
 VkPhysicalDevice physical=VK_NULL_HANDLE; VkDevice device=VK_NULL_HANDLE; VkQueue queue=VK_NULL_HANDLE;
 VkBuffer vertexBuffer=VK_NULL_HANDLE; VkDeviceMemory vertexMemory=VK_NULL_HANDLE;
 uint32_t family=0; VkSwapchainKHR swapchain=VK_NULL_HANDLE; VkFormat format=VK_FORMAT_UNDEFINED;
 VkExtent2D extent{}; VkCommandPool pool=VK_NULL_HANDLE; std::vector<VkCommandBuffer> commands;
 std::vector<VkImageView> views; std::vector<VkFramebuffer> framebuffers; VkRenderPass renderPass=VK_NULL_HANDLE;
 VkShaderModule vert=VK_NULL_HANDLE,frag=VK_NULL_HANDLE; VkPipelineLayout pipelineLayout=VK_NULL_HANDLE; VkPipeline pipeline=VK_NULL_HANDLE; VkQueryPool timestampQueries=VK_NULL_HANDLE; uint32_t timestampValidBits=0; double timestampPeriodNs=0.0;
 std::vector<VkImage> images; std::vector<VkSemaphore> acquired,finished; std::vector<VkFence> fences;
};
void cleanup(SurfaceRun&g){
 if(g.device)vkDeviceWaitIdle(g.device);
 if(g.device){if(g.timestampQueries)vkDestroyQueryPool(g.device,g.timestampQueries,nullptr);if(g.vertexBuffer)vkDestroyBuffer(g.device,g.vertexBuffer,nullptr);if(g.vertexMemory)vkFreeMemory(g.device,g.vertexMemory,nullptr);if(g.pipeline)vkDestroyPipeline(g.device,g.pipeline,nullptr);if(g.pipelineLayout)vkDestroyPipelineLayout(g.device,g.pipelineLayout,nullptr);if(g.vert)vkDestroyShaderModule(g.device,g.vert,nullptr);if(g.frag)vkDestroyShaderModule(g.device,g.frag,nullptr);for(auto x:g.framebuffers)if(x)vkDestroyFramebuffer(g.device,x,nullptr);if(g.renderPass)vkDestroyRenderPass(g.device,g.renderPass,nullptr);for(auto x:g.views)if(x)vkDestroyImageView(g.device,x,nullptr);for(auto x:g.fences)if(x)vkDestroyFence(g.device,x,nullptr);for(auto x:g.acquired)if(x)vkDestroySemaphore(g.device,x,nullptr);for(auto x:g.finished)if(x)vkDestroySemaphore(g.device,x,nullptr);if(g.pool)vkDestroyCommandPool(g.device,g.pool,nullptr);if(g.swapchain)vkDestroySwapchainKHR(g.device,g.swapchain,nullptr);vkDestroyDevice(g.device,nullptr);}
 if(g.surface&&g.instance)vkDestroySurfaceKHR(g.instance,g.surface,nullptr);
 if(g.instance)vkDestroyInstance(g.instance,nullptr);
 if(g.window)ANativeWindow_release(g.window);
}

VkResult createTrianglePipeline(SurfaceRun& g){
 g.views.resize(g.images.size());g.framebuffers.resize(g.images.size());
 for(size_t i=0;i<g.images.size();i++){VkImageViewCreateInfo vi{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};vi.image=g.images[i];vi.viewType=VK_IMAGE_VIEW_TYPE_2D;vi.format=g.format;vi.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};VkResult r=vkCreateImageView(g.device,&vi,nullptr,&g.views[i]);if(r)return r;}
 VkAttachmentDescription ad{};ad.format=g.format;ad.samples=VK_SAMPLE_COUNT_1_BIT;ad.loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR;ad.storeOp=VK_ATTACHMENT_STORE_OP_STORE;ad.stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE;ad.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE;ad.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED;ad.finalLayout=VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;
 VkAttachmentReference ar{0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};VkSubpassDescription sub{};sub.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS;sub.colorAttachmentCount=1;sub.pColorAttachments=&ar;
 VkSubpassDependency dep{};dep.srcSubpass=VK_SUBPASS_EXTERNAL;dep.dstSubpass=0;dep.srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;dep.dstStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;dep.dstAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
 VkRenderPassCreateInfo rp{VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};rp.attachmentCount=1;rp.pAttachments=&ad;rp.subpassCount=1;rp.pSubpasses=&sub;rp.dependencyCount=1;rp.pDependencies=&dep;VkResult r=vkCreateRenderPass(g.device,&rp,nullptr,&g.renderPass);if(r)return r;
 for(size_t i=0;i<g.views.size();i++){VkFramebufferCreateInfo fi{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};fi.renderPass=g.renderPass;fi.attachmentCount=1;fi.pAttachments=&g.views[i];fi.width=g.extent.width;fi.height=g.extent.height;fi.layers=1;r=vkCreateFramebuffer(g.device,&fi,nullptr,&g.framebuffers[i]);if(r)return r;}
 VkShaderModuleCreateInfo sm{VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};sm.codeSize=sizeof(peanuts_triangle_vert_spv);sm.pCode=peanuts_triangle_vert_spv;r=vkCreateShaderModule(g.device,&sm,nullptr,&g.vert);if(r)return r;sm.codeSize=sizeof(peanuts_triangle_frag_spv);sm.pCode=peanuts_triangle_frag_spv;r=vkCreateShaderModule(g.device,&sm,nullptr,&g.frag);if(r)return r;
 VkPipelineLayoutCreateInfo li{VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};r=vkCreatePipelineLayout(g.device,&li,nullptr,&g.pipelineLayout);if(r)return r;
 VkPipelineShaderStageCreateInfo stages[2]{};stages[0].sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;stages[0].stage=VK_SHADER_STAGE_VERTEX_BIT;stages[0].module=g.vert;stages[0].pName="main";stages[1].sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;stages[1].stage=VK_SHADER_STAGE_FRAGMENT_BIT;stages[1].module=g.frag;stages[1].pName="main";
 VkVertexInputBindingDescription vertexBinding{0,3u*sizeof(float),VK_VERTEX_INPUT_RATE_VERTEX};VkVertexInputAttributeDescription vertexAttribute{0,0,VK_FORMAT_R32G32B32_SFLOAT,0};VkPipelineVertexInputStateCreateInfo vertex{VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};vertex.vertexBindingDescriptionCount=1;vertex.pVertexBindingDescriptions=&vertexBinding;vertex.vertexAttributeDescriptionCount=1;vertex.pVertexAttributeDescriptions=&vertexAttribute;VkPipelineInputAssemblyStateCreateInfo assembly{VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO};assembly.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
 VkPipelineViewportStateCreateInfo viewport{VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};viewport.viewportCount=1;viewport.scissorCount=1;
 VkDynamicState dyns[]={VK_DYNAMIC_STATE_VIEWPORT,VK_DYNAMIC_STATE_SCISSOR};VkPipelineDynamicStateCreateInfo dynamic{VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO};dynamic.dynamicStateCount=2;dynamic.pDynamicStates=dyns;
 VkPipelineRasterizationStateCreateInfo raster{VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};raster.polygonMode=VK_POLYGON_MODE_FILL;raster.cullMode=VK_CULL_MODE_NONE;raster.frontFace=VK_FRONT_FACE_COUNTER_CLOCKWISE;raster.lineWidth=1.f;
 VkPipelineMultisampleStateCreateInfo ms{VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};ms.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT;
 VkPipelineColorBlendAttachmentState ba{};ba.colorWriteMask=VK_COLOR_COMPONENT_R_BIT|VK_COLOR_COMPONENT_G_BIT|VK_COLOR_COMPONENT_B_BIT|VK_COLOR_COMPONENT_A_BIT;VkPipelineColorBlendStateCreateInfo blend{VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};blend.attachmentCount=1;blend.pAttachments=&ba;
 VkGraphicsPipelineCreateInfo gp{VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};gp.stageCount=2;gp.pStages=stages;gp.pVertexInputState=&vertex;gp.pInputAssemblyState=&assembly;gp.pViewportState=&viewport;gp.pRasterizationState=&raster;gp.pMultisampleState=&ms;gp.pColorBlendState=&blend;gp.pDynamicState=&dynamic;gp.layout=g.pipelineLayout;gp.renderPass=g.renderPass;gp.subpass=0;
 return vkCreateGraphicsPipelines(g.device,VK_NULL_HANDLE,1,&gp,nullptr,&g.pipeline);
}

VkResult createTriangleVertexBuffer(SurfaceRun& g){
 const float vertices[]={0.0f,0.72f,0.0f, 0.72f,-0.62f,0.0f, -0.72f,-0.62f,0.0f};
 constexpr VkDeviceSize bytes=sizeof(vertices);
 VkBufferCreateInfo bi{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};bi.size=bytes;bi.usage=VK_BUFFER_USAGE_VERTEX_BUFFER_BIT;bi.sharingMode=VK_SHARING_MODE_EXCLUSIVE;
 VkResult r=vkCreateBuffer(g.device,&bi,nullptr,&g.vertexBuffer);if(r)return r;
 VkMemoryRequirements req{};vkGetBufferMemoryRequirements(g.device,g.vertexBuffer,&req);
 VkPhysicalDeviceMemoryProperties props{};vkGetPhysicalDeviceMemoryProperties(g.physical,&props);
 uint32_t memoryType=UINT32_MAX;
 for(uint32_t i=0;i<props.memoryTypeCount;i++){
  const VkMemoryPropertyFlags flags=props.memoryTypes[i].propertyFlags;
  if((req.memoryTypeBits&(1u<<i))&&(flags&VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)&&(flags&VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)){memoryType=i;break;}
 }
 if(memoryType==UINT32_MAX)return VK_ERROR_FEATURE_NOT_PRESENT;
 VkMemoryAllocateInfo ai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};ai.allocationSize=req.size;ai.memoryTypeIndex=memoryType;
 r=vkAllocateMemory(g.device,&ai,nullptr,&g.vertexMemory);if(r)return r;
 r=vkBindBufferMemory(g.device,g.vertexBuffer,g.vertexMemory,0);if(r)return r;
 void* mapped=nullptr;r=vkMapMemory(g.device,g.vertexMemory,0,bytes,0,&mapped);if(r)return r;
 std::memcpy(mapped,vertices,sizeof(vertices));vkUnmapMemory(g.device,g.vertexMemory);
 return VK_SUCCESS;
}

}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderSurface(JNIEnv* env,jobject,jobject javaSurface,jint requestedWidth,jint requestedHeight,jint requestedSeconds){
 g_stopRequested.store(false);g_testRunning.store(true);g_framesPresented.store(0);g_vkErrors.store(0);g_elapsedMs.store(0);g_lastVkResult.store(VK_SUCCESS);
 SurfaceRun g;g.window=ANativeWindow_fromSurface(env,javaSurface);if(!g.window)return env->NewStringUTF("{\"ok\":false,\"stage\":\"ANativeWindow_fromSurface\"}");
 const char* ie[]={VK_KHR_SURFACE_EXTENSION_NAME,VK_KHR_ANDROID_SURFACE_EXTENSION_NAME};
 VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};app.pApplicationName="Peanuts Atmosphere Presentation";app.apiVersion=VK_API_VERSION_1_0;
 VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};ici.pApplicationInfo=&app;ici.enabledExtensionCount=2;ici.ppEnabledExtensionNames=ie;
 VkResult r=vkCreateInstance(&ici,nullptr,&g.instance);if(r){cleanup(g);auto s=err("vkCreateInstance",r);return env->NewStringUTF(s.c_str());}
 VkAndroidSurfaceCreateInfoKHR sci{VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR};sci.window=g.window;r=vkCreateAndroidSurfaceKHR(g.instance,&sci,nullptr,&g.surface);if(r){cleanup(g);auto s=err("vkCreateAndroidSurfaceKHR",r);return env->NewStringUTF(s.c_str());}
 uint32_t pn=0;r=vkEnumeratePhysicalDevices(g.instance,&pn,nullptr);if(r||!pn){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"physicalDevices\"}");}
 std::vector<VkPhysicalDevice> ps(pn);vkEnumeratePhysicalDevices(g.instance,&pn,ps.data());bool selected=false;
 for(auto p:ps){if(!hasExt(p,VK_KHR_SWAPCHAIN_EXTENSION_NAME))continue;uint32_t qn=0;vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,nullptr);std::vector<VkQueueFamilyProperties> qs(qn);vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,qs.data());for(uint32_t q=0;q<qn;q++){VkBool32 present=VK_FALSE;vkGetPhysicalDeviceSurfaceSupportKHR(p,q,g.surface,&present);if(qs[q].queueCount&&(qs[q].queueFlags&VK_QUEUE_GRAPHICS_BIT)&&present){g.physical=p;g.family=q;selected=true;break;}}if(selected)break;}
 if(!selected){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"selectPresentQueue\",\"error\":\"No graphics queue supports this Android surface and swapchain\"}");}VkPhysicalDeviceProperties physicalProperties{};vkGetPhysicalDeviceProperties(g.physical,&physicalProperties);uint32_t timestampQueueCount=0;vkGetPhysicalDeviceQueueFamilyProperties(g.physical,&timestampQueueCount,nullptr);std::vector<VkQueueFamilyProperties> timestampQueues(timestampQueueCount);vkGetPhysicalDeviceQueueFamilyProperties(g.physical,&timestampQueueCount,timestampQueues.data());g.timestampValidBits=timestampQueues[g.family].timestampValidBits;g.timestampPeriodNs=physicalProperties.limits.timestampPeriod;
 float priority=1.f;VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};qci.queueFamilyIndex=g.family;qci.queueCount=1;qci.pQueuePriorities=&priority;const char* de[]={VK_KHR_SWAPCHAIN_EXTENSION_NAME};VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};dci.queueCreateInfoCount=1;dci.pQueueCreateInfos=&qci;dci.enabledExtensionCount=1;dci.ppEnabledExtensionNames=de;
 r=vkCreateDevice(g.physical,&dci,nullptr,&g.device);if(r){cleanup(g);auto s=err("vkCreateDevice",r);return env->NewStringUTF(s.c_str());}vkGetDeviceQueue(g.device,g.family,0,&g.queue);
 VkSurfaceCapabilitiesKHR caps{};r=vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g.physical,g.surface,&caps);if(r){cleanup(g);auto s=err("surfaceCapabilities",r);return env->NewStringUTF(s.c_str());}
 if(!(caps.supportedUsageFlags&VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT)){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceUsage\",\"error\":\"Surface does not support color-attachment swapchain images\"}");}
 uint32_t fn=0;r=vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,g.surface,&fn,nullptr);if(r||!fn){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceFormats\"}");}std::vector<VkSurfaceFormatKHR> formats(fn);vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,g.surface,&fn,formats.data());
 VkSurfaceFormatKHR chosen=formats[0];for(auto f:formats)if(f.format==VK_FORMAT_R8G8B8A8_UNORM||f.format==VK_FORMAT_B8G8R8A8_UNORM){chosen=f;break;}g.format=chosen.format;
 if(caps.currentExtent.width!=UINT32_MAX)g.extent=caps.currentExtent;else{g.extent.width=std::clamp(uint32_t(std::max(1,ANativeWindow_getWidth(g.window))),caps.minImageExtent.width,caps.maxImageExtent.width);g.extent.height=std::clamp(uint32_t(std::max(1,ANativeWindow_getHeight(g.window))),caps.minImageExtent.height,caps.maxImageExtent.height);}
 uint32_t imageCount=std::max(caps.minImageCount+1,2u);if(caps.maxImageCount&&imageCount>caps.maxImageCount)imageCount=caps.maxImageCount;
 VkSwapchainCreateInfoKHR sw{VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};sw.surface=g.surface;sw.minImageCount=imageCount;sw.imageFormat=chosen.format;sw.imageColorSpace=chosen.colorSpace;sw.imageExtent=g.extent;sw.imageArrayLayers=1;sw.imageUsage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;sw.imageSharingMode=VK_SHARING_MODE_EXCLUSIVE;sw.preTransform=caps.currentTransform;sw.compositeAlpha=(caps.supportedCompositeAlpha&VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR)?VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR:VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;sw.presentMode=VK_PRESENT_MODE_FIFO_KHR;sw.clipped=VK_TRUE;
 r=vkCreateSwapchainKHR(g.device,&sw,nullptr,&g.swapchain);if(r){cleanup(g);auto s=err("vkCreateSwapchainKHR",r);return env->NewStringUTF(s.c_str());}
 uint32_t actual=0;vkGetSwapchainImagesKHR(g.device,g.swapchain,&actual,nullptr);g.images.resize(actual);r=vkGetSwapchainImagesKHR(g.device,g.swapchain,&actual,g.images.data());if(r||!actual){cleanup(g);auto s=err("getSwapchainImages",r);return env->NewStringUTF(s.c_str());}
 r=createTrianglePipeline(g);if(r){cleanup(g);auto s=err("createTrianglePipeline",r);return env->NewStringUTF(s.c_str());}
 r=createTriangleVertexBuffer(g);if(r){cleanup(g);auto s=err("createTriangleVertexBuffer",r);return env->NewStringUTF(s.c_str());}
 VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};pci.queueFamilyIndex=g.family;pci.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;r=vkCreateCommandPool(g.device,&pci,nullptr,&g.pool);if(r){cleanup(g);auto s=err("commandPool",r);return env->NewStringUTF(s.c_str());}
 const uint32_t slots=2;g.commands.resize(slots);g.acquired.resize(slots);g.finished.resize(actual);g.fences.resize(slots);VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};cai.commandPool=g.pool;cai.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY;cai.commandBufferCount=slots;r=vkAllocateCommandBuffers(g.device,&cai,g.commands.data());if(r){cleanup(g);auto s=err("allocateCommandBuffers",r);return env->NewStringUTF(s.c_str());}
 VkSemaphoreCreateInfo sem{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};fci.flags=VK_FENCE_CREATE_SIGNALED_BIT;
 for(uint32_t i=0;i<slots;i++){r=vkCreateSemaphore(g.device,&sem,nullptr,&g.acquired[i]);if(!r)r=vkCreateFence(g.device,&fci,nullptr,&g.fences[i]);if(r){cleanup(g);auto s=err("createFrameSync",r);return env->NewStringUTF(s.c_str());}}
 for(uint32_t i=0;i<actual;i++){r=vkCreateSemaphore(g.device,&sem,nullptr,&g.finished[i]);if(r){cleanup(g);auto s=err("createPresentSemaphore",r);return env->NewStringUTF(s.c_str());}}if(g.timestampValidBits>0){VkQueryPoolCreateInfo queryInfo{VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO};queryInfo.queryType=VK_QUERY_TYPE_TIMESTAMP;queryInfo.queryCount=slots*2;r=vkCreateQueryPool(g.device,&queryInfo,nullptr,&g.timestampQueries);if(r){cleanup(g);auto s=err("createTimestampQueryPool",r);return env->NewStringUTF(s.c_str());}}
 uint64_t completed=0;uint64_t missed16Ms=0,missed33Ms=0;double maxFrameIntervalMs=0.0;std::vector<double> frameIntervalsMs,cpuSubmitMs,gpuExecutionMs;bool queryPending[2]={false,false};const char* failureStage="frameLoop";auto start=std::chrono::steady_clock::now();const int durationSeconds=std::clamp(requestedSeconds,1,3600);
 for(uint64_t frame=0;!g_stopRequested.load()&&std::chrono::duration_cast<std::chrono::seconds>(std::chrono::steady_clock::now()-start).count()<durationSeconds;frame++){const auto frameStart=std::chrono::steady_clock::now();uint32_t slot=frame%slots;failureStage="vkWaitForFences";r=vkWaitForFences(g.device,1,&g.fences[slot],VK_TRUE,10000000000ULL);if(r)break;if(g.timestampQueries&&queryPending[slot]){uint64_t timestamps[2]={};VkResult queryResult=vkGetQueryPoolResults(g.device,g.timestampQueries,slot*2,2,sizeof(timestamps),timestamps,sizeof(uint64_t),VK_QUERY_RESULT_64_BIT);if(queryResult==VK_SUCCESS){uint64_t delta=timestamps[1]-timestamps[0];if(g.timestampValidBits<64)delta&=((uint64_t(1)<<g.timestampValidBits)-1u);gpuExecutionMs.push_back(static_cast<double>(delta)*g.timestampPeriodNs/1000000.0);}queryPending[slot]=false;}uint32_t index=0;failureStage="vkAcquireNextImageKHR";r=vkAcquireNextImageKHR(g.device,g.swapchain,10000000000ULL,g.acquired[slot],VK_NULL_HANDLE,&index);if(r==VK_ERROR_OUT_OF_DATE_KHR)break;if(r!=VK_SUCCESS&&r!=VK_SUBOPTIMAL_KHR)break;vkResetFences(g.device,1,&g.fences[slot]);vkResetCommandBuffer(g.commands[slot],0);
  const auto cpuSubmitStart=std::chrono::steady_clock::now();failureStage="vkBeginCommandBuffer";VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};bi.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;r=vkBeginCommandBuffer(g.commands[slot],&bi);if(r)break;if(g.timestampQueries){vkCmdResetQueryPool(g.commands[slot],g.timestampQueries,slot*2,2);vkCmdWriteTimestamp(g.commands[slot],VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,g.timestampQueries,slot*2);}
  VkClearValue clear{};clear.color={{0.02f,0.03f,0.05f,1.f}};VkRenderPassBeginInfo rb{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};rb.renderPass=g.renderPass;rb.framebuffer=g.framebuffers[index];rb.renderArea={{0,0},g.extent};rb.clearValueCount=1;rb.pClearValues=&clear;vkCmdBeginRenderPass(g.commands[slot],&rb,VK_SUBPASS_CONTENTS_INLINE);VkViewport vp{0.f,0.f,float(g.extent.width),float(g.extent.height),0.f,1.f};VkRect2D sc{{0,0},g.extent};vkCmdSetViewport(g.commands[slot],0,1,&vp);vkCmdSetScissor(g.commands[slot],0,1,&sc);vkCmdBindPipeline(g.commands[slot],VK_PIPELINE_BIND_POINT_GRAPHICS,g.pipeline);VkDeviceSize vertexOffset=0;vkCmdBindVertexBuffers(g.commands[slot],0,1,&g.vertexBuffer,&vertexOffset);vkCmdDraw(g.commands[slot],3,1,0,0);vkCmdEndRenderPass(g.commands[slot]);if(g.timestampQueries){vkCmdWriteTimestamp(g.commands[slot],VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,g.timestampQueries,slot*2+1);queryPending[slot]=true;}
  failureStage="vkEndCommandBuffer";r=vkEndCommandBuffer(g.commands[slot]);if(r)break;VkPipelineStageFlags waitStage=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};submit.waitSemaphoreCount=1;submit.pWaitSemaphores=&g.acquired[slot];submit.pWaitDstStageMask=&waitStage;submit.commandBufferCount=1;submit.pCommandBuffers=&g.commands[slot];submit.signalSemaphoreCount=1;submit.pSignalSemaphores=&g.finished[index];failureStage="vkQueueSubmit";r=vkQueueSubmit(g.queue,1,&submit,g.fences[slot]);const double submitMs=std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-cpuSubmitStart).count();if(r)break;cpuSubmitMs.push_back(submitMs);
  failureStage="vkQueuePresentKHR";VkPresentInfoKHR present{VK_STRUCTURE_TYPE_PRESENT_INFO_KHR};present.waitSemaphoreCount=1;present.pWaitSemaphores=&g.finished[index];present.swapchainCount=1;present.pSwapchains=&g.swapchain;present.pImageIndices=&index;VkResult pr=vkQueuePresentKHR(g.queue,&present);if(pr!=VK_SUCCESS&&pr!=VK_SUBOPTIMAL_KHR){r=pr;break;}failureStage="frameLoop";const double frameIntervalMs=std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-frameStart).count();frameIntervalsMs.push_back(frameIntervalMs);maxFrameIntervalMs=std::max(maxFrameIntervalMs,frameIntervalMs);if(frameIntervalMs>16.6667)missed16Ms++;if(frameIntervalMs>33.3333)missed33Ms++;completed++;g_framesPresented.store(completed);g_elapsedMs.store(std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now()-start).count());
 }
 VkResult loopResult=r;if(loopResult!=VK_SUCCESS&&loopResult!=VK_SUBOPTIMAL_KHR)g_vkErrors.fetch_add(1);VkResult idleResult=vkDeviceWaitIdle(g.device);if(g.timestampQueries){for(uint32_t slot=0;slot<2;slot++)if(queryPending[slot]){uint64_t timestamps[2]={};VkResult queryResult=vkGetQueryPoolResults(g.device,g.timestampQueries,slot*2,2,sizeof(timestamps),timestamps,sizeof(uint64_t),VK_QUERY_RESULT_64_BIT);if(queryResult==VK_SUCCESS){uint64_t delta=timestamps[1]-timestamps[0];if(g.timestampValidBits<64)delta&=((uint64_t(1)<<g.timestampValidBits)-1u);gpuExecutionMs.push_back(static_cast<double>(delta)*g.timestampPeriodNs/1000000.0);}queryPending[slot]=false;}}if(loopResult==VK_SUCCESS||loopResult==VK_SUBOPTIMAL_KHR)loopResult=idleResult;auto elapsed=std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-start).count();g_elapsedMs.store(static_cast<int64_t>(elapsed));g_lastVkResult.store(loopResult);uint32_t width=g.extent.width,height=g.extent.height;uint32_t count=uint32_t(g.images.size());bool stopped=g_stopRequested.load();std::string stage=(loopResult==VK_SUCCESS||loopResult==VK_SUBOPTIMAL_KHR)?(stopped?"stopped":"durationComplete"):"presentLoop";const double gpuP50=percentileMs(gpuExecutionMs,50),gpuP95=percentileMs(gpuExecutionMs,95),gpuP99=percentileMs(gpuExecutionMs,99);const double gpuMax=gpuExecutionMs.empty()?0.0:*std::max_element(gpuExecutionMs.begin(),gpuExecutionMs.end());
 cleanup(g);g_testRunning.store(false);if(completed==0||(loopResult!=VK_SUCCESS&&loopResult!=VK_SUBOPTIMAL_KHR)){auto s=err(failureStage,loopResult==VK_SUCCESS?VK_ERROR_UNKNOWN:loopResult);return env->NewStringUTF(s.c_str());}
 std::ostringstream out;out<<"{\"ok\":true,\"renderer\":\"Android Vulkan swapchain triangle render/present\",\"framesPresented\":"<<completed<<",\"requestedSeconds\":"<<durationSeconds<<",\"stopped\":"<<(stopped?"true":"false")<<",\"vkErrors\":"<<g_vkErrors.load()<<",\"width\":"<<width<<",\"height\":"<<height<<",\"requestedWidth\":"<<requestedWidth<<",\"requestedHeight\":"<<requestedHeight<<",\"swapchainImages\":"<<count<<",\"frameSlots\":2,\"presentMode\":\"FIFO\",\"elapsedMs\":"<<elapsed<<",\"averageFrameIntervalMs\":"<<(elapsed/completed)<<",\"frameIntervalP50Ms\":"<<percentileMs(frameIntervalsMs,50)<<",\"frameIntervalP95Ms\":"<<percentileMs(frameIntervalsMs,95)<<",\"frameIntervalP99Ms\":"<<percentileMs(frameIntervalsMs,99)<<",\"frameIntervalMaxMs\":"<<maxFrameIntervalMs<<",\"framesOver16_67Ms\":"<<missed16Ms<<",\"framesOver33_33Ms\":"<<missed33Ms<<",\"cpuRecordSubmitP50Ms\":"<<percentileMs(cpuSubmitMs,50)<<",\"cpuRecordSubmitP95Ms\":"<<percentileMs(cpuSubmitMs,95)<<",\"cpuRecordSubmitP99Ms\":"<<percentileMs(cpuSubmitMs,99)<<",\"cpuRecordSubmitMaxMs\":"<<(cpuSubmitMs.empty()?0.0:*std::max_element(cpuSubmitMs.begin(),cpuSubmitMs.end()))<<",\"gpuTimestampSupported\":"<<(g.timestampQueries?"true":"false")<<",\"gpuTimestampSamples\":"<<gpuExecutionMs.size()<<",\"gpuExecutionP50Ms\":"<<gpuP50<<",\"gpuExecutionP95Ms\":"<<gpuP95<<",\"gpuExecutionP99Ms\":"<<gpuP99<<",\"gpuExecutionMaxMs\":"<<gpuMax<<",\"gpuTimingMethod\":\"vkCmdWriteTimestamp_top_of_pipe_to_bottom_of_pipe_inside_render_pass_workload\",\"frameTimingMethod\":\"host_wall_interval_including_acquire_submit_present\",\"cpuTimingMethod\":\"host_wall_time_command_record_through_queue_submit\",\"surface\":\"ANativeWindow\"}";auto result=out.str();return env->NewStringUTF(result.c_str());
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_stopSurface(JNIEnv*,jobject){g_stopRequested.store(true);}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_surfaceStats(JNIEnv* env,jobject){
 std::ostringstream out;out<<"{\"running\":"<<(g_testRunning.load()?"true":"false")<<",\"framesPresented\":"<<g_framesPresented.load()<<",\"vkErrors\":"<<g_vkErrors.load()<<",\"elapsedMs\":"<<g_elapsedMs.load()<<",\"lastVkResult\":"<<g_lastVkResult.load()<<"}";
 auto value=out.str();return env->NewStringUTF(value.c_str());
}
