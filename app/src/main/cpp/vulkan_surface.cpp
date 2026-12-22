#include <jni.h>
#include <vulkan/vulkan.h>
#include <vulkan/vulkan_android.h>
#include "triangle_shaders.h"
#include "present_cadence_schedule.h"
#include "presentation_timing_integrity.h"
#include "presentation_timing_drain_policy.h"
#include "presentation_interval_classification.h"
#include "vulkan_device_resources.h"
#include "peanuts_rust_core_ffi.h"
#include <android/native_window.h>
#include <android/native_window_jni.h>
#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <sstream>
#include <string>
#include <vector>
#include <atomic>
#include <cstring>
#include <utility>
#include <memory>
#include <cstdint>
#include <unordered_set>
#include <thread>

namespace {
std::atomic<bool> g_stopRequested{false};
std::atomic<bool> g_testRunning{false};
std::atomic<uint64_t> g_presentRequestsSubmitted{0};
// Queue submissions whose fences were most recently observed as not signalled.
std::atomic<uint64_t> g_pendingGpuSubmissions{0};
std::atomic<int64_t> g_pendingGpuFenceSampleTimeNs{0};
std::atomic<uint64_t> g_vkErrors{0};
std::atomic<int64_t> g_elapsedMs{0};
std::atomic<int> g_lastVkResult{VK_SUCCESS};
std::atomic<uint64_t> g_vulkanInstancesCreated{0},g_vulkanInstancesDestroyed{0},g_activeVulkanInstances{0};
std::atomic<uint64_t> g_vulkanDevicesCreated{0},g_vulkanDevicesDestroyed{0},g_activeVulkanDevices{0};
std::atomic<uint64_t> g_nativeWindowsAcquired{0},g_nativeWindowsReleased{0},g_activeNativeWindows{0};
std::atomic<uint64_t> g_surfaceCleanupFailures{0};
const char* vkResultName(VkResult r){switch(r){case VK_SUCCESS:return "VK_SUCCESS";case VK_SUBOPTIMAL_KHR:return "VK_SUBOPTIMAL_KHR";case VK_ERROR_OUT_OF_DATE_KHR:return "VK_ERROR_OUT_OF_DATE_KHR";case VK_ERROR_SURFACE_LOST_KHR:return "VK_ERROR_SURFACE_LOST_KHR";case VK_ERROR_NATIVE_WINDOW_IN_USE_KHR:return "VK_ERROR_NATIVE_WINDOW_IN_USE_KHR";case VK_ERROR_DEVICE_LOST:return "VK_ERROR_DEVICE_LOST";case VK_TIMEOUT:return "VK_TIMEOUT";case VK_NOT_READY:return "VK_NOT_READY";default:return "VK_OTHER_ERROR";}}
std::string err(const char* stage,VkResult r){return std::string("{\"ok\":false,\"stage\":\"")+stage+"\",\"vkResult\":"+std::to_string(r)+",\"vkResultName\":\""+vkResultName(r)+"\"}";}
double percentileMs(std::vector<double> values,double percentile){if(values.empty())return 0.0;std::sort(values.begin(),values.end());const size_t index=static_cast<size_t>(std::ceil((percentile/100.0)*static_cast<double>(values.size())))-1;return values[std::min(index,values.size()-1)];}
bool hasExt(VkPhysicalDevice p,const char* name){uint32_t n=0;vkEnumerateDeviceExtensionProperties(p,nullptr,&n,nullptr);std::vector<VkExtensionProperties> e(n);if(n)vkEnumerateDeviceExtensionProperties(p,nullptr,&n,e.data());for(auto&x:e)if(std::string(x.extensionName)==name)return true;return false;}
struct PresentationTimingRetirementEvent {
 uint64_t ordinal=0;
 bool surfaceReplacement=false;
 uint64_t requestsBeforeDrain=0,recordsBeforeDrain=0;
 uint64_t requestsAfterDrain=0,recordsAfterDrain=0;
 uint64_t polls=0,preDrainOutstandingRequests=0,unreturnedRequestsAfterDrain=0;
 uint64_t presentIdAtRetirement=0;
 VkResult queueWaitResult=VK_SUCCESS,presentWaitResult=VK_SUCCESS;
 bool presentWaitAttempted=false,presentWaitCompleted=false;
 double durationMs=0.0;
 bool completed=false;
};
struct SurfaceRun {
 void* rustGpuMemoryContext=nullptr;
 int32_t rustGpuMemoryBridgeStatus=-1;
 bool rustGpuMemoryBridgeSmokeTestPassed=false;
 ANativeWindow* window=nullptr; VkInstance instance=VK_NULL_HANDLE; VkSurfaceKHR surface=VK_NULL_HANDLE;
 VkPhysicalDevice physical=VK_NULL_HANDLE; VkDevice device=VK_NULL_HANDLE; VkQueue queue=VK_NULL_HANDLE;
 std::unique_ptr<peanuts::vulkan::VulkanDeviceResourceManager> deviceResources;
 VkBuffer vertexBuffer=VK_NULL_HANDLE; VkDeviceMemory vertexMemory=VK_NULL_HANDLE; peanuts::vulkan::VulkanResourceLease vertexBufferResource;
 uint32_t family=0; VkSwapchainKHR swapchain=VK_NULL_HANDLE; VkFormat format=VK_FORMAT_UNDEFINED;
 VkExtent2D extent{}; PFN_vkGetPastPresentationTimingGOOGLE getPastPresentationTiming=nullptr; PFN_vkGetRefreshCycleDurationGOOGLE getRefreshCycleDuration=nullptr; PFN_vkWaitForPresentKHR waitForPresent=nullptr; bool presentIdExtensionSupported=false,presentWaitExtensionSupported=false,presentIdFeatureQueried=false,presentWaitFeatureQueried=false,presentIdFeatureSupported=false,presentWaitFeatureSupported=false,presentIdEnabled=false,presentWaitEnabled=false; uint64_t nextPresentId=1,lastSwapchainPresentId=0; uint64_t refreshCycleDurationNs=0; std::vector<uint64_t> actualPresentationTimesNs; std::vector<uint32_t> actualPresentationIds; std::vector<std::pair<uint32_t,uint64_t>> actualPresentationSamples; uint64_t presentationTimingPolls=0; uint64_t presentationTimingRecordsReturned=0; uint64_t presentationTimingNonEmptyPolls=0; uint64_t presentationTimingEmptyPolls=0; uint64_t presentationTimingZeroActualTimeRecords=0; uint64_t presentationTimingIncompleteReads=0; uint64_t presentationTimingQueryFailures=0; uint64_t presentationTimingReadFailures=0; uint64_t presentationTimingReportedRecordsTotal=0; uint64_t presentationTimingMaxReportedBatch=0; uint64_t presentationTimingRecordsReadTotal=0; uint64_t presentationTimingMaxReadBatch=0; uint64_t presentationTimingDuplicateIds=0; uint64_t presentationTimingIncompleteRetryExhaustions=0; bool presentationTimingDrainLimitReached=false; uint64_t presentationTimingMailboxNotDisplayedRecords=0; uint64_t finalPresentationDrainPolls=0; double finalPresentationDrainDurationMs=0.0; bool finalPresentationDrainTimedOut=false,finalPresentationDrainStable=false; uint64_t presentTimingRequestsSubmitted=0; uint64_t currentSwapchainPresentationTimingRequests=0,currentSwapchainPresentationTimingRecordsReturned=0; uint64_t presentationTimingRetirementDrainCalls=0,presentationTimingRetirementDrainPolls=0,presentationTimingRetirementDrainQueueWaitFailures=0,presentationTimingRetirementDrainTimeouts=0,presentationTimingRetirementOutstandingRequests=0; double presentationTimingRetirementDrainDurationMs=0.0; uint64_t presentationTimingRetirementDrainCompletedCalls=0,presentationTimingRetirementPreDrainOutstandingRequests=0,presentationTimingRetirementPresentWaitCalls=0,presentationTimingRetirementPresentWaitSuccesses=0,presentationTimingRetirementPresentWaitTimeouts=0,presentationTimingRetirementPresentWaitFailures=0; VkResult presentationTimingRetirementLastPresentWaitResult=VK_SUCCESS; std::vector<PresentationTimingRetirementEvent> presentationTimingRetirementEvents; VkResult refreshCycleQueryResult=VK_SUCCESS; VkResult lastPresentationTimingQueryResult=VK_SUCCESS; VkResult lastPresentationTimingReadResult=VK_SUCCESS; VkCommandPool pool=VK_NULL_HANDLE; std::vector<VkCommandBuffer> commands;
 std::vector<VkImageView> views; std::vector<VkFramebuffer> framebuffers; VkRenderPass renderPass=VK_NULL_HANDLE; peanuts::vulkan::VulkanResourceLease renderPassResource; std::vector<peanuts::vulkan::VulkanResourceLease> viewResources,framebufferResources; std::vector<uint64_t> submissionSerials; std::string resourceError,lastRecreationStage;
 VkShaderModule vert=VK_NULL_HANDLE,frag=VK_NULL_HANDLE; VkPipelineLayout pipelineLayout=VK_NULL_HANDLE; VkPipeline pipeline=VK_NULL_HANDLE; VkQueryPool timestampQueries=VK_NULL_HANDLE; uint32_t timestampValidBits=0; double timestampPeriodNs=0.0;
 std::vector<VkImage> images; std::vector<VkSemaphore> acquired,finished; std::vector<VkFence> fences;
 uint64_t resourceSubmissionReservationsPrepared=0,resourceSubmissionReservationsCommitted=0;
 uint64_t resourceSubmissionReservationsCancelled=0;
 uint64_t resourceSubmissionFrameFenceRetirements=0,resourceSubmissionDeviceIdleRetirements=0;
 uint32_t requestedImageCountOption=0,requestedMode=0,lastWindowWidth=0,lastWindowHeight=0;
 VkPresentModeKHR selectedMode=VK_PRESENT_MODE_FIFO_KHR;
 uint64_t swapchainRecreations=0,surfaceRecreations=0,resizeEventsObserved=0;
 uint64_t outOfDateRecoveries=0,surfaceLostRecoveries=0,suboptimalRecoveries=0,forcedSwapchainRecreations=0,forcedSurfaceRecreations=0;
 uint64_t pendingSubmissionsAtRecreation=0,recreationDeviceIdleRetirements=0,rendererTeardownPendingSubmissions=0,rendererTeardownRetiredSubmissions=0;
 uint64_t unsignalledFencesAtRecreation=0;
 uint64_t unsignalledFencesBeforeShutdownDeviceIdle=0;
 uint64_t unsignalledFencesAfterShutdownDeviceIdle=0;
 uint64_t shutdownFenceStatusQueryFailuresBeforeIdle=0;
 uint64_t shutdownFenceStatusQueryFailuresAfterIdle=0;
 uint64_t shutdownTrackedSubmissionsMissingFence=0;
 VkResult shutdownDeviceWaitIdleResult=VK_SUCCESS;
 bool shutdownFenceStateValidated=false;
};
int32_t smokeTestRustGpuMemoryBridge(SurfaceRun& g) {
 void* context=nullptr;
 int32_t status=peanuts_rust_gpu_memory_context_create(
     g.instance,g.physical,g.device,0x1'0000'0000ULL,4096,65536,
     128ULL*1024ULL*1024ULL,&context);
 if(status!=0||context==nullptr)return status==0?-1:status;
 g.rustGpuMemoryContext=context;
 std::array<uint8_t,4096> bytes{};
 for(size_t i=0;i<bytes.size();++i)
  bytes[i]=static_cast<uint8_t>((i*37u+11u)&0xffu);
 PeanutsRustGpuAllocation allocation{};
 status=peanuts_rust_gpu_memory_allocate(context,bytes.data(),bytes.size(),256,0,&allocation);
 if(status==0){
  VkBuffer buffer=VK_NULL_HANDLE;
  static_assert(sizeof(buffer)==sizeof(allocation.buffer_handle),"VkBuffer handle must fit the arm64 bridge ABI");
  std::memcpy(&buffer,&allocation.buffer_handle,sizeof(buffer));
  if(buffer==VK_NULL_HANDLE||allocation.allocation_size<bytes.size())status=-7;
  PeanutsRustGpuAllocation forged=allocation;
  forged.buffer_handle^=1;
  const int32_t forgedReleaseStatus=peanuts_rust_gpu_memory_release(context,&forged);
  if(status==0&&forgedReleaseStatus!=-4)status=-8;
  const int32_t releaseStatus=peanuts_rust_gpu_memory_release(context,&allocation);
  if(status==0&&releaseStatus!=0)status=releaseStatus;
 }
 const int32_t destroyStatus=peanuts_rust_gpu_memory_context_destroy(context);
 if(destroyStatus==0)g.rustGpuMemoryContext=nullptr;
 else if(status==0)status=destroyStatus;
 g.rustGpuMemoryBridgeSmokeTestPassed=status==0;
 return status;
}

void cleanup(SurfaceRun&g){
 if(g.device&&vkDeviceWaitIdle(g.device)!=VK_SUCCESS)g_surfaceCleanupFailures.fetch_add(1,std::memory_order_relaxed);
 if(g.rustGpuMemoryContext){
  const int32_t status=peanuts_rust_gpu_memory_context_destroy(g.rustGpuMemoryContext);
  if(status==0)g.rustGpuMemoryContext=nullptr;
  else g_surfaceCleanupFailures.fetch_add(1,std::memory_order_relaxed);
 }
 if(g.deviceResources){
  const uint64_t last=g.deviceResources->lastSubmittedSerial();
  if(last>g.deviceResources->completedSerial()){
   std::string ignored;
   (void)g.deviceResources->collectCompletedSubmission(last,ignored);
  }
 }
 if(g.device){
  if(g.timestampQueries)vkDestroyQueryPool(g.device,g.timestampQueries,nullptr);
  if(g.pipeline)vkDestroyPipeline(g.device,g.pipeline,nullptr);
  if(g.pipelineLayout)vkDestroyPipelineLayout(g.device,g.pipelineLayout,nullptr);
  if(g.vert)vkDestroyShaderModule(g.device,g.vert,nullptr);
  if(g.frag)vkDestroyShaderModule(g.device,g.frag,nullptr);
  for(size_t i=0;i<g.framebuffers.size();++i){
   if(i<g.framebufferResources.size()&&g.framebufferResources[i])g.framebufferResources[i].reset();
   else if(g.framebuffers[i])vkDestroyFramebuffer(g.device,g.framebuffers[i],nullptr);
   g.framebuffers[i]=VK_NULL_HANDLE;
  }
  if(g.renderPassResource)g.renderPassResource.reset();
  else if(g.renderPass)vkDestroyRenderPass(g.device,g.renderPass,nullptr);
  g.renderPass=VK_NULL_HANDLE;
  for(size_t i=0;i<g.views.size();++i){
   if(i<g.viewResources.size()&&g.viewResources[i])g.viewResources[i].reset();
   else if(g.views[i])vkDestroyImageView(g.device,g.views[i],nullptr);
   g.views[i]=VK_NULL_HANDLE;
  }
  if(g.vertexBufferResource)g.vertexBufferResource.reset();
  else {
   if(g.vertexBuffer)vkDestroyBuffer(g.device,g.vertexBuffer,nullptr);
   if(g.vertexMemory)vkFreeMemory(g.device,g.vertexMemory,nullptr);
  }
  g.vertexBuffer=VK_NULL_HANDLE;g.vertexMemory=VK_NULL_HANDLE;
  if(g.deviceResources){
   std::string resetError;
   if(!g.deviceResources->resetAfterDeviceIdle(resetError))
    g_surfaceCleanupFailures.fetch_add(1,std::memory_order_relaxed);
   g.deviceResources.reset();
  }
  for(auto x:g.fences)if(x)vkDestroyFence(g.device,x,nullptr);
  for(auto x:g.acquired)if(x)vkDestroySemaphore(g.device,x,nullptr);
  for(auto x:g.finished)if(x)vkDestroySemaphore(g.device,x,nullptr);
  if(g.pool)vkDestroyCommandPool(g.device,g.pool,nullptr);
  if(g.swapchain)vkDestroySwapchainKHR(g.device,g.swapchain,nullptr);
  vkDestroyDevice(g.device,nullptr);
  g_vulkanDevicesDestroyed.fetch_add(1,std::memory_order_relaxed);
  g_activeVulkanDevices.fetch_sub(1,std::memory_order_relaxed);
 }
 if(g.surface&&g.instance)vkDestroySurfaceKHR(g.instance,g.surface,nullptr);
 if(g.instance){vkDestroyInstance(g.instance,nullptr);g_vulkanInstancesDestroyed.fetch_add(1,std::memory_order_relaxed);g_activeVulkanInstances.fetch_sub(1,std::memory_order_relaxed);}
 if(g.window){ANativeWindow_release(g.window);g_nativeWindowsReleased.fetch_add(1,std::memory_order_relaxed);g_activeNativeWindows.fetch_sub(1,std::memory_order_relaxed);}
}

VkResult createTrianglePipeline(SurfaceRun& g, std::string& pipelineError){
 if(!g.deviceResources){pipelineError="surfaceDeviceResourceManagerUnavailable";return VK_ERROR_INITIALIZATION_FAILED;}
 g.views.resize(g.images.size());g.framebuffers.resize(g.images.size());
 g.viewResources.resize(g.images.size());g.framebufferResources.resize(g.images.size());
 for(size_t i=0;i<g.images.size();i++){
  VkImageViewCreateInfo vi{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};vi.image=g.images[i];vi.viewType=VK_IMAGE_VIEW_TYPE_2D;vi.format=g.format;vi.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};
  VkResult r=vkCreateImageView(g.device,&vi,nullptr,&g.views[i]);if(r)return r;
  if(!g.deviceResources->adoptImageView(g.views[i],{},g.viewResources[i],pipelineError)){
   vkDestroyImageView(g.device,g.views[i],nullptr);g.views[i]=VK_NULL_HANDLE;return VK_ERROR_INITIALIZATION_FAILED;
  }
 }
 VkAttachmentDescription ad{};ad.format=g.format;ad.samples=VK_SAMPLE_COUNT_1_BIT;ad.loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR;ad.storeOp=VK_ATTACHMENT_STORE_OP_STORE;ad.stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE;ad.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE;ad.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED;ad.finalLayout=VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;
 VkAttachmentReference ar{0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};VkSubpassDescription sub{};sub.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS;sub.colorAttachmentCount=1;sub.pColorAttachments=&ar;
 VkSubpassDependency dep{};dep.srcSubpass=VK_SUBPASS_EXTERNAL;dep.dstSubpass=0;dep.srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;dep.dstStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;dep.dstAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
 VkRenderPassCreateInfo rp{VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};rp.attachmentCount=1;rp.pAttachments=&ad;rp.subpassCount=1;rp.pSubpasses=&sub;rp.dependencyCount=1;rp.pDependencies=&dep;VkResult r=vkCreateRenderPass(g.device,&rp,nullptr,&g.renderPass);if(r)return r;
 if(!g.deviceResources->adoptRenderPass(g.renderPass,g.renderPassResource,pipelineError)){
  vkDestroyRenderPass(g.device,g.renderPass,nullptr);g.renderPass=VK_NULL_HANDLE;return VK_ERROR_INITIALIZATION_FAILED;
 }
 for(size_t i=0;i<g.views.size();i++){
  VkFramebufferCreateInfo fi{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};fi.renderPass=g.renderPass;fi.attachmentCount=1;fi.pAttachments=&g.views[i];fi.width=g.extent.width;fi.height=g.extent.height;fi.layers=1;
  r=vkCreateFramebuffer(g.device,&fi,nullptr,&g.framebuffers[i]);if(r)return r;
  if(!g.deviceResources->adoptFramebuffer(g.framebuffers[i],
       {g.viewResources[i],g.renderPassResource},g.framebufferResources[i],pipelineError)){
   vkDestroyFramebuffer(g.device,g.framebuffers[i],nullptr);g.framebuffers[i]=VK_NULL_HANDLE;return VK_ERROR_INITIALIZATION_FAILED;
  }
 }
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
 if(!g.deviceResources){pipelineError="surfaceDeviceResourceManagerUnavailable";return VK_ERROR_INITIALIZATION_FAILED;}
 if(!g.deviceResources->pipelines().createGraphicsPipelineRaw(gp,g.pipeline,pipelineError))
  return VK_ERROR_INITIALIZATION_FAILED;
 return VK_SUCCESS;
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
 if(!g.deviceResources||!g.deviceResources->adoptBufferAllocation(
      g.vertexBuffer,g.vertexMemory,g.vertexBufferResource,g.resourceError))
  return VK_ERROR_INITIALIZATION_FAILED;
 return VK_SUCCESS;
}

VkResult destroySurfaceFrameSync(SurfaceRun& g) {
 if(g.device){
  for(auto fence:g.fences)if(fence)vkDestroyFence(g.device,fence,nullptr);
  for(auto semaphore:g.acquired)if(semaphore)vkDestroySemaphore(g.device,semaphore,nullptr);
  for(auto semaphore:g.finished)if(semaphore)vkDestroySemaphore(g.device,semaphore,nullptr);
  if(g.pool)vkDestroyCommandPool(g.device,g.pool,nullptr);
 }
 g.fences.clear();g.acquired.clear();g.finished.clear();g.commands.clear();g.pool=VK_NULL_HANDLE;
 return VK_SUCCESS;
}

VkResult createSurfaceFrameSync(SurfaceRun& g) {
 constexpr uint32_t slots=2;
 VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
 pci.queueFamilyIndex=g.family;
 pci.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT;
 VkResult r=vkCreateCommandPool(g.device,&pci,nullptr,&g.pool);
 if(r)return r;
 g.commands.resize(slots);g.acquired.resize(slots);g.fences.resize(slots);
 g.finished.resize(g.images.size());g.submissionSerials.assign(slots,0);
 VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
 cai.commandPool=g.pool;cai.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY;cai.commandBufferCount=slots;
 r=vkAllocateCommandBuffers(g.device,&cai,g.commands.data());
 if(r)return r;
 VkSemaphoreCreateInfo sem{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
 VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};fci.flags=VK_FENCE_CREATE_SIGNALED_BIT;
 for(uint32_t i=0;i<slots;i++){
  r=vkCreateSemaphore(g.device,&sem,nullptr,&g.acquired[i]);if(r)return r;
  r=vkCreateFence(g.device,&fci,nullptr,&g.fences[i]);if(r)return r;
 }
 for(size_t i=0;i<g.finished.size();i++){
  r=vkCreateSemaphore(g.device,&sem,nullptr,&g.finished[i]);if(r)return r;
 }
 return VK_SUCCESS;
}

void destroySurfaceSwapchainResources(SurfaceRun& g) {
 if(!g.device)return;
 if(g.pipeline){vkDestroyPipeline(g.device,g.pipeline,nullptr);g.pipeline=VK_NULL_HANDLE;}
 if(g.pipelineLayout){vkDestroyPipelineLayout(g.device,g.pipelineLayout,nullptr);g.pipelineLayout=VK_NULL_HANDLE;}
 if(g.vert){vkDestroyShaderModule(g.device,g.vert,nullptr);g.vert=VK_NULL_HANDLE;}
 if(g.frag){vkDestroyShaderModule(g.device,g.frag,nullptr);g.frag=VK_NULL_HANDLE;}
 for(size_t i=0;i<g.framebuffers.size();++i){
  if(i<g.framebufferResources.size()&&g.framebufferResources[i])g.framebufferResources[i].reset();
  else if(g.framebuffers[i])vkDestroyFramebuffer(g.device,g.framebuffers[i],nullptr);
 }
 g.framebufferResources.clear();g.framebuffers.clear();
 if(g.renderPassResource)g.renderPassResource.reset();
 else if(g.renderPass)vkDestroyRenderPass(g.device,g.renderPass,nullptr);
 g.renderPass=VK_NULL_HANDLE;
 for(size_t i=0;i<g.views.size();++i){
  if(i<g.viewResources.size()&&g.viewResources[i])g.viewResources[i].reset();
  else if(g.views[i])vkDestroyImageView(g.device,g.views[i],nullptr);
 }
 g.viewResources.clear();g.views.clear();g.images.clear();
}

VkResult recreateSurfaceSwapchain(SurfaceRun& g, bool recreateSurface,
                                  uint64_t& pendingRetired) {
 pendingRetired=0;
 g.lastRecreationStage="validateInputs";
 if(!g.device||!g.instance||!g.window||!g.deviceResources)
  return VK_ERROR_INITIALIZATION_FAILED;

 // Observe fence readiness before waiting idle. This distinguishes actual
 // unsignalled GPU work from lease records that are merely awaiting collection.
 for(size_t slot=0;slot<g.submissionSerials.size();++slot){
  if(g.submissionSerials[slot]&&slot<g.fences.size()&&g.fences[slot]&&
     vkGetFenceStatus(g.device,g.fences[slot])==VK_NOT_READY)
   ++g.unsignalledFencesAtRecreation;
 }
 // A full device-idle point protects every old swapchain image, framebuffer,
 // command buffer, and per-frame binary semaphore before their owners are reset.
 g.lastRecreationStage="vkDeviceWaitIdle";
 VkResult r=vkDeviceWaitIdle(g.device);
 if(r!=VK_SUCCESS)return r;
 for(size_t slot=0;slot<g.submissionSerials.size();++slot){
  uint64_t& serial=g.submissionSerials[slot];
  if(serial){
   ++pendingRetired;
   if(serial>g.deviceResources->completedSerial()){
    g.lastRecreationStage="collectCompletedSubmission";
    std::string collectError;
    if(!g.deviceResources->collectCompletedSubmission(serial,collectError))
     return VK_ERROR_INITIALIZATION_FAILED;
    ++g.recreationDeviceIdleRetirements;
   }
   serial=0;
  }
 }
 g.pendingSubmissionsAtRecreation+=pendingRetired;

 // Android WSI allows only one VkSurfaceKHR to own a given ANativeWindow.
 // A replacement surface must therefore be created only after the old surface
 // and its swapchain have been retired. Same-surface swapchain rebuilds keep
 // their oldSwapchain alive until the replacement swapchain is ready below.
 if(recreateSurface){
  destroySurfaceFrameSync(g);
  destroySurfaceSwapchainResources(g);
  if(g.swapchain){
   vkDestroySwapchainKHR(g.device,g.swapchain,nullptr);
   g.swapchain=VK_NULL_HANDLE;
  }
  if(g.surface){
   vkDestroySurfaceKHR(g.instance,g.surface,nullptr);
   g.surface=VK_NULL_HANDLE;
  }
  VkAndroidSurfaceCreateInfoKHR sci{VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR};
  sci.window=g.window;
  g.lastRecreationStage="vkCreateAndroidSurfaceKHR";
  r=vkCreateAndroidSurfaceKHR(g.instance,&sci,nullptr,&g.surface);
  if(r!=VK_SUCCESS)return r;
 }
 VkSurfaceKHR candidateSurface=g.surface;
 if(!candidateSurface)return VK_ERROR_SURFACE_LOST_KHR;
 VkBool32 presentSupported=VK_FALSE;
 g.lastRecreationStage="vkGetPhysicalDeviceSurfaceSupportKHR";
 r=vkGetPhysicalDeviceSurfaceSupportKHR(g.physical,g.family,candidateSurface,&presentSupported);
 if(r!=VK_SUCCESS||!presentSupported){
  return r==VK_SUCCESS?VK_ERROR_SURFACE_LOST_KHR:r;
 }

 VkSurfaceCapabilitiesKHR caps{};
 g.lastRecreationStage="vkGetPhysicalDeviceSurfaceCapabilitiesKHR";
 r=vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g.physical,candidateSurface,&caps);
 if(r!=VK_SUCCESS){
  return r;
 }
 if(!(caps.supportedUsageFlags&VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT)){
  return VK_ERROR_FORMAT_NOT_SUPPORTED;
 }

 uint32_t formatCount=0;
 g.lastRecreationStage="vkGetPhysicalDeviceSurfaceFormatsKHR(count)";
 r=vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,candidateSurface,&formatCount,nullptr);
 if(r!=VK_SUCCESS||formatCount==0){
  return r==VK_SUCCESS?VK_ERROR_FORMAT_NOT_SUPPORTED:r;
 }
 std::vector<VkSurfaceFormatKHR> formats(formatCount);
 g.lastRecreationStage="vkGetPhysicalDeviceSurfaceFormatsKHR(data)";
 r=vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,candidateSurface,&formatCount,formats.data());
 if(r!=VK_SUCCESS){
  return r;
 }
 formats.resize(formatCount);
 VkSurfaceFormatKHR chosen=formats.front();
 for(const auto& format:formats){
  if(format.format==VK_FORMAT_R8G8B8A8_UNORM||format.format==VK_FORMAT_B8G8R8A8_UNORM){
   chosen=format;break;
  }
 }
 uint32_t modeCount=0;
 g.lastRecreationStage="vkGetPhysicalDeviceSurfacePresentModesKHR(count)";
 r=vkGetPhysicalDeviceSurfacePresentModesKHR(g.physical,candidateSurface,&modeCount,nullptr);
 if(r!=VK_SUCCESS||modeCount==0){
  return r==VK_SUCCESS?VK_ERROR_INITIALIZATION_FAILED:r;
 }
 std::vector<VkPresentModeKHR> modes(modeCount);
 g.lastRecreationStage="vkGetPhysicalDeviceSurfacePresentModesKHR(data)";
 r=vkGetPhysicalDeviceSurfacePresentModesKHR(g.physical,candidateSurface,&modeCount,modes.data());
 if(r!=VK_SUCCESS){
  return r;
 }
 const VkPresentModeKHR desired=g.requestedMode==1?VK_PRESENT_MODE_MAILBOX_KHR:VK_PRESENT_MODE_FIFO_KHR;
 const bool requestedSupported=std::find(modes.begin(),modes.end(),desired)!=modes.end();
 const VkPresentModeKHR mode=(g.requestedMode==1&&requestedSupported)?VK_PRESENT_MODE_MAILBOX_KHR:VK_PRESENT_MODE_FIFO_KHR;
 VkExtent2D extent{};
 if(caps.currentExtent.width!=UINT32_MAX)extent=caps.currentExtent;
 else{
  extent.width=std::clamp(uint32_t(std::max(1,ANativeWindow_getWidth(g.window))),
                          caps.minImageExtent.width,caps.maxImageExtent.width);
  extent.height=std::clamp(uint32_t(std::max(1,ANativeWindow_getHeight(g.window))),
                           caps.minImageExtent.height,caps.maxImageExtent.height);
 }
 if(extent.width==0||extent.height==0){
  return VK_ERROR_OUT_OF_DATE_KHR;
 }
 uint32_t imageCount=g.requestedImageCountOption?
     g.requestedImageCountOption:std::max(caps.minImageCount+1,2u);
 imageCount=std::max(imageCount,caps.minImageCount);
 if(caps.maxImageCount&&imageCount>caps.maxImageCount)imageCount=caps.maxImageCount;
 const VkCompositeAlphaFlagBitsKHR alphaCandidates[]={
  VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR,VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
  VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR,VK_COMPOSITE_ALPHA_POST_MULTIPLIED_BIT_KHR};
 VkCompositeAlphaFlagBitsKHR alpha=VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;
 bool alphaFound=false;
 for(const auto candidate:alphaCandidates)if(caps.supportedCompositeAlpha&candidate){alpha=candidate;alphaFound=true;break;}
 if(!alphaFound){
  return VK_ERROR_FEATURE_NOT_PRESENT;
 }

 VkSwapchainCreateInfoKHR sw{VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};
 sw.surface=candidateSurface;sw.minImageCount=imageCount;sw.imageFormat=chosen.format;
 sw.imageColorSpace=chosen.colorSpace;sw.imageExtent=extent;sw.imageArrayLayers=1;
 sw.imageUsage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;sw.imageSharingMode=VK_SHARING_MODE_EXCLUSIVE;
 sw.preTransform=caps.currentTransform;sw.compositeAlpha=alpha;sw.presentMode=mode;sw.clipped=VK_TRUE;
 // oldSwapchain must be null when the surface itself has been replaced.
 sw.oldSwapchain=recreateSurface?VK_NULL_HANDLE:g.swapchain;
 VkSwapchainKHR replacement=VK_NULL_HANDLE;
 g.lastRecreationStage="vkCreateSwapchainKHR";
 r=vkCreateSwapchainKHR(g.device,&sw,nullptr,&replacement);
 if(r!=VK_SUCCESS){
  return r;
 }
 uint32_t actual=0;
 g.lastRecreationStage="vkGetSwapchainImagesKHR(count)";
 r=vkGetSwapchainImagesKHR(g.device,replacement,&actual,nullptr);
 if(r!=VK_SUCCESS||actual==0){
  vkDestroySwapchainKHR(g.device,replacement,nullptr);
  return r==VK_SUCCESS?VK_ERROR_INITIALIZATION_FAILED:r;
 }
 std::vector<VkImage> newImages(actual);
 g.lastRecreationStage="vkGetSwapchainImagesKHR(data)";
 r=vkGetSwapchainImagesKHR(g.device,replacement,&actual,newImages.data());
 if(r!=VK_SUCCESS||actual==0){
  vkDestroySwapchainKHR(g.device,replacement,nullptr);
  return r==VK_SUCCESS?VK_ERROR_INITIALIZATION_FAILED:r;
 }
 newImages.resize(actual);

 // New swapchain creation has succeeded. On the same surface, now retire
 // the old swapchain and its dependent objects. During surface reacquisition,
 // those old objects were already retired before creating the new VkSurfaceKHR.
 if(!recreateSurface){
  destroySurfaceFrameSync(g);
  destroySurfaceSwapchainResources(g);
  if(g.swapchain)vkDestroySwapchainKHR(g.device,g.swapchain,nullptr);
 }
 g.swapchain=replacement;
 if(recreateSurface)++g.surfaceRecreations;
 g.images=std::move(newImages);
 g.extent=extent;g.format=chosen.format;g.selectedMode=mode;
 std::string pipelineError;
 g.lastRecreationStage="createTrianglePipeline";
 r=createTrianglePipeline(g,pipelineError);
 if(r)return r;
 g.lastRecreationStage="createSurfaceFrameSync";
 r=createSurfaceFrameSync(g);
 if(r)return r;
 g.lastRecreationStage="complete";
 ++g.swapchainRecreations;
 return VK_SUCCESS;
}

}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderSurface(JNIEnv* env,jobject,jobject javaSurface,jint requestedWidth,jint requestedHeight,jint requestedSeconds,jint requestedMode,jint requestedImageCountOption,jint requestedRefreshRateHz,jint requestedLifecycleCycles,jint requestedPacingFps){
 bool expectedIdle=false;if(!g_testRunning.compare_exchange_strong(expectedIdle,true,std::memory_order_acq_rel))return env->NewStringUTF("{\"ok\":false,\"stage\":\"rendererAlreadyRunning\"}");g_stopRequested.store(false,std::memory_order_release);struct RunningFlagReset{~RunningFlagReset(){g_testRunning.store(false,std::memory_order_release);}} runningFlagReset;g_presentRequestsSubmitted.store(0);g_pendingGpuSubmissions.store(0);g_pendingGpuFenceSampleTimeNs.store(0);g_vkErrors.store(0);g_elapsedMs.store(0);g_lastVkResult.store(VK_SUCCESS);
 SurfaceRun g;g.requestedMode=static_cast<uint32_t>(requestedMode);g.requestedImageCountOption=requestedImageCountOption>0?static_cast<uint32_t>(requestedImageCountOption):0;g.window=ANativeWindow_fromSurface(env,javaSurface);if(!g.window)return env->NewStringUTF("{\"ok\":false,\"stage\":\"ANativeWindow_fromSurface\"}");g_nativeWindowsAcquired.fetch_add(1,std::memory_order_relaxed);g_activeNativeWindows.fetch_add(1,std::memory_order_relaxed);g.lastWindowWidth=static_cast<uint32_t>(std::max(1,ANativeWindow_getWidth(g.window)));g.lastWindowHeight=static_cast<uint32_t>(std::max(1,ANativeWindow_getHeight(g.window)));
 const char* ie[]={VK_KHR_SURFACE_EXTENSION_NAME,VK_KHR_ANDROID_SURFACE_EXTENSION_NAME};
 uint32_t loaderApiVersion=VK_API_VERSION_1_0;
 auto enumerateInstanceVersion=reinterpret_cast<PFN_vkEnumerateInstanceVersion>(vkGetInstanceProcAddr(VK_NULL_HANDLE,"vkEnumerateInstanceVersion"));
 if(enumerateInstanceVersion) (void)enumerateInstanceVersion(&loaderApiVersion);
 const uint32_t requestedInstanceApiVersion=loaderApiVersion>=VK_API_VERSION_1_1?VK_API_VERSION_1_1:VK_API_VERSION_1_0;
 VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};app.pApplicationName="Peanuts Atmosphere Presentation";app.apiVersion=requestedInstanceApiVersion;
 VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};ici.pApplicationInfo=&app;ici.enabledExtensionCount=2;ici.ppEnabledExtensionNames=ie;
 VkResult r=vkCreateInstance(&ici,nullptr,&g.instance);if(r){cleanup(g);auto s=err("vkCreateInstance",r);return env->NewStringUTF(s.c_str());}g_vulkanInstancesCreated.fetch_add(1,std::memory_order_relaxed);g_activeVulkanInstances.fetch_add(1,std::memory_order_relaxed);
 VkAndroidSurfaceCreateInfoKHR sci{VK_STRUCTURE_TYPE_ANDROID_SURFACE_CREATE_INFO_KHR};sci.window=g.window;r=vkCreateAndroidSurfaceKHR(g.instance,&sci,nullptr,&g.surface);if(r){cleanup(g);auto s=err("vkCreateAndroidSurfaceKHR",r);return env->NewStringUTF(s.c_str());}
 uint32_t pn=0;r=vkEnumeratePhysicalDevices(g.instance,&pn,nullptr);if(r||!pn){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"physicalDevices\"}");}
 std::vector<VkPhysicalDevice> ps(pn);r=vkEnumeratePhysicalDevices(g.instance,&pn,ps.data());if(r){cleanup(g);auto s=err("enumeratePhysicalDevices",r);return env->NewStringUTF(s.c_str());}bool selected=false;
 for(auto p:ps){if(!hasExt(p,VK_KHR_SWAPCHAIN_EXTENSION_NAME))continue;uint32_t qn=0;vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,nullptr);std::vector<VkQueueFamilyProperties> qs(qn);vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,qs.data());for(uint32_t q=0;q<qn;q++){VkBool32 present=VK_FALSE;VkResult supportResult=vkGetPhysicalDeviceSurfaceSupportKHR(p,q,g.surface,&present);if(supportResult!=VK_SUCCESS)continue;if(qs[q].queueCount&&(qs[q].queueFlags&VK_QUEUE_GRAPHICS_BIT)&&present){g.physical=p;g.family=q;selected=true;break;}}if(selected)break;}
 if(!selected){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"selectPresentQueue\",\"error\":\"No graphics queue supports this Android surface and swapchain\"}");}VkPhysicalDeviceProperties physicalProperties{};vkGetPhysicalDeviceProperties(g.physical,&physicalProperties);uint32_t timestampQueueCount=0;vkGetPhysicalDeviceQueueFamilyProperties(g.physical,&timestampQueueCount,nullptr);std::vector<VkQueueFamilyProperties> timestampQueues(timestampQueueCount);vkGetPhysicalDeviceQueueFamilyProperties(g.physical,&timestampQueueCount,timestampQueues.data());g.timestampValidBits=timestampQueues[g.family].timestampValidBits;g.timestampPeriodNs=physicalProperties.limits.timestampPeriod;
 const bool displayTimingExtensionSupported=hasExt(g.physical,VK_GOOGLE_DISPLAY_TIMING_EXTENSION_NAME);
 g.presentIdExtensionSupported=hasExt(g.physical,VK_KHR_PRESENT_ID_EXTENSION_NAME);
 g.presentWaitExtensionSupported=hasExt(g.physical,VK_KHR_PRESENT_WAIT_EXTENSION_NAME);
 // VK_KHR_present_id is independently usable; VK_KHR_present_wait depends on it.
 // Query each feature only when its extension is advertised, rather than making
 // Present ID detection conditional on the optional Present Wait extension.
 const bool physicalDeviceFeatures2Available=
     requestedInstanceApiVersion>=VK_API_VERSION_1_1&&
     physicalProperties.apiVersion>=VK_API_VERSION_1_1;
 const bool queryPresentIdFeature=peanuts::presentation::presentIdFeatureShouldBeQueried(
     physicalDeviceFeatures2Available,g.presentIdExtensionSupported);
 const bool queryPresentWaitFeature=peanuts::presentation::presentWaitFeatureShouldBeQueried(
     physicalDeviceFeatures2Available,g.presentIdExtensionSupported,
     g.presentWaitExtensionSupported);
 if(queryPresentIdFeature){
  auto getPhysicalDeviceFeatures2=reinterpret_cast<PFN_vkGetPhysicalDeviceFeatures2>(vkGetInstanceProcAddr(g.instance,"vkGetPhysicalDeviceFeatures2"));
  if(getPhysicalDeviceFeatures2){
   VkPhysicalDevicePresentWaitFeaturesKHR presentWaitQuery{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_WAIT_FEATURES_KHR};
   VkPhysicalDevicePresentIdFeaturesKHR presentIdQuery{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_ID_FEATURES_KHR};
   if(queryPresentWaitFeature)presentIdQuery.pNext=&presentWaitQuery;
   VkPhysicalDeviceFeatures2 features2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2};features2.pNext=&presentIdQuery;
   getPhysicalDeviceFeatures2(g.physical,&features2);
   g.presentIdFeatureQueried=true;
   g.presentIdFeatureSupported=presentIdQuery.presentId==VK_TRUE;
   if(queryPresentWaitFeature){
    g.presentWaitFeatureQueried=true;
    g.presentWaitFeatureSupported=presentWaitQuery.presentWait==VK_TRUE;
   }
  }
 }
 g.presentIdEnabled=peanuts::presentation::presentIdCanBeEnabled(
     g.presentIdExtensionSupported,g.presentIdFeatureSupported);
 g.presentWaitEnabled=peanuts::presentation::presentWaitCanBeEnabled(
     g.presentIdEnabled,g.presentWaitExtensionSupported,g.presentWaitFeatureSupported);
 float priority=1.f;VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};qci.queueFamilyIndex=g.family;qci.queueCount=1;qci.pQueuePriorities=&priority;
 std::vector<const char*> deviceExtensions{VK_KHR_SWAPCHAIN_EXTENSION_NAME};if(displayTimingExtensionSupported)deviceExtensions.push_back(VK_GOOGLE_DISPLAY_TIMING_EXTENSION_NAME);
 if(g.presentIdEnabled)deviceExtensions.push_back(VK_KHR_PRESENT_ID_EXTENSION_NAME);
 if(g.presentWaitEnabled)deviceExtensions.push_back(VK_KHR_PRESENT_WAIT_EXTENSION_NAME);
 VkPhysicalDevicePresentWaitFeaturesKHR presentWaitEnable{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_WAIT_FEATURES_KHR};presentWaitEnable.presentWait=g.presentWaitEnabled?VK_TRUE:VK_FALSE;
 VkPhysicalDevicePresentIdFeaturesKHR presentIdEnable{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PRESENT_ID_FEATURES_KHR};presentIdEnable.presentId=g.presentIdEnabled?VK_TRUE:VK_FALSE;presentIdEnable.pNext=g.presentWaitEnabled?&presentWaitEnable:nullptr;
 VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};dci.pNext=g.presentIdEnabled?&presentIdEnable:nullptr;dci.queueCreateInfoCount=1;dci.pQueueCreateInfos=&qci;dci.enabledExtensionCount=static_cast<uint32_t>(deviceExtensions.size());dci.ppEnabledExtensionNames=deviceExtensions.data();
 r=vkCreateDevice(g.physical,&dci,nullptr,&g.device);if(r){cleanup(g);auto s=err("vkCreateDevice",r);return env->NewStringUTF(s.c_str());}g_vulkanDevicesCreated.fetch_add(1,std::memory_order_relaxed);g_activeVulkanDevices.fetch_add(1,std::memory_order_relaxed);vkGetDeviceQueue(g.device,g.family,0,&g.queue);
 g.rustGpuMemoryBridgeStatus=smokeTestRustGpuMemoryBridge(g);
 g.deviceResources=std::make_unique<peanuts::vulkan::VulkanDeviceResourceManager>(g.physical,g.device);
 std::string resourceError;
 if(!g.deviceResources->initialize(resourceError)){
  cleanup(g);
  std::string message="{\"ok\":false,\"stage\":\"deviceResourceManager\",\"detail\":\""+resourceError+"\"}";
  return env->NewStringUTF(message.c_str());
 }
 if(displayTimingExtensionSupported){g.getPastPresentationTiming=reinterpret_cast<PFN_vkGetPastPresentationTimingGOOGLE>(vkGetDeviceProcAddr(g.device,"vkGetPastPresentationTimingGOOGLE"));g.getRefreshCycleDuration=reinterpret_cast<PFN_vkGetRefreshCycleDurationGOOGLE>(vkGetDeviceProcAddr(g.device,"vkGetRefreshCycleDurationGOOGLE"));}
 if(g.presentWaitEnabled){g.waitForPresent=reinterpret_cast<PFN_vkWaitForPresentKHR>(vkGetDeviceProcAddr(g.device,"vkWaitForPresentKHR"));g.presentWaitEnabled=g.waitForPresent!=nullptr;}
 VkSurfaceCapabilitiesKHR caps{};r=vkGetPhysicalDeviceSurfaceCapabilitiesKHR(g.physical,g.surface,&caps);if(r){cleanup(g);auto s=err("surfaceCapabilities",r);return env->NewStringUTF(s.c_str());}
 uint32_t presentModeCount=0;r=vkGetPhysicalDeviceSurfacePresentModesKHR(g.physical,g.surface,&presentModeCount,nullptr);if(r||presentModeCount==0){cleanup(g);auto s=err("surfacePresentModes",r==VK_SUCCESS?VK_ERROR_INITIALIZATION_FAILED:r);return env->NewStringUTF(s.c_str());}std::vector<VkPresentModeKHR> supportedPresentModes(presentModeCount);r=vkGetPhysicalDeviceSurfacePresentModesKHR(g.physical,g.surface,&presentModeCount,supportedPresentModes.data());if(r){cleanup(g);auto s=err("surfacePresentModes",r);return env->NewStringUTF(s.c_str());}auto presentModeLabel=[](VkPresentModeKHR mode)->const char*{switch(mode){case VK_PRESENT_MODE_IMMEDIATE_KHR:return "IMMEDIATE";case VK_PRESENT_MODE_MAILBOX_KHR:return "MAILBOX";case VK_PRESENT_MODE_FIFO_KHR:return "FIFO";case VK_PRESENT_MODE_FIFO_RELAXED_KHR:return "FIFO_RELAXED";default:return "OTHER";}};std::ostringstream supportedModesJson;supportedModesJson<<"[";for(size_t i=0;i<supportedPresentModes.size();++i){if(i)supportedModesJson<<",";supportedModesJson<<"\""<<presentModeLabel(supportedPresentModes[i])<<"\"";}supportedModesJson<<"]";
 if(!(caps.supportedUsageFlags&VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT)){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceUsage\",\"error\":\"Surface does not support color-attachment swapchain images\"}");}
 uint32_t fn=0;r=vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,g.surface,&fn,nullptr);if(r||!fn){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceFormats\"}");}std::vector<VkSurfaceFormatKHR> formats(fn);r=vkGetPhysicalDeviceSurfaceFormatsKHR(g.physical,g.surface,&fn,formats.data());if(r){cleanup(g);auto s=err("surfaceFormats",r);return env->NewStringUTF(s.c_str());}formats.resize(fn);if(formats.empty()){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceFormats\",\"error\":\"No surface formats returned\"}");}
 VkSurfaceFormatKHR chosen=formats[0];for(auto f:formats)if(f.format==VK_FORMAT_R8G8B8A8_UNORM||f.format==VK_FORMAT_B8G8R8A8_UNORM){chosen=f;break;}g.format=chosen.format;
 if(caps.currentExtent.width!=UINT32_MAX)g.extent=caps.currentExtent;else{g.extent.width=std::clamp(uint32_t(std::max(1,ANativeWindow_getWidth(g.window))),caps.minImageExtent.width,caps.maxImageExtent.width);g.extent.height=std::clamp(uint32_t(std::max(1,ANativeWindow_getHeight(g.window))),caps.minImageExtent.height,caps.maxImageExtent.height);}
 const VkPresentModeKHR desiredMode=requestedMode==1?VK_PRESENT_MODE_MAILBOX_KHR:VK_PRESENT_MODE_FIFO_KHR;const bool requestedModeSupported=std::find(supportedPresentModes.begin(),supportedPresentModes.end(),desiredMode)!=supportedPresentModes.end();const VkPresentModeKHR selectedMode=requestedMode==1&&requestedModeSupported?VK_PRESENT_MODE_MAILBOX_KHR:VK_PRESENT_MODE_FIFO_KHR;g.selectedMode=selectedMode;const uint32_t autoImageCount=std::max(caps.minImageCount+1,2u);const uint32_t userImageCount=requestedImageCountOption>0?static_cast<uint32_t>(requestedImageCountOption):autoImageCount;uint32_t imageCount=std::max(userImageCount,caps.minImageCount);if(caps.maxImageCount&&imageCount>caps.maxImageCount)imageCount=caps.maxImageCount;const bool imageCountClamped=imageCount!=userImageCount;
 VkSwapchainCreateInfoKHR sw{VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR};sw.surface=g.surface;sw.minImageCount=imageCount;sw.imageFormat=chosen.format;sw.imageColorSpace=chosen.colorSpace;sw.imageExtent=g.extent;sw.imageArrayLayers=1;sw.imageUsage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;sw.imageSharingMode=VK_SHARING_MODE_EXCLUSIVE;sw.preTransform=caps.currentTransform;const VkCompositeAlphaFlagBitsKHR alphaCandidates[]={VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR,VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,VK_COMPOSITE_ALPHA_PRE_MULTIPLIED_BIT_KHR,VK_COMPOSITE_ALPHA_POST_MULTIPLIED_BIT_KHR};VkCompositeAlphaFlagBitsKHR selectedCompositeAlpha=VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR;bool compositeAlphaSelected=false;for(const auto candidate:alphaCandidates){if(caps.supportedCompositeAlpha&candidate){selectedCompositeAlpha=candidate;compositeAlphaSelected=true;break;}}if(!compositeAlphaSelected){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"surfaceCompositeAlpha\",\"error\":\"No supported composite alpha mode\"}");}sw.compositeAlpha=selectedCompositeAlpha;sw.presentMode=selectedMode;sw.clipped=VK_TRUE;
 r=vkCreateSwapchainKHR(g.device,&sw,nullptr,&g.swapchain);if(r){cleanup(g);auto s=err("vkCreateSwapchainKHR",r);return env->NewStringUTF(s.c_str());}
 uint32_t actual=0;r=vkGetSwapchainImagesKHR(g.device,g.swapchain,&actual,nullptr);if(r||!actual){cleanup(g);auto s=err("getSwapchainImageCount",r==VK_SUCCESS?VK_ERROR_INITIALIZATION_FAILED:r);return env->NewStringUTF(s.c_str());}g.images.resize(actual);r=vkGetSwapchainImagesKHR(g.device,g.swapchain,&actual,g.images.data());if(r||!actual){cleanup(g);auto s=err("getSwapchainImages",r);return env->NewStringUTF(s.c_str());}
 std::string pipelineError;
 r=createTrianglePipeline(g,pipelineError);if(r){
  cleanup(g);
  std::string message=err("createTrianglePipeline",r);
  if(!pipelineError.empty()){message.pop_back();message+=",\"detail\":\""+pipelineError+"\"}";}
  return env->NewStringUTF(message.c_str());
 }
 r=createTriangleVertexBuffer(g);if(r){cleanup(g);auto s=err("createTriangleVertexBuffer",r);return env->NewStringUTF(s.c_str());}
 const uint32_t slots=2;bool fencePending[2]={false,false};r=createSurfaceFrameSync(g);if(r){cleanup(g);auto s=err("createFrameSync",r);return env->NewStringUTF(s.c_str());}if(g.timestampValidBits>0){VkQueryPoolCreateInfo queryInfo{VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO};queryInfo.queryType=VK_QUERY_TYPE_TIMESTAMP;queryInfo.queryCount=slots*2;r=vkCreateQueryPool(g.device,&queryInfo,nullptr,&g.timestampQueries);if(r){cleanup(g);auto s=err("createTimestampQueryPool",r);return env->NewStringUTF(s.c_str());}}
 uint64_t completed=0;uint64_t missed16Ms=0,missed33Ms=0;double maxFrameIntervalMs=0.0;std::vector<double> frameIntervalsMs,frameStartIntervalsMs,pacingWaitMs,presentationTimingPollMs,cpuSubmitMs,gpuExecutionMs,fenceWaitMs,imageAcquireMs,presentCallMs;bool queryPending[2]={false,false};std::string failureStage="frameLoop";auto start=std::chrono::steady_clock::now();const int durationSeconds=std::clamp(requestedSeconds,1,3600);const bool pacingEnabled=requestedPacingFps>0;peanuts::presentation::PresentCadenceSchedule cadenceSchedule;if(pacingEnabled&&!cadenceSchedule.configure(static_cast<uint32_t>(requestedPacingFps),1u)){cleanup(g);return env->NewStringUTF("{\"ok\":false,\"stage\":\"invalidPacingRate\"}");}auto steadyNowNs=[](){return static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::steady_clock::now().time_since_epoch()).count());};if(pacingEnabled)cadenceSchedule.reset(steadyNowNs());uint64_t previousFrameStartNs=0,pacingLateFrames=0,pacingSkippedDeadlines=0;double pacingWaitTotalMs=0.0;std::unordered_set<uint32_t> seenPresentationIds;auto collectPastPresentationTimings=[&](){
   if(!g.getPastPresentationTiming)return;
   ++g.presentationTimingPolls;
   uint32_t available=0;
   VkResult queryResult=g.getPastPresentationTiming(g.device,g.swapchain,&available,nullptr);
   g.lastPresentationTimingQueryResult=queryResult;
   if(queryResult!=VK_SUCCESS){++g.presentationTimingQueryFailures;return;}
   g.presentationTimingReportedRecordsTotal+=available;
   g.presentationTimingMaxReportedBatch=std::max<uint64_t>(g.presentationTimingMaxReportedBatch,available);
   if(available==0){++g.presentationTimingEmptyPolls;return;}
   ++g.presentationTimingNonEmptyPolls;

   // VK_INCOMPLETE still returns the records that fit in the supplied array.
   // Consume those records before querying the remaining newly-available batch;
   // otherwise a partial read could discard valid actual-present timestamps.
   constexpr uint32_t kMaxIncompleteRetries=16;
   for(uint32_t attempt=0;attempt<kMaxIncompleteRetries&&available>0;++attempt){
    std::vector<VkPastPresentationTimingGOOGLE> timings(available);
    uint32_t written=available;
    const VkResult readResult=g.getPastPresentationTiming(g.device,g.swapchain,&written,timings.data());
    g.lastPresentationTimingReadResult=readResult;
    if(readResult!=VK_SUCCESS&&readResult!=VK_INCOMPLETE){
     ++g.presentationTimingReadFailures;
     return;
    }
    const uint32_t safeWritten=std::min<uint32_t>(written,static_cast<uint32_t>(timings.size()));
    g.presentationTimingRecordsReadTotal+=safeWritten;
    g.presentationTimingMaxReadBatch=std::max<uint64_t>(g.presentationTimingMaxReadBatch,safeWritten);
    for(uint32_t i=0;i<safeWritten;++i){
     const auto& timing=timings[i];
     if(!seenPresentationIds.insert(timing.presentID).second){
      ++g.presentationTimingDuplicateIds;
      continue;
     }
     g.actualPresentationIds.push_back(timing.presentID);
     ++g.presentationTimingRecordsReturned;
     ++g.currentSwapchainPresentationTimingRecordsReturned;
     if(timing.actualPresentTime==0)++g.presentationTimingZeroActualTimeRecords;
     if(g.selectedMode==VK_PRESENT_MODE_MAILBOX_KHR&&timing.actualPresentTime==0&&
        timing.earliestPresentTime==0)++g.presentationTimingMailboxNotDisplayedRecords;
     if(timing.actualPresentTime>0){
      g.actualPresentationTimesNs.push_back(timing.actualPresentTime);
      g.actualPresentationSamples.emplace_back(timing.presentID,timing.actualPresentTime);
     }
    }
    if(readResult==VK_SUCCESS)return;

    ++g.presentationTimingIncompleteReads;
    uint32_t remaining=0;
    const VkResult refreshResult=g.getPastPresentationTiming(g.device,g.swapchain,&remaining,nullptr);
    g.lastPresentationTimingQueryResult=refreshResult;
    if(refreshResult!=VK_SUCCESS){
     ++g.presentationTimingQueryFailures;
     return;
    }
    g.presentationTimingReportedRecordsTotal+=remaining;
    g.presentationTimingMaxReportedBatch=std::max<uint64_t>(g.presentationTimingMaxReportedBatch,remaining);
    available=remaining;
   }
   if(available>0){
    ++g.presentationTimingIncompleteRetryExhaustions;
    g.presentationTimingDrainLimitReached=true;
   }
  };
 auto drainPastPresentationTimingsBeforeRetirement=[&](bool surfaceReplacement)->VkResult{
  if(!g.getPastPresentationTiming||!g.swapchain)return VK_SUCCESS;
  ++g.presentationTimingRetirementDrainCalls;
  PresentationTimingRetirementEvent event{};
  event.ordinal=g.presentationTimingRetirementDrainCalls;
  event.surfaceReplacement=surfaceReplacement;
  event.requestsBeforeDrain=g.currentSwapchainPresentationTimingRequests;
  event.recordsBeforeDrain=g.currentSwapchainPresentationTimingRecordsReturned;
  event.preDrainOutstandingRequests=event.requestsBeforeDrain>event.recordsBeforeDrain?
      event.requestsBeforeDrain-event.recordsBeforeDrain:0;
  const uint64_t pollsBefore=g.presentationTimingRetirementDrainPolls;
  const auto drainStart=std::chrono::steady_clock::now();
  event.presentIdAtRetirement=g.lastSwapchainPresentId;
  const VkResult queueIdleResult=vkQueueWaitIdle(g.queue);
  event.queueWaitResult=queueIdleResult;
  if(queueIdleResult!=VK_SUCCESS){
   ++g.presentationTimingRetirementDrainQueueWaitFailures;
   event.requestsAfterDrain=g.currentSwapchainPresentationTimingRequests;
   event.recordsAfterDrain=g.currentSwapchainPresentationTimingRecordsReturned;
   event.unreturnedRequestsAfterDrain=event.requestsAfterDrain>event.recordsAfterDrain?
       event.requestsAfterDrain-event.recordsAfterDrain:0;
   event.polls=g.presentationTimingRetirementDrainPolls-pollsBefore;
   event.durationMs=std::chrono::duration<double,std::milli>(
       std::chrono::steady_clock::now()-drainStart).count();
   g.presentationTimingRetirementDrainDurationMs+=event.durationMs;
   g.presentationTimingRetirementPreDrainOutstandingRequests+=event.preDrainOutstandingRequests;
   g.presentationTimingRetirementEvents.push_back(event);
   return queueIdleResult;
  }
  if(g.presentWaitEnabled&&g.waitForPresent&&g.lastSwapchainPresentId>0){
   event.presentWaitAttempted=true;++g.presentationTimingRetirementPresentWaitCalls;
   event.presentWaitResult=g.waitForPresent(g.device,g.swapchain,g.lastSwapchainPresentId,1000000000ULL);
   g.presentationTimingRetirementLastPresentWaitResult=event.presentWaitResult;
   if(event.presentWaitResult==VK_SUCCESS){event.presentWaitCompleted=true;++g.presentationTimingRetirementPresentWaitSuccesses;}
   else if(event.presentWaitResult==VK_TIMEOUT)++g.presentationTimingRetirementPresentWaitTimeouts;
   else ++g.presentationTimingRetirementPresentWaitFailures;
  }
  auto lastUniqueRecordTime=std::chrono::steady_clock::now();
  constexpr auto kRetirementDrainQuietWindow=std::chrono::milliseconds(75);
  constexpr auto kRetirementDrainMaximum=std::chrono::milliseconds(1000);
  constexpr auto kRetirementDrainPollInterval=std::chrono::milliseconds(2);
  const auto drainMode=g.selectedMode==VK_PRESENT_MODE_MAILBOX_KHR?
      peanuts::presentation::PresentationTimingDrainMode::Mailbox:
      peanuts::presentation::PresentationTimingDrainMode::Fifo;
  auto drainComplete=[&](const auto& now){
   const auto quietMs=static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
       now-lastUniqueRecordTime).count());
   return peanuts::presentation::presentationTimingDrainComplete(
       drainMode,g.currentSwapchainPresentationTimingRequests,
       g.currentSwapchainPresentationTimingRecordsReturned,quietMs,
       static_cast<uint64_t>(kRetirementDrainQuietWindow.count()));
  };
  while(std::chrono::steady_clock::now()-drainStart<kRetirementDrainMaximum){
   const uint64_t recordsBefore=g.currentSwapchainPresentationTimingRecordsReturned;
   collectPastPresentationTimings();
   ++g.presentationTimingRetirementDrainPolls;
   const auto now=std::chrono::steady_clock::now();
   if(g.currentSwapchainPresentationTimingRecordsReturned>recordsBefore)
    lastUniqueRecordTime=now;
   if(drainComplete(now))break;
   std::this_thread::sleep_for(kRetirementDrainPollInterval);
  }
  const auto drainEnd=std::chrono::steady_clock::now();
  event.requestsAfterDrain=g.currentSwapchainPresentationTimingRequests;
  event.recordsAfterDrain=g.currentSwapchainPresentationTimingRecordsReturned;
  event.unreturnedRequestsAfterDrain=event.requestsAfterDrain>event.recordsAfterDrain?
      event.requestsAfterDrain-event.recordsAfterDrain:0;
  event.polls=g.presentationTimingRetirementDrainPolls-pollsBefore;
  event.durationMs=std::chrono::duration<double,std::milli>(drainEnd-drainStart).count();
  event.completed=peanuts::presentation::presentationRetirementEventComplete(
      drainComplete(drainEnd),g.presentWaitEnabled,event.presentWaitAttempted,event.presentWaitCompleted);
  g.presentationTimingRetirementDrainDurationMs+=event.durationMs;
  g.presentationTimingRetirementPreDrainOutstandingRequests+=event.preDrainOutstandingRequests;
  if(event.completed){
   ++g.presentationTimingRetirementDrainCompletedCalls;
  }else{
   ++g.presentationTimingRetirementDrainTimeouts;
   g.presentationTimingDrainLimitReached=true;
   if(drainMode==peanuts::presentation::PresentationTimingDrainMode::Fifo)
    g.presentationTimingRetirementOutstandingRequests+=event.unreturnedRequestsAfterDrain;
  }
  g.presentationTimingRetirementEvents.push_back(event);
  return VK_SUCCESS;
 };
 auto recreateWithPresentationTimingDrain=[&](bool recreateSurface,uint64_t& pendingRetired)->VkResult{
  const VkResult drainResult=drainPastPresentationTimingsBeforeRetirement(recreateSurface);
  if(drainResult!=VK_SUCCESS)return drainResult;
  const VkResult recreateResult=recreateSurfaceSwapchain(g,recreateSurface,pendingRetired);
  if(recreateResult==VK_SUCCESS){
   g.currentSwapchainPresentationTimingRequests=0;
   g.currentSwapchainPresentationTimingRecordsReturned=0;
   g.lastSwapchainPresentId=0;
  }
  return recreateResult;
 };
 const uint32_t lifecycleCycles=std::clamp<uint32_t>(requestedLifecycleCycles,0u,3u);uint32_t lifecycleCycleIndex=0;std::vector<std::chrono::steady_clock::time_point> lifecycleDeadlines;for(uint32_t i=0;i<lifecycleCycles;i++)lifecycleDeadlines.push_back(start+std::chrono::seconds((durationSeconds*int(i+1))/(int(lifecycleCycles)+1)));
 for(uint64_t frame=0;!g_stopRequested.load()&&std::chrono::duration_cast<std::chrono::seconds>(std::chrono::steady_clock::now()-start).count()<durationSeconds;frame++){
  if(pacingEnabled&&frame>0){
   const auto pacingWaitStart=std::chrono::steady_clock::now();
   uint64_t targetDeadlineNs=cadenceSchedule.advance();
   const uint64_t cadenceIntervalNs=std::max<uint64_t>(1,cadenceSchedule.baseIntervalNs());
   uint64_t currentNs=steadyNowNs();
   while(currentNs>targetDeadlineNs&&currentNs-targetDeadlineNs>cadenceIntervalNs){
    targetDeadlineNs=cadenceSchedule.advance();
    ++pacingSkippedDeadlines;
    currentNs=steadyNowNs();
   }
   if(currentNs<targetDeadlineNs){
    const auto deadline=std::chrono::steady_clock::time_point(
        std::chrono::duration_cast<std::chrono::steady_clock::duration>(
            std::chrono::nanoseconds(targetDeadlineNs)));
    std::this_thread::sleep_until(deadline);
   }
   constexpr uint64_t kPacingLateToleranceNs=500000ULL;
   const uint64_t afterWaitNs=steadyNowNs();
   if(afterWaitNs>targetDeadlineNs+kPacingLateToleranceNs)++pacingLateFrames;
   const double waitMs=std::chrono::duration<double,std::milli>(
       std::chrono::steady_clock::now()-pacingWaitStart).count();
   pacingWaitMs.push_back(waitMs);
   pacingWaitTotalMs+=waitMs;
  }
  const auto frameStart=std::chrono::steady_clock::now();
  const uint64_t frameStartNs=steadyNowNs();
  if(previousFrameStartNs>0)frameStartIntervalsMs.push_back(
      static_cast<double>(frameStartNs-previousFrameStartNs)/1000000.0);
  previousFrameStartNs=frameStartNs;
  const uint32_t observedWidth=static_cast<uint32_t>(std::max(1,ANativeWindow_getWidth(g.window)));const uint32_t observedHeight=static_cast<uint32_t>(std::max(1,ANativeWindow_getHeight(g.window)));
  if(observedWidth!=g.lastWindowWidth||observedHeight!=g.lastWindowHeight){g.lastWindowWidth=observedWidth;g.lastWindowHeight=observedHeight;++g.resizeEventsObserved;uint64_t retired=0;r=recreateWithPresentationTimingDrain(false,retired);if(r!=VK_SUCCESS){failureStage="recreateSwapchainAfterResize";break;}queryPending[0]=queryPending[1]=false;continue;}
  uint32_t slot=frame%slots;failureStage="vkWaitForFences";auto fenceWaitStart=std::chrono::steady_clock::now();r=vkWaitForFences(g.device,1,&g.fences[slot],VK_TRUE,10000000000ULL);fenceWaitMs.push_back(std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-fenceWaitStart).count());if(r)break;if(fencePending[slot]){fencePending[slot]=false;const uint64_t pending=g_pendingGpuSubmissions.load(std::memory_order_relaxed);if(pending>0)g_pendingGpuSubmissions.fetch_sub(1,std::memory_order_relaxed);}if(g.submissionSerials[slot]!=0){if(g.submissionSerials[slot]>g.deviceResources->completedSerial()){std::string collectError;if(!g.deviceResources->collectCompletedSubmission(g.submissionSerials[slot],collectError)){failureStage="collectCompletedSurfaceResources";r=VK_ERROR_INITIALIZATION_FAILED;break;}g.resourceSubmissionFrameFenceRetirements++;}g.submissionSerials[slot]=0;}if(g.timestampQueries&&queryPending[slot]){uint64_t timestamps[2]={};VkResult queryResult=vkGetQueryPoolResults(g.device,g.timestampQueries,slot*2,2,sizeof(timestamps),timestamps,sizeof(uint64_t),VK_QUERY_RESULT_64_BIT);if(queryResult==VK_SUCCESS){uint64_t delta=timestamps[1]-timestamps[0];if(g.timestampValidBits<64)delta&=((uint64_t(1)<<g.timestampValidBits)-1u);gpuExecutionMs.push_back(static_cast<double>(delta)*g.timestampPeriodNs/1000000.0);}queryPending[slot]=false;}uint32_t index=0;failureStage="vkAcquireNextImageKHR";auto acquireStart=std::chrono::steady_clock::now();r=vkAcquireNextImageKHR(g.device,g.swapchain,10000000000ULL,g.acquired[slot],VK_NULL_HANDLE,&index);imageAcquireMs.push_back(std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-acquireStart).count());bool acquireSuboptimal=(r==VK_SUBOPTIMAL_KHR);if(r==VK_ERROR_OUT_OF_DATE_KHR){if(g_stopRequested.load(std::memory_order_acquire)){failureStage="stoppedAfterAcquireOutOfDate";r=VK_SUCCESS;break;}++g.outOfDateRecoveries;uint64_t retired=0;r=recreateWithPresentationTimingDrain(false,retired);if(r!=VK_SUCCESS){failureStage="recreateSwapchainAfterAcquireOutOfDate";break;}queryPending[0]=queryPending[1]=false;r=VK_SUCCESS;continue;}if(r==VK_ERROR_SURFACE_LOST_KHR){if(g_stopRequested.load(std::memory_order_acquire)){failureStage="stoppedAfterAcquireSurfaceLost";r=VK_SUCCESS;break;}++g.surfaceLostRecoveries;uint64_t retired=0;r=recreateWithPresentationTimingDrain(true,retired);if(r!=VK_SUCCESS){failureStage="recreateSurfaceAfterAcquireSurfaceLost";break;}queryPending[0]=queryPending[1]=false;r=VK_SUCCESS;continue;}if(r!=VK_SUCCESS&&r!=VK_SUBOPTIMAL_KHR)break;r=vkResetFences(g.device,1,&g.fences[slot]);if(r){failureStage="vkResetFences";break;}r=vkResetCommandBuffer(g.commands[slot],0);if(r){failureStage="vkResetCommandBuffer";break;}
  const auto cpuSubmitStart=std::chrono::steady_clock::now();failureStage="vkBeginCommandBuffer";VkCommandBufferBeginInfo bi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};bi.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;r=vkBeginCommandBuffer(g.commands[slot],&bi);if(r)break;if(g.timestampQueries){vkCmdResetQueryPool(g.commands[slot],g.timestampQueries,slot*2,2);vkCmdWriteTimestamp(g.commands[slot],VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,g.timestampQueries,slot*2);}
  VkClearValue clear{};clear.color={{0.02f,0.03f,0.05f,1.f}};VkRenderPassBeginInfo rb{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};rb.renderPass=g.renderPass;rb.framebuffer=g.framebuffers[index];rb.renderArea={{0,0},g.extent};rb.clearValueCount=1;rb.pClearValues=&clear;vkCmdBeginRenderPass(g.commands[slot],&rb,VK_SUBPASS_CONTENTS_INLINE);VkViewport vp{0.f,0.f,float(g.extent.width),float(g.extent.height),0.f,1.f};VkRect2D sc{{0,0},g.extent};vkCmdSetViewport(g.commands[slot],0,1,&vp);vkCmdSetScissor(g.commands[slot],0,1,&sc);vkCmdBindPipeline(g.commands[slot],VK_PIPELINE_BIND_POINT_GRAPHICS,g.pipeline);VkDeviceSize vertexOffset=0;vkCmdBindVertexBuffers(g.commands[slot],0,1,&g.vertexBuffer,&vertexOffset);vkCmdDraw(g.commands[slot],3,1,0,0);vkCmdEndRenderPass(g.commands[slot]);if(g.timestampQueries){vkCmdWriteTimestamp(g.commands[slot],VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,g.timestampQueries,slot*2+1);queryPending[slot]=true;}
  failureStage="vkEndCommandBuffer";r=vkEndCommandBuffer(g.commands[slot]);if(r)break;VkPipelineStageFlags waitStage=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};submit.waitSemaphoreCount=1;submit.pWaitSemaphores=&g.acquired[slot];submit.pWaitDstStageMask=&waitStage;submit.commandBufferCount=1;submit.pCommandBuffers=&g.commands[slot];submit.signalSemaphoreCount=1;submit.pSignalSemaphores=&g.finished[index];const uint64_t serial=g.deviceResources->lastSubmittedSerial()+1;std::string retainError;failureStage="prepareSurfaceResourceSubmission";if(!g.deviceResources->prepareResourceSubmission(serial,{g.framebufferResources[index],g.vertexBufferResource},retainError)){r=VK_ERROR_INITIALIZATION_FAILED;break;}g.resourceSubmissionReservationsPrepared++;failureStage="vkQueueSubmit";r=vkQueueSubmit(g.queue,1,&submit,g.fences[slot]);if(r==VK_SUCCESS){fencePending[slot]=true;g_pendingGpuFenceSampleTimeNs.store(0,std::memory_order_relaxed);g_pendingGpuSubmissions.fetch_add(1,std::memory_order_relaxed);}if(r!=VK_SUCCESS){std::string cancelError;if(g.deviceResources->cancelPreparedResourceSubmission(serial,cancelError))g.resourceSubmissionReservationsCancelled++;}else{failureStage="commitSurfaceResourceSubmission";if(!g.deviceResources->commitResourceSubmission(serial,retainError)){r=VK_ERROR_INITIALIZATION_FAILED;}else{g.resourceSubmissionReservationsCommitted++;g.submissionSerials[slot]=serial;g_pendingGpuSubmissions.fetch_add(1,std::memory_order_relaxed);}}const double submitMs=std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-cpuSubmitStart).count();if(r)break;cpuSubmitMs.push_back(submitMs);
  failureStage="vkQueuePresentKHR";if(g.nextPresentId>0xFFFFFFFFULL){failureStage="presentIdExhausted";r=VK_ERROR_TOO_MANY_OBJECTS;break;}auto presentStart=std::chrono::steady_clock::now();VkPresentTimeGOOGLE presentTime{};presentTime.presentID=static_cast<uint32_t>(g.nextPresentId);presentTime.desiredPresentTime=0;VkPresentTimesInfoGOOGLE presentTimes{VK_STRUCTURE_TYPE_PRESENT_TIMES_INFO_GOOGLE};presentTimes.swapchainCount=1;presentTimes.pTimes=&presentTime;uint64_t presentIdValue=g.nextPresentId;VkPresentIdKHR presentIdInfo{VK_STRUCTURE_TYPE_PRESENT_ID_KHR};presentIdInfo.swapchainCount=1;presentIdInfo.pPresentIds=&presentIdValue;if(g.getPastPresentationTiming)presentTimes.pNext=g.presentIdEnabled?&presentIdInfo:nullptr;VkPresentInfoKHR present{VK_STRUCTURE_TYPE_PRESENT_INFO_KHR};present.pNext=g.getPastPresentationTiming?static_cast<const void*>(&presentTimes):(g.presentIdEnabled?static_cast<const void*>(&presentIdInfo):nullptr);present.waitSemaphoreCount=1;present.pWaitSemaphores=&g.finished[index];present.swapchainCount=1;present.pSwapchains=&g.swapchain;present.pImageIndices=&index;VkResult pr=vkQueuePresentKHR(g.queue,&present);presentCallMs.push_back(std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-presentStart).count());if(pr==VK_ERROR_OUT_OF_DATE_KHR){if(g_stopRequested.load(std::memory_order_acquire)){failureStage="stoppedAfterPresentOutOfDate";r=VK_SUCCESS;break;}++g.outOfDateRecoveries;uint64_t retired=0;r=recreateWithPresentationTimingDrain(false,retired);if(r!=VK_SUCCESS){failureStage="recreateSwapchainAfterPresentOutOfDate";break;}queryPending[0]=queryPending[1]=false;r=VK_SUCCESS;continue;}if(pr==VK_ERROR_SURFACE_LOST_KHR){if(g_stopRequested.load(std::memory_order_acquire)){failureStage="stoppedAfterPresentSurfaceLost";r=VK_SUCCESS;break;}++g.surfaceLostRecoveries;uint64_t retired=0;r=recreateWithPresentationTimingDrain(true,retired);if(r!=VK_SUCCESS){failureStage="recreateSurfaceAfterPresentSurfaceLost";break;}queryPending[0]=queryPending[1]=false;r=VK_SUCCESS;continue;}if(pr!=VK_SUCCESS&&pr!=VK_SUBOPTIMAL_KHR){r=pr;break;}const bool presentSuboptimal=(pr==VK_SUBOPTIMAL_KHR);g.lastSwapchainPresentId=presentIdValue;++g.nextPresentId;++completed;g_presentRequestsSubmitted.store(completed);g_elapsedMs.store(std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now()-start).count());if(g.getPastPresentationTiming){g.presentTimingRequestsSubmitted++;g.currentSwapchainPresentationTimingRequests++;}uint64_t unsignalledFences=0;for(uint32_t probeSlot=0;probeSlot<slots;++probeSlot){if(!fencePending[probeSlot])continue;const VkResult fenceStatus=vkGetFenceStatus(g.device,g.fences[probeSlot]);if(fenceStatus==VK_SUCCESS)fencePending[probeSlot]=false;else if(fenceStatus==VK_NOT_READY)++unsignalledFences;else{r=fenceStatus;failureStage="vkGetFenceStatus";break;}}if(r!=VK_SUCCESS)break;g_pendingGpuSubmissions.store(unsignalledFences,std::memory_order_relaxed);g_pendingGpuFenceSampleTimeNs.store(std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::steady_clock::now().time_since_epoch()).count(),std::memory_order_relaxed);failureStage="frameLoop";const double frameIntervalMs=std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-frameStart).count();frameIntervalsMs.push_back(frameIntervalMs);maxFrameIntervalMs=std::max(maxFrameIntervalMs,frameIntervalMs);if(frameIntervalMs>16.6667)missed16Ms++;if(frameIntervalMs>33.3333)missed33Ms++;// In lifecycle-probe mode, stop ordinary polling for the final 50 ms before a forced retirement. The retirement drain must recover these intentionally pending FIFO records before the old swapchain is destroyed.
  const bool deferTimingPollForRetirement=lifecycleCycleIndex<lifecycleCycles&&std::chrono::steady_clock::now()+std::chrono::milliseconds(peanuts::presentation::kRetirementTimingPollDeferralMilliseconds)>=lifecycleDeadlines[lifecycleCycleIndex];
  if(g.getPastPresentationTiming&&!deferTimingPollForRetirement){const auto timingPollStart=std::chrono::steady_clock::now();collectPastPresentationTimings();presentationTimingPollMs.push_back(std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-timingPollStart).count());}
  if(lifecycleCycleIndex<lifecycleCycles&&std::chrono::steady_clock::now()>=lifecycleDeadlines[lifecycleCycleIndex]){const bool replaceSurface=(lifecycleCycleIndex==1);uint64_t retired=0;r=recreateWithPresentationTimingDrain(replaceSurface,retired);if(r!=VK_SUCCESS){failureStage=(replaceSurface?"forcedSurfaceRecreation/":"forcedSwapchainRecreation/")+g.lastRecreationStage;break;}if(replaceSurface)++g.forcedSurfaceRecreations;else ++g.forcedSwapchainRecreations;++lifecycleCycleIndex;queryPending[0]=queryPending[1]=false;r=VK_SUCCESS;continue;}
  if(acquireSuboptimal||presentSuboptimal){++g.suboptimalRecoveries;uint64_t retired=0;r=recreateWithPresentationTimingDrain(false,retired);if(r!=VK_SUCCESS){failureStage="recreateSwapchainAfterSuboptimal";break;}queryPending[0]=queryPending[1]=false;r=VK_SUCCESS;continue;}
 }
 VkResult loopResult=r;
  if(loopResult!=VK_SUCCESS&&loopResult!=VK_SUBOPTIMAL_KHR)
   g_vkErrors.fetch_add(1,std::memory_order_relaxed);

  // Count committed resource submissions that still have a live frame-slot
  // serial and have not been collected by the normal frame-fence path. This is
  // intentionally distinct from unsignalled GPU fences: a fence may already
  // be signalled while its resource lease is still awaiting collection.
  if(g.deviceResources){
   const uint64_t completedSerial=g.deviceResources->completedSerial();
   g.rendererTeardownPendingSubmissions=static_cast<uint64_t>(std::count_if(
       g.submissionSerials.begin(),g.submissionSerials.end(),
       [completedSerial](uint64_t serial){return serial!=0&&serial>completedSerial;}));
  }

  // This observation is taken before device idle; an in-flight submission is
  // normal here and is not itself evidence of a teardown leak.
  for(size_t slot=0;slot<g.submissionSerials.size();++slot){
   if(g.submissionSerials[slot]==0)continue;
   if(slot>=g.fences.size()||g.fences[slot]==VK_NULL_HANDLE)continue;
   const VkResult fenceStatus=vkGetFenceStatus(g.device,g.fences[slot]);
   if(peanuts::presentation::shutdownFenceShouldBeCounted(
          true,true,fenceStatus==VK_NOT_READY)){
    ++g.unsignalledFencesBeforeShutdownDeviceIdle;
   }else if(fenceStatus!=VK_SUCCESS){
    ++g.shutdownFenceStatusQueryFailuresBeforeIdle;
   }
  }

  VkResult idleResult=vkDeviceWaitIdle(g.device);
  g.shutdownDeviceWaitIdleResult=idleResult;
  if(idleResult==VK_SUCCESS){
   g_pendingGpuSubmissions.store(0,std::memory_order_relaxed);
   fencePending[0]=false;
   fencePending[1]=false;
   g_pendingGpuFenceSampleTimeNs.store(
       std::chrono::duration_cast<std::chrono::nanoseconds>(
           std::chrono::steady_clock::now().time_since_epoch()).count(),
       std::memory_order_relaxed);

   // After a successful vkDeviceWaitIdle, every tracked submission fence
   // must be signalled. This is the actual shutdown-fence invariant.
   for(size_t slot=0;slot<g.submissionSerials.size();++slot){
    if(g.submissionSerials[slot]==0)continue;
    if(slot>=g.fences.size()||g.fences[slot]==VK_NULL_HANDLE){
     ++g.shutdownTrackedSubmissionsMissingFence;
     continue;
    }
    const VkResult fenceStatus=vkGetFenceStatus(g.device,g.fences[slot]);
    if(peanuts::presentation::shutdownFenceShouldBeCounted(
           true,true,fenceStatus==VK_NOT_READY)){
     ++g.unsignalledFencesAfterShutdownDeviceIdle;
    }else if(fenceStatus!=VK_SUCCESS){
     ++g.shutdownFenceStatusQueryFailuresAfterIdle;
    }
   }
   const uint64_t fenceStatusQueryFailures=
       g.shutdownFenceStatusQueryFailuresBeforeIdle+
       g.shutdownFenceStatusQueryFailuresAfterIdle;
   g.shutdownFenceStateValidated=
       peanuts::presentation::shutdownFenceStateValidated(
           true,g.unsignalledFencesAfterShutdownDeviceIdle,
           fenceStatusQueryFailures,g.shutdownTrackedSubmissionsMissingFence);
   if(!g.shutdownFenceStateValidated){
    if(g.unsignalledFencesAfterShutdownDeviceIdle>0)
     failureStage="unsignalledFenceAfterShutdownDeviceIdle";
    else if(g.shutdownFenceStatusQueryFailuresAfterIdle>0)
     failureStage="shutdownFenceStatusQueryAfterDeviceIdle";
    else if(g.shutdownTrackedSubmissionsMissingFence>0)
     failureStage="trackedSubmissionMissingFenceAtShutdown";
    else
     failureStage="shutdownFenceStatusQueryBeforeDeviceIdle";
    g_surfaceCleanupFailures.fetch_add(1,std::memory_order_relaxed);
   }

   if(g.deviceResources){
    for(uint64_t& pendingSerial:g.submissionSerials){
     if(pendingSerial>g.deviceResources->completedSerial()){
      std::string collectError;
      if(!g.deviceResources->collectCompletedSubmission(pendingSerial,collectError)){
       idleResult=VK_ERROR_INITIALIZATION_FAILED;
       failureStage="collectCompletedSurfaceResourcesAtShutdown";
       break;
      }
      g.resourceSubmissionDeviceIdleRetirements++;
      g.rendererTeardownRetiredSubmissions++;
     }
     pendingSerial=0;
    }
   }
   if(g.rendererTeardownRetiredSubmissions!=g.rendererTeardownPendingSubmissions){
    idleResult=VK_ERROR_INITIALIZATION_FAILED;
    failureStage="rendererTeardownRetirementCountMismatch";
   }
  }else{
   failureStage="vkDeviceWaitIdleAtShutdown";
   g_surfaceCleanupFailures.fetch_add(1,std::memory_order_relaxed);
  }
  if(idleResult==VK_SUCCESS&&g.getPastPresentationTiming){
   const auto finalDrainStart=std::chrono::steady_clock::now();
   auto lastUniqueRecordTime=finalDrainStart;
   constexpr auto kFinalDrainQuietWindow=std::chrono::milliseconds(75);
   constexpr auto kFinalDrainMaximum=std::chrono::milliseconds(1000);
   constexpr auto kFinalDrainPollInterval=std::chrono::milliseconds(2);
   const auto finalDrainMode=g.selectedMode==VK_PRESENT_MODE_MAILBOX_KHR?
       peanuts::presentation::PresentationTimingDrainMode::Mailbox:
       peanuts::presentation::PresentationTimingDrainMode::Fifo;
   auto finalDrainComplete=[&](const auto& now){
    const auto quietMs=static_cast<uint64_t>(std::chrono::duration_cast<std::chrono::milliseconds>(
        now-lastUniqueRecordTime).count());
    return peanuts::presentation::presentationTimingDrainComplete(
        finalDrainMode,g.currentSwapchainPresentationTimingRequests,
        g.currentSwapchainPresentationTimingRecordsReturned,quietMs,
        static_cast<uint64_t>(kFinalDrainQuietWindow.count()));
   };
   while(std::chrono::steady_clock::now()-finalDrainStart<kFinalDrainMaximum){
    const uint64_t recordsBefore=g.currentSwapchainPresentationTimingRecordsReturned;
    const uint64_t queryErrorsBefore=g.presentationTimingQueryFailures;
    const uint64_t readErrorsBefore=g.presentationTimingReadFailures;
    const uint64_t retryExhaustionsBefore=g.presentationTimingIncompleteRetryExhaustions;
    collectPastPresentationTimings();
    ++g.finalPresentationDrainPolls;
    const auto now=std::chrono::steady_clock::now();
    if(g.currentSwapchainPresentationTimingRecordsReturned>recordsBefore)lastUniqueRecordTime=now;
    if(g.presentationTimingQueryFailures>queryErrorsBefore||
       g.presentationTimingReadFailures>readErrorsBefore||
       g.presentationTimingIncompleteRetryExhaustions>retryExhaustionsBefore)break;
    if(finalDrainComplete(now))break;
    std::this_thread::sleep_for(kFinalDrainPollInterval);
   }
   const auto finalDrainEnd=std::chrono::steady_clock::now();
   g.finalPresentationDrainStable=finalDrainComplete(finalDrainEnd);
   g.finalPresentationDrainDurationMs=
       std::chrono::duration<double,std::milli>(finalDrainEnd-finalDrainStart).count();
   if(!g.finalPresentationDrainStable&&
      finalDrainEnd-finalDrainStart>=kFinalDrainMaximum){
    g.finalPresentationDrainTimedOut=true;
    g.presentationTimingDrainLimitReached=true;
   }
  }if(idleResult==VK_SUCCESS&&g.getRefreshCycleDuration){VkRefreshCycleDurationGOOGLE refresh{};g.refreshCycleQueryResult=g.getRefreshCycleDuration(g.device,g.swapchain,&refresh);if(g.refreshCycleQueryResult==VK_SUCCESS)g.refreshCycleDurationNs=refresh.refreshDuration;}if(g.timestampQueries){for(uint32_t slot=0;slot<2;slot++)if(queryPending[slot]){uint64_t timestamps[2]={};VkResult queryResult=vkGetQueryPoolResults(g.device,g.timestampQueries,slot*2,2,sizeof(timestamps),timestamps,sizeof(uint64_t),VK_QUERY_RESULT_64_BIT);if(queryResult==VK_SUCCESS){uint64_t delta=timestamps[1]-timestamps[0];if(g.timestampValidBits<64)delta&=((uint64_t(1)<<g.timestampValidBits)-1u);gpuExecutionMs.push_back(static_cast<double>(delta)*g.timestampPeriodNs/1000000.0);}queryPending[slot]=false;}}if(loopResult==VK_SUCCESS||loopResult==VK_SUBOPTIMAL_KHR)loopResult=idleResult;auto elapsed=std::chrono::duration<double,std::milli>(std::chrono::steady_clock::now()-start).count();g_elapsedMs.store(static_cast<int64_t>(elapsed));g_lastVkResult.store(loopResult);uint32_t width=g.extent.width,height=g.extent.height;uint32_t count=uint32_t(g.images.size());bool stopped=g_stopRequested.load();std::string stage=(loopResult==VK_SUCCESS||loopResult==VK_SUBOPTIMAL_KHR)?(stopped?"stopped":"durationComplete"):"presentLoop";const double gpuP50=percentileMs(gpuExecutionMs,50),gpuP95=percentileMs(gpuExecutionMs,95),gpuP99=percentileMs(gpuExecutionMs,99);const double gpuMax=gpuExecutionMs.empty()?0.0:*std::max_element(gpuExecutionMs.begin(),gpuExecutionMs.end());const double fenceWaitP50=percentileMs(fenceWaitMs,50),fenceWaitP95=percentileMs(fenceWaitMs,95),fenceWaitP99=percentileMs(fenceWaitMs,99);const double acquireP50=percentileMs(imageAcquireMs,50),acquireP95=percentileMs(imageAcquireMs,95),acquireP99=percentileMs(imageAcquireMs,99);const double presentP50=percentileMs(presentCallMs,50),presentP95=percentileMs(presentCallMs,95),presentP99=percentileMs(presentCallMs,99);auto sortedPresentationSamples=g.actualPresentationSamples;std::sort(sortedPresentationSamples.begin(),sortedPresentationSamples.end(),[](const auto&a,const auto&b){return a.first<b.first;});std::vector<double> actualPresentIntervalsMs,actualPresentObservedGapIntervalsMs;uint64_t actualPresentConsecutiveIdIntervalCount=0,actualPresentIntervalsAcrossIdGaps=0,actualPresentSkippedPresentIdsAcrossGaps=0;for(size_t i=1;i<sortedPresentationSamples.size();++i){const auto&previous=sortedPresentationSamples[i-1];const auto&current=sortedPresentationSamples[i];if(current.second<=previous.second)continue;const double intervalMs=static_cast<double>(current.second-previous.second)/1000000.0;actualPresentIntervalsMs.push_back(intervalMs);if(current.first==previous.first+1u)++actualPresentConsecutiveIdIntervalCount;else{actualPresentObservedGapIntervalsMs.push_back(intervalMs);++actualPresentIntervalsAcrossIdGaps;actualPresentSkippedPresentIdsAcrossGaps+=uint64_t(current.first)-uint64_t(previous.first)-1u;}}const double actualPresentMax=actualPresentIntervalsMs.empty()?0.0:*std::max_element(actualPresentIntervalsMs.begin(),actualPresentIntervalsMs.end());uint32_t firstPresentationId=0,lastPresentationId=0;uint64_t presentationIdSpan=0,missingPresentationIds=0;if(!g.actualPresentationIds.empty()){auto ids=g.actualPresentationIds;std::sort(ids.begin(),ids.end());firstPresentationId=ids.front();lastPresentationId=ids.back();presentationIdSpan=uint64_t(lastPresentationId)-uint64_t(firstPresentationId)+1u;missingPresentationIds=presentationIdSpan>ids.size()?presentationIdSpan-ids.size():0;}const double refreshCycleMs=static_cast<double>(g.refreshCycleDurationNs)/1000000.0;
 const uint64_t timingRecordCount=static_cast<uint64_t>(g.actualPresentationIds.size());
 const uint64_t timingRequestCount=g.presentTimingRequestsSubmitted;
 const bool isMailbox=g.selectedMode==VK_PRESENT_MODE_MAILBOX_KHR;
 peanuts::presentation::PresentationTimingAuditInput timingAuditInput{};
 timingAuditInput.functionsAvailable=g.getPastPresentationTiming!=nullptr;
 timingAuditInput.successfulPresentRequests=timingRequestCount;
 timingAuditInput.uniqueTimingRecords=timingRecordCount;
 timingAuditInput.nonzeroActualTimestampRecords=static_cast<uint64_t>(g.actualPresentationTimesNs.size());
 timingAuditInput.zeroActualTimestampRecords=g.presentationTimingZeroActualTimeRecords;
 timingAuditInput.duplicateRecords=g.presentationTimingDuplicateIds;
 timingAuditInput.queryFailures=g.presentationTimingQueryFailures;
 timingAuditInput.readFailures=g.presentationTimingReadFailures;
 timingAuditInput.incompleteReadRetryExhaustions=g.presentationTimingIncompleteRetryExhaustions;
 timingAuditInput.mailboxNotDisplayedRecords=g.presentationTimingMailboxNotDisplayedRecords;
 timingAuditInput.finalDrainTimedOut=g.finalPresentationDrainTimedOut;
 timingAuditInput.finalDrainStable=g.finalPresentationDrainStable;
 timingAuditInput.retirementDrainTimedOut=g.presentationTimingRetirementDrainTimeouts>0;
 const auto timingAudit=peanuts::presentation::evaluatePresentationTimingAudit(
     isMailbox?peanuts::presentation::PresentTimingMode::Mailbox:
               peanuts::presentation::PresentTimingMode::Fifo,timingAuditInput);
 const uint64_t timingUnreturnedRequests=timingAudit.unreturnedRequests;
 const double timingRecordCoveragePercent=timingAudit.recordCoveragePercent;
 const double actualTimestampCoveragePercent=timingAudit.timestampCoveragePercent;
 const double returnedRecordTimestampCoveragePercent=timingAudit.returnedRecordTimestampCoveragePercent;
 const std::string presentationTimingIntegrityStatus=timingAudit.integrityStatus;
 const bool presentationTimingValidationPassed=timingAudit.validationPassed;
 const auto intervalClassification=peanuts::presentation::classifyPresentationIntervals(actualPresentIntervalsMs,refreshCycleMs);
 std::ostringstream presentationTimingRetirementEventsJson;
 presentationTimingRetirementEventsJson<<"[";
 for(size_t eventIndex=0;eventIndex<g.presentationTimingRetirementEvents.size();++eventIndex){
  if(eventIndex)presentationTimingRetirementEventsJson<<",";
  const auto& event=g.presentationTimingRetirementEvents[eventIndex];
  presentationTimingRetirementEventsJson<<"{\"ordinal\":"<<event.ordinal
   <<",\"surfaceReplacement\":"<<(event.surfaceReplacement?"true":"false")
   <<",\"requestsBeforeDrain\":"<<event.requestsBeforeDrain
   <<",\"recordsBeforeDrain\":"<<event.recordsBeforeDrain
   <<",\"preDrainOutstandingRequests\":"<<event.preDrainOutstandingRequests
   <<",\"requestsAfterDrain\":"<<event.requestsAfterDrain
   <<",\"recordsAfterDrain\":"<<event.recordsAfterDrain
   <<",\"unreturnedRequestsAfterDrain\":"<<event.unreturnedRequestsAfterDrain
   <<",\"polls\":"<<event.polls
   <<",\"queueWaitResult\":"<<event.queueWaitResult
   <<",\"presentIdAtRetirement\":"<<event.presentIdAtRetirement
   <<",\"presentWaitAttempted\":"<<(event.presentWaitAttempted?"true":"false")
   <<",\"presentWaitResult\":"<<event.presentWaitResult
   <<",\"presentWaitCompleted\":"<<(event.presentWaitCompleted?"true":"false")
   <<",\"durationMs\":"<<event.durationMs
   <<",\"completed\":"<<(event.completed?"true":"false")<<"}";
 }
 presentationTimingRetirementEventsJson<<"]";
 uint64_t presentationTimingRetirementSurfaceReplacementEvents=0;
 for(const auto& event:g.presentationTimingRetirementEvents)
  if(event.surfaceReplacement)++presentationTimingRetirementSurfaceReplacementEvents;
 cleanup(g);g_testRunning.store(false);if(completed==0||(loopResult!=VK_SUCCESS&&loopResult!=VK_SUBOPTIMAL_KHR)||idleResult!=VK_SUCCESS||!g.shutdownFenceStateValidated){
   const VkResult reportedResult=(loopResult!=VK_SUCCESS&&loopResult!=VK_SUBOPTIMAL_KHR)?loopResult:(idleResult!=VK_SUCCESS?idleResult:VK_ERROR_INITIALIZATION_FAILED);
   std::ostringstream failure;
   failure<<"{\"ok\":false,\"stage\":\""<<failureStage<<"\",\"vkResult\":"<<reportedResult
          <<",\"vkResultName\":\""<<vkResultName(reportedResult)<<"\""
          <<",\"presentRequestsSubmitted\":"<<completed
          <<",\"vkErrors\":"<<g_vkErrors.load()
          <<",\"forcedSwapchainRecreations\":"<<g.forcedSwapchainRecreations
          <<",\"forcedSurfaceRecreations\":"<<g.forcedSurfaceRecreations
          <<",\"suboptimalRecoveries\":"<<g.suboptimalRecoveries
          <<",\"resizeEventsObserved\":"<<g.resizeEventsObserved
          <<",\"outOfDateRecoveries\":"<<g.outOfDateRecoveries
          <<",\"surfaceLostRecoveries\":"<<g.surfaceLostRecoveries
          <<",\"lifecycleCyclesCompleted\":"<<lifecycleCycleIndex
          <<",\"pendingSubmissionsAtRecreation\":"<<g.pendingSubmissionsAtRecreation
          <<",\"rendererTeardownPendingSubmissions\":"<<g.rendererTeardownPendingSubmissions<<",\"rendererTeardownRetiredSubmissions\":"<<g.rendererTeardownRetiredSubmissions
          <<",\"recreationDeviceIdleRetirements\":"<<g.recreationDeviceIdleRetirements
          <<",\"surfaceRecreations\":"<<g.surfaceRecreations
          <<",\"swapchainRecreations\":"<<g.swapchainRecreations
          <<",\"presentationTimingRetirementDrainCalls\":"<<g.presentationTimingRetirementDrainCalls
          <<",\"presentationTimingRetirementDrainCompletedCalls\":"<<g.presentationTimingRetirementDrainCompletedCalls
          <<",\"presentationTimingRetirementDrainTimeouts\":"<<g.presentationTimingRetirementDrainTimeouts
          <<",\"presentationTimingRetirementDrainQueueWaitFailures\":"<<g.presentationTimingRetirementDrainQueueWaitFailures
          <<",\"presentationTimingRetirementOutstandingRequests\":"<<g.presentationTimingRetirementOutstandingRequests
          <<",\"presentationTimingRetirementPreDrainOutstandingRequests\":"<<g.presentationTimingRetirementPreDrainOutstandingRequests
          <<",\"presentationTimingRetirementEvents\":"<<presentationTimingRetirementEventsJson.str()
           <<",\"shutdownDeviceWaitIdleResult\":"<<g.shutdownDeviceWaitIdleResult
           <<",\"shutdownDeviceWaitIdleResultName\":\""<<vkResultName(g.shutdownDeviceWaitIdleResult)<<"\""
           <<",\"shutdownFenceStateValidated\":"<<(g.shutdownFenceStateValidated?"true":"false")
           <<",\"unsignalledFencesBeforeShutdownDeviceIdle\":"<<g.unsignalledFencesBeforeShutdownDeviceIdle
           <<",\"unsignalledFencesAfterShutdownDeviceIdle\":"<<g.unsignalledFencesAfterShutdownDeviceIdle
           <<",\"unsignalledFencesAtShutdown\":"<<g.unsignalledFencesAfterShutdownDeviceIdle
           <<",\"shutdownFenceStatusQueryFailuresBeforeIdle\":"<<g.shutdownFenceStatusQueryFailuresBeforeIdle
           <<",\"shutdownFenceStatusQueryFailuresAfterIdle\":"<<g.shutdownFenceStatusQueryFailuresAfterIdle
           <<",\"shutdownFenceStatusQueryFailures\":"<<(g.shutdownFenceStatusQueryFailuresBeforeIdle+g.shutdownFenceStatusQueryFailuresAfterIdle)
           <<",\"shutdownTrackedSubmissionsMissingFence\":"<<g.shutdownTrackedSubmissionsMissingFence<<"}";
   const auto message=failure.str();
   return env->NewStringUTF(message.c_str());
  }
 std::ostringstream out;out<<"{\"ok\":true,\"renderer\":\"Android Vulkan swapchain triangle render/present\",\"presentationCountSemantics\":\"successful_vkQueuePresentKHR_requests_not_confirmed_displayed_frames\",\"presentRequestsSubmitted\":"<<completed<<",\"retirementTimingPollDeferralMs\":"<<peanuts::presentation::kRetirementTimingPollDeferralMilliseconds<<",\"requestedSeconds\":"<<durationSeconds<<",\"requestedRefreshRateHz\":"<<requestedRefreshRateHz<<",\"pacingEnabled\":"<<(pacingEnabled?"true":"false")<<",\"requestedPacingFps\":"<<requestedPacingFps<<",\"pacingTargetFrameIntervalMs\":"<<(pacingEnabled?1000.0/static_cast<double>(requestedPacingFps):0.0)<<",\"pacingLateFrames\":"<<pacingLateFrames<<",\"pacingSkippedDeadlines\":"<<pacingSkippedDeadlines<<",\"pacingWaitTotalMs\":"<<pacingWaitTotalMs<<",\"pacingWaitP50Ms\":"<<percentileMs(pacingWaitMs,50)<<",\"pacingWaitP95Ms\":"<<percentileMs(pacingWaitMs,95)<<",\"pacedFrameStartIntervalSamples\":"<<frameStartIntervalsMs.size()<<",\"pacedFrameStartIntervalP50Ms\":"<<percentileMs(frameStartIntervalsMs,50)<<",\"pacedFrameStartIntervalP95Ms\":"<<percentileMs(frameStartIntervalsMs,95)<<",\"pacedFrameStartIntervalP99Ms\":"<<percentileMs(frameStartIntervalsMs,99)<<",\"pacedFrameStartIntervalMaxMs\":"<<(frameStartIntervalsMs.empty()?0.0:*std::max_element(frameStartIntervalsMs.begin(),frameStartIntervalsMs.end()))<<",\"stopped\":"<<(stopped?"true":"false")<<",\"vkErrors\":"<<g_vkErrors.load()
  <<",\"vulkanInstancesCreatedTotal\":"<<g_vulkanInstancesCreated.load()<<",\"vulkanInstancesDestroyedTotal\":"<<g_vulkanInstancesDestroyed.load()<<",\"activeVulkanInstances\":"<<g_activeVulkanInstances.load()
  <<",\"vulkanDevicesCreatedTotal\":"<<g_vulkanDevicesCreated.load()<<",\"vulkanDevicesDestroyedTotal\":"<<g_vulkanDevicesDestroyed.load()<<",\"activeVulkanDevices\":"<<g_activeVulkanDevices.load()
  <<",\"nativeWindowsAcquiredTotal\":"<<g_nativeWindowsAcquired.load()<<",\"nativeWindowsReleasedTotal\":"<<g_nativeWindowsReleased.load()<<",\"activeNativeWindows\":"<<g_activeNativeWindows.load()
  <<",\"surfaceCleanupFailures\":"<<g_surfaceCleanupFailures.load()<<",\"width\":"<<width<<",\"height\":"<<height<<",\"requestedWidth\":"<<requestedWidth<<",\"requestedHeight\":"<<requestedHeight<<",\"swapchainImages\":"<<count<<",\"actualImageCountEqualsUserRequest\":"<<(count==userImageCount?"true":"false")<<",\"actualImageCountAtLeastRequested\":"<<(count>=imageCount?"true":"false")<<",\"driverAllocatedAdditionalImages\":"<<(count>imageCount?"true":"false")<<",\"imageCountClampedBySurfaceLimits\":"<<(imageCountClamped?"true":"false")<<",\"actualImageCountAtLeastSurfaceMinimum\":"<<(count>=caps.minImageCount?"true":"false")<<",\"frameSlots\":2,\"surfaceMinImageCount\":"<<caps.minImageCount<<",\"surfaceMaxImageCount\":"<<caps.maxImageCount<<",\"requestedImageCount\":"<<imageCount<<",\"userRequestedImageCount\":"<<userImageCount<<",\"imageCountClamped\":"<<(imageCountClamped?"true":"false")<<",\"requestedPresentMode\":\""<<(requestedMode==1?"MAILBOX":"FIFO")<<"\",\"presentModeSupported\":"<<(requestedMode==0||g.selectedMode==VK_PRESENT_MODE_MAILBOX_KHR?"true":"false")<<",\"presentModeFallback\":"<<(requestedMode==1&&g.selectedMode!=VK_PRESENT_MODE_MAILBOX_KHR?"true":"false")<<",\"supportedPresentModes\":"<<supportedModesJson.str()<<",\"presentMode\":\""<<(g.selectedMode==VK_PRESENT_MODE_MAILBOX_KHR?"MAILBOX":"FIFO")<<"\",\"elapsedMs\":"<<elapsed<<",\"averageRenderLoopIntervalMs\":"<<(elapsed/completed)<<",\"renderLoopIntervalP50Ms\":"<<percentileMs(frameIntervalsMs,50)<<",\"renderLoopIntervalP95Ms\":"<<percentileMs(frameIntervalsMs,95)<<",\"renderLoopIntervalP99Ms\":"<<percentileMs(frameIntervalsMs,99)<<",\"renderLoopIntervalMaxMs\":"<<maxFrameIntervalMs<<",\"renderLoopIntervalsOver16_67Ms\":"<<missed16Ms<<",\"renderLoopIntervalsOver33_33Ms\":"<<missed33Ms<<",\"averageFrameIntervalMs\":"<<(elapsed/completed)<<",\"frameIntervalP50Ms\":"<<percentileMs(frameIntervalsMs,50)<<",\"frameIntervalP95Ms\":"<<percentileMs(frameIntervalsMs,95)<<",\"frameIntervalP99Ms\":"<<percentileMs(frameIntervalsMs,99)<<",\"frameIntervalMaxMs\":"<<maxFrameIntervalMs<<",\"framesOver16_67Ms\":"<<missed16Ms<<",\"framesOver33_33Ms\":"<<missed33Ms<<",\"cpuRecordSubmitP50Ms\":"<<percentileMs(cpuSubmitMs,50)<<",\"cpuRecordSubmitP95Ms\":"<<percentileMs(cpuSubmitMs,95)<<",\"cpuRecordSubmitP99Ms\":"<<percentileMs(cpuSubmitMs,99)<<",\"cpuRecordSubmitMaxMs\":"<<(cpuSubmitMs.empty()?0.0:*std::max_element(cpuSubmitMs.begin(),cpuSubmitMs.end()))<<",\"gpuTimestampSupported\":"<<(g.timestampQueries?"true":"false")<<",\"gpuTimestampSamples\":"<<gpuExecutionMs.size()<<",\"gpuExecutionP50Ms\":"<<gpuP50<<",\"gpuExecutionP95Ms\":"<<gpuP95<<",\"gpuExecutionP99Ms\":"<<gpuP99<<",\"gpuExecutionMaxMs\":"<<gpuMax<<",\"fenceWaitP50Ms\":"<<fenceWaitP50<<",\"fenceWaitP95Ms\":"<<fenceWaitP95<<",\"fenceWaitP99Ms\":"<<fenceWaitP99<<",\"imageAcquireP50Ms\":"<<acquireP50<<",\"imageAcquireP95Ms\":"<<acquireP95<<",\"imageAcquireP99Ms\":"<<acquireP99<<",\"presentCallP50Ms\":"<<presentP50<<",\"presentCallP95Ms\":"<<presentP95<<",\"presentCallP99Ms\":"<<presentP99<<",\"displayTimingExtensionSupported\":"<<(displayTimingExtensionSupported?"true":"false")<<",\"displayTimingFunctionsAvailable\":"<<(g.getPastPresentationTiming&&g.getRefreshCycleDuration?"true":"false")<<",\"actualPresentationTimestampSamples\":"<<g.actualPresentationTimesNs.size()<<",\"presentationTimingIntegrityStatus\":\""<<presentationTimingIntegrityStatus<<"\",\"presentationTimingCollectionPassed\":"<<(timingAudit.collectionPassed?"true":"false")<<",\"presentationTimingValidationPassed\":"<<(presentationTimingValidationPassed?"true":"false")<<",\"presentationTimingRecordCoverageComplete\":"<<(timingAudit.recordCoverageComplete?"true":"false")<<",\"presentationTimingCoveragePolicy\":\""<<timingAudit.coveragePolicy<<"\",\"presentationTimingExpectedRequests\":"<<timingRequestCount<<",\"presentationTimingUniqueRecords\":"<<timingRecordCount<<",\"presentationTimingUnreturnedPresentRequests\":"<<timingUnreturnedRequests<<",\"presentationTimingRecordCoveragePercent\":"<<timingRecordCoveragePercent<<",\"actualPresentationTimestampCoveragePercent\":"<<actualTimestampCoveragePercent<<",\"actualPresentationTimestampCoverageOfReturnedRecordsPercent\":"<<returnedRecordTimestampCoveragePercent<<",\"presentationTimingMailboxNotDisplayedRecords\":"<<g.presentationTimingMailboxNotDisplayedRecords<<",\"presentationTimingMailboxUnreportedOrReplacedRequests\":"<<(isMailbox?timingUnreturnedRequests:0)<<",\"presentationTimingFinalDrainPolls\":"<<g.finalPresentationDrainPolls<<",\"presentationTimingFinalDrainDurationMs\":"<<g.finalPresentationDrainDurationMs<<",\"presentationTimingFinalDrainStable\":"<<(g.finalPresentationDrainStable?"true":"false")<<",\"presentationTimingFinalDrainTimedOut\":"<<(g.finalPresentationDrainTimedOut?"true":"false")<<",\"presentationTimingPollIntervalFrames\":1"<<",\"presentationTimingPollDurationP50Ms\":"<<percentileMs(presentationTimingPollMs,50)<<",\"presentationTimingPollDurationP95Ms\":"<<percentileMs(presentationTimingPollMs,95)<<",\"presentationTimingPollDurationMaxMs\":"<<(presentationTimingPollMs.empty()?0.0:*std::max_element(presentationTimingPollMs.begin(),presentationTimingPollMs.end()))<<",\"presentationTimingPolls\":"<<g.presentationTimingPolls<<",\"presentationTimingRecordsReturned\":"<<g.presentationTimingRecordsReturned<<",\"presentationTimingNonEmptyPolls\":"<<g.presentationTimingNonEmptyPolls<<",\"presentationTimingEmptyPolls\":"<<g.presentationTimingEmptyPolls<<",\"presentationTimingZeroActualTimeRecords\":"<<g.presentationTimingZeroActualTimeRecords<<",\"presentationTimingIncompleteReads\":"<<g.presentationTimingIncompleteReads<<",\"presentationTimingQueryFailures\":"<<g.presentationTimingQueryFailures<<",\"presentationTimingReadFailures\":"<<g.presentationTimingReadFailures<<",\"presentationTimingReportedRecordsTotal\":"<<g.presentationTimingReportedRecordsTotal<<",\"presentationTimingMaxReportedBatch\":"<<g.presentationTimingMaxReportedBatch<<",\"presentationTimingRecordsReadTotal\":"<<g.presentationTimingRecordsReadTotal<<",\"presentationTimingMaxReadBatch\":"<<g.presentationTimingMaxReadBatch<<",\"presentationTimingDuplicateIds\":"<<g.presentationTimingDuplicateIds<<",\"presentationTimingIncompleteRetryExhaustions\":"<<g.presentationTimingIncompleteRetryExhaustions<<",\"presentationTimingDrainLimitReached\":"<<(g.presentationTimingDrainLimitReached?"true":"false")<<",\"presentIdExtensionSupported\":"<<(g.presentIdExtensionSupported?"true":"false")<<",\"presentIdFeatureQueryPerformed\":"<<(g.presentIdFeatureQueried?"true":"false")<<",\"presentIdFeatureSupported\":"<<(g.presentIdFeatureSupported?"true":"false")<<",\"presentIdEnabled\":"<<(g.presentIdEnabled?"true":"false")<<",\"presentWaitExtensionSupported\":"<<(g.presentWaitExtensionSupported?"true":"false")<<",\"presentWaitFeatureQueryPerformed\":"<<(g.presentWaitFeatureQueried?"true":"false")<<",\"presentWaitFeatureSupported\":"<<(g.presentWaitFeatureSupported?"true":"false")<<",\"presentWaitEnabled\":"<<(g.presentWaitEnabled?"true":"false")<<",\"presentationTimingRetirementPresentWaitCalls\":"<<g.presentationTimingRetirementPresentWaitCalls<<",\"presentationTimingRetirementPresentWaitSuccesses\":"<<g.presentationTimingRetirementPresentWaitSuccesses<<",\"presentationTimingRetirementPresentWaitTimeouts\":"<<g.presentationTimingRetirementPresentWaitTimeouts<<",\"presentationTimingRetirementPresentWaitFailures\":"<<g.presentationTimingRetirementPresentWaitFailures<<",\"presentationTimingRetirementLastPresentWaitResult\":"<<g.presentationTimingRetirementLastPresentWaitResult<<",\"presentationTimingRetirementDrainCalls\":"<<g.presentationTimingRetirementDrainCalls<<",\"presentationTimingRetirementDrainCompletedCalls\":"<<g.presentationTimingRetirementDrainCompletedCalls<<",\"presentationTimingRetirementSurfaceReplacementEvents\":"<<presentationTimingRetirementSurfaceReplacementEvents<<",\"presentationTimingRetirementPreDrainOutstandingRequests\":"<<g.presentationTimingRetirementPreDrainOutstandingRequests<<",\"presentationTimingRetirementEvents\":"<<presentationTimingRetirementEventsJson.str()<<",\"presentationTimingRetirementDrainPolls\":"<<g.presentationTimingRetirementDrainPolls<<",\"presentationTimingRetirementDrainQueueWaitFailures\":"<<g.presentationTimingRetirementDrainQueueWaitFailures<<",\"presentationTimingRetirementDrainTimeouts\":"<<g.presentationTimingRetirementDrainTimeouts<<",\"presentationTimingRetirementOutstandingRequests\":"<<g.presentationTimingRetirementOutstandingRequests<<",\"presentationTimingRetirementDrainDurationMs\":"<<g.presentationTimingRetirementDrainDurationMs<<",\"presentationTimingCurrentSwapchainPresentRequests\":"<<g.currentSwapchainPresentationTimingRequests<<",\"presentationTimingCurrentSwapchainReturnedRecords\":"<<g.currentSwapchainPresentationTimingRecordsReturned<<",\"presentTimingRequestsSubmitted\":"<<g.presentTimingRequestsSubmitted<<",\"presentationTimingFirstPresentId\":"<<firstPresentationId<<",\"presentationTimingLastPresentId\":"<<lastPresentationId<<",\"presentationTimingIdSpan\":"<<presentationIdSpan<<",\"presentationTimingMissingPresentIds\":"<<missingPresentationIds<<",\"presentationTimingQueryVkResult\":"<<g.lastPresentationTimingQueryResult<<",\"presentationTimingQueryVkResultName\":\""<<vkResultName(g.lastPresentationTimingQueryResult)<<"\",\"presentationTimingReadVkResult\":"<<g.lastPresentationTimingReadResult<<",\"presentationTimingReadVkResultName\":\""<<vkResultName(g.lastPresentationTimingReadResult)<<"\",\"actualPresentIntervalSamples\":"<<actualPresentIntervalsMs.size()<<",\"actualPresentConsecutiveIdIntervalSamples\":"<<actualPresentConsecutiveIdIntervalCount<<",\"actualPresentIntervalsAcrossIdGaps\":"<<actualPresentIntervalsAcrossIdGaps<<",\"actualPresentSkippedPresentIdsAcrossGaps\":"<<actualPresentSkippedPresentIdsAcrossGaps<<",\"actualPresentObservedGapIntervalSamples\":"<<actualPresentObservedGapIntervalsMs.size()<<",\"actualPresentObservedGapIntervalP50Ms\":"<<percentileMs(actualPresentObservedGapIntervalsMs,50)<<",\"actualPresentObservedGapIntervalP95Ms\":"<<percentileMs(actualPresentObservedGapIntervalsMs,95)<<",\"actualPresentIntervalP50Ms\":"<<percentileMs(actualPresentIntervalsMs,50)<<",\"actualPresentIntervalP95Ms\":"<<percentileMs(actualPresentIntervalsMs,95)<<",\"actualPresentIntervalP99Ms\":"<<percentileMs(actualPresentIntervalsMs,99)<<",\"actualPresentIntervalMaxMs\":"<<actualPresentMax<<",\"refreshCycleDurationMs\":"<<refreshCycleMs<<",\"refreshCycleQueryVkResult\":"<<g.refreshCycleQueryResult<<",\"refreshCycleQueryVkResultName\":\""<<vkResultName(g.refreshCycleQueryResult)<<"\",\"displayTargetHz\":"<<(refreshCycleMs>0.0?1000.0/refreshCycleMs:0.0)<<",\"actualPresentIntervalsOver1_5RefreshCycles\":"<<intervalClassification.over_1_5_refresh_cycles<<",\"actualPresentIntervalsBetween1_5And2_5RefreshCycles\":"<<intervalClassification.between_1_5_and_2_5_refresh_cycles<<",\"actualPresentIntervalsOver2_5RefreshCycles\":"<<intervalClassification.over_2_5_refresh_cycles<<",\"actualPresentIntervalsOver3_5RefreshCycles\":"<<intervalClassification.over_3_5_refresh_cycles<<",\"actualPresentationTimingMethod\":\"VK_GOOGLE_display_timing.actualPresentTime\",\"hostTimingMethod\":\"steady_clock_duration_of_fence_wait_acquire_and_queue_present_calls\",\"gpuTimingMethod\":\"vkCmdWriteTimestamp_top_of_pipe_to_bottom_of_pipe_inside_render_pass_workload\",\"frameTimingMethod\":\"host_wall_interval_including_acquire_submit_present\",\"cpuTimingMethod\":\"host_wall_time_command_record_through_queue_submit\",\"surface\":\"ANativeWindow\",\"rustSharedDeviceMemoryBridgeStatus\":"<<g.rustGpuMemoryBridgeStatus<<",\"rustSharedDeviceMemorySmokeTestPassed\":"<<(g.rustGpuMemoryBridgeSmokeTestPassed?"true":"false")<<",\"surfaceResourceSubmissionReservationsPrepared\":"<<g.resourceSubmissionReservationsPrepared<<",\"surfaceResourceSubmissionReservationsCommitted\":"<<g.resourceSubmissionReservationsCommitted<<",\"surfaceResourceSubmissionReservationsCancelled\":"<<g.resourceSubmissionReservationsCancelled<<",\"surfaceResourceSubmissionFrameFenceRetirements\":"<<g.resourceSubmissionFrameFenceRetirements<<",\"surfaceResourceSubmissionDeviceIdleRetirements\":"<<g.resourceSubmissionDeviceIdleRetirements<<",\"swapchainRecreations\":"<<g.swapchainRecreations<<",\"surfaceRecreations\":"<<g.surfaceRecreations<<",\"resizeEventsObserved\":"<<g.resizeEventsObserved<<",\"outOfDateRecoveries\":"<<g.outOfDateRecoveries<<",\"surfaceLostRecoveries\":"<<g.surfaceLostRecoveries<<",\"suboptimalRecoveries\":"<<g.suboptimalRecoveries<<",\"forcedSwapchainRecreations\":"<<g.forcedSwapchainRecreations<<",\"forcedSurfaceRecreations\":"<<g.forcedSurfaceRecreations<<",\"pendingSubmissionsAtRecreation\":"<<g.pendingSubmissionsAtRecreation<<",\"recreationDeviceIdleRetirements\":"<<g.recreationDeviceIdleRetirements<<",\"rendererTeardownPendingSubmissions\":"<<g.rendererTeardownPendingSubmissions<<",\"rendererTeardownRetiredSubmissions\":"<<g.rendererTeardownRetiredSubmissions<<",\"unsignalledFencesAtRecreation\":"<<g.unsignalledFencesAtRecreation<<",\"unsignalledFencesBeforeShutdownDeviceIdle\":"<<g.unsignalledFencesBeforeShutdownDeviceIdle<<",\"unsignalledFencesAfterShutdownDeviceIdle\":"<<g.unsignalledFencesAfterShutdownDeviceIdle<<",\"unsignalledFencesAtShutdown\":"<<g.unsignalledFencesAfterShutdownDeviceIdle<<",\"shutdownDeviceWaitIdleResult\":"<<g.shutdownDeviceWaitIdleResult<<",\"shutdownDeviceWaitIdleResultName\":\""<<vkResultName(g.shutdownDeviceWaitIdleResult)<<"\",\"shutdownFenceStateValidated\":"<<(g.shutdownFenceStateValidated?"true":"false")<<",\"shutdownFenceStatusQueryFailuresBeforeIdle\":"<<g.shutdownFenceStatusQueryFailuresBeforeIdle<<",\"shutdownFenceStatusQueryFailuresAfterIdle\":"<<g.shutdownFenceStatusQueryFailuresAfterIdle<<",\"shutdownFenceStatusQueryFailures\":"<<(g.shutdownFenceStatusQueryFailuresBeforeIdle+g.shutdownFenceStatusQueryFailuresAfterIdle)<<",\"shutdownTrackedSubmissionsMissingFence\":"<<g.shutdownTrackedSubmissionsMissingFence<<",\"lifecycleCyclesRequested\":"<<lifecycleCycles<<",\"lifecycleCyclesCompleted\":"<<lifecycleCycleIndex<<"}";auto result=out.str();return env->NewStringUTF(result.c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderSurfaceLifecycleStress(
    JNIEnv* env,jobject obj,jobject javaSurface,jint width,jint height,jint seconds,
    jint presentMode,jint imageCount,jint refreshRateHz) {
 return Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderSurface(
     env,obj,javaSurface,width,height,seconds,presentMode,imageCount,refreshRateHz,3,0);
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_stopSurface(JNIEnv*,jobject){g_stopRequested.store(true);}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_surfaceStats(JNIEnv* env,jobject){
 std::ostringstream out;out<<"{\"running\":"<<(g_testRunning.load()?"true":"false")<<",\"presentRequestsSubmitted\":"<<g_presentRequestsSubmitted.load()<<",\"vkErrors\":"<<g_vkErrors.load()<<",\"elapsedMs\":"<<g_elapsedMs.load()<<",\"lastVkResult\":"<<g_lastVkResult.load()
  <<",\"vulkanInstancesCreatedTotal\":"<<g_vulkanInstancesCreated.load()<<",\"vulkanInstancesDestroyedTotal\":"<<g_vulkanInstancesDestroyed.load()<<",\"activeVulkanInstances\":"<<g_activeVulkanInstances.load()
  <<",\"vulkanDevicesCreatedTotal\":"<<g_vulkanDevicesCreated.load()<<",\"vulkanDevicesDestroyedTotal\":"<<g_vulkanDevicesDestroyed.load()<<",\"activeVulkanDevices\":"<<g_activeVulkanDevices.load()
  <<",\"nativeWindowsAcquiredTotal\":"<<g_nativeWindowsAcquired.load()<<",\"nativeWindowsReleasedTotal\":"<<g_nativeWindowsReleased.load()<<",\"activeNativeWindows\":"<<g_activeNativeWindows.load()
  <<",\"pendingGpuSubmissions\":"<<g_pendingGpuSubmissions.load()<<",\"pendingGpuFenceSampleAgeMs\":"<<(g_pendingGpuFenceSampleTimeNs.load()>0?std::max<int64_t>(0,(std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::steady_clock::now().time_since_epoch()).count()-g_pendingGpuFenceSampleTimeNs.load())/1000000LL):-1)<<",\"surfaceCleanupFailures\":"<<g_surfaceCleanupFailures.load()<<"}";
 auto value=out.str();return env->NewStringUTF(value.c_str());
}
