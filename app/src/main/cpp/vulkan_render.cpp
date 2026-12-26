
#include <jni.h>
#include <vulkan/vulkan.h>
#include "triangle_shaders.h"
#include "vulkan_pipeline_cache.h"
#include "vulkan_device_resources.h"
#include "vulkan_draw_recorder.h"
#include "vulkan_guest_draw_bridge.h"
#include "vulkan_guest_buffer_bridge.h"
#include "vulkan_guest_buffer_cache.h"
#include "maxwell_decoder.h"
#include "maxwell_command_stream.h"
#include "maxwell_b_state.h"
#include "maxwell_vulkan_draw_description.h"
#include "maxwell_guest_command_processor.h"
#include "guest_gpu_memory.h"
#include "guest_draw_runtime.h"
#include "guest_gpu_buffer_snapshot.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"
#include <cstdint>
#include <new>
#include <chrono>
#include <cstring>
#include <sstream>
#include <string>
#include <vector>
namespace {
struct R { std::unique_ptr<peanuts::vulkan::VulkanDeviceResourceManager> deviceResources; peanuts::vulkan::VulkanResourceLease imageResource,viewResource,passResource,framebufferResource,readbackResource; std::string resourceError; VkInstance i=VK_NULL_HANDLE; VkPhysicalDevice p=VK_NULL_HANDLE; VkDevice d=VK_NULL_HANDLE; VkQueue q=VK_NULL_HANDLE; uint32_t family=0; VkImage image=VK_NULL_HANDLE; VkDeviceMemory imem=VK_NULL_HANDLE; VkImageView view=VK_NULL_HANDLE; VkRenderPass pass=VK_NULL_HANDLE; VkFramebuffer fb=VK_NULL_HANDLE; VkShaderModule vs=VK_NULL_HANDLE,fs=VK_NULL_HANDLE; VkPipelineLayout layout=VK_NULL_HANDLE; VkPipeline pipe=VK_NULL_HANDLE; VkBuffer buf=VK_NULL_HANDLE; VkDeviceMemory bmem=VK_NULL_HANDLE; VkBuffer vertexBuf=VK_NULL_HANDLE; VkDeviceMemory vertexMem=VK_NULL_HANDLE; VkBuffer indexBuf=VK_NULL_HANDLE; VkDeviceMemory indexMem=VK_NULL_HANDLE; VkCommandPool pool=VK_NULL_HANDLE; VkFence fence=VK_NULL_HANDLE; };
std::string jsonEscape(const char* value){std::string out;for(const unsigned char ch:std::string(value?value:"")){if(ch=='"'||ch=='\\'){out.push_back('\\');out.push_back(static_cast<char>(ch));}else if(ch>=0x20){out.push_back(static_cast<char>(ch));}}return out;}
std::string error(const char*s,VkResult r){return std::string("{\"ok\":false,\"stage\":\"")+s+"\",\"vkResult\":"+std::to_string(r)+"}";}
void destroy(R&g){
 if(g.d)vkDeviceWaitIdle(g.d);
 if(g.deviceResources){const uint64_t last=g.deviceResources->lastSubmittedSerial();if(last>g.deviceResources->completedSerial()){std::string ignored;(void)g.deviceResources->collectCompletedSubmission(last,ignored);}}
 if(g.d){
  if(g.fence)vkDestroyFence(g.d,g.fence,nullptr);
  if(g.pipe)vkDestroyPipeline(g.d,g.pipe,nullptr);
  if(g.layout)vkDestroyPipelineLayout(g.d,g.layout,nullptr);
  if(g.vs)vkDestroyShaderModule(g.d,g.vs,nullptr);
  if(g.fs)vkDestroyShaderModule(g.d,g.fs,nullptr);
  if(g.framebufferResource){g.framebufferResource.reset();g.fb=VK_NULL_HANDLE;}else if(g.fb)vkDestroyFramebuffer(g.d,g.fb,nullptr);
  if(g.passResource){g.passResource.reset();g.pass=VK_NULL_HANDLE;}else if(g.pass)vkDestroyRenderPass(g.d,g.pass,nullptr);
  if(g.viewResource){g.viewResource.reset();g.view=VK_NULL_HANDLE;}else if(g.view)vkDestroyImageView(g.d,g.view,nullptr);
  if(g.imageResource){g.imageResource.reset();g.image=VK_NULL_HANDLE;g.imem=VK_NULL_HANDLE;}else{if(g.image)vkDestroyImage(g.d,g.image,nullptr);if(g.imem)vkFreeMemory(g.d,g.imem,nullptr);}
  if(g.readbackResource){g.readbackResource.reset();g.buf=VK_NULL_HANDLE;g.bmem=VK_NULL_HANDLE;}else{if(g.buf)vkDestroyBuffer(g.d,g.buf,nullptr);if(g.bmem)vkFreeMemory(g.d,g.bmem,nullptr);}
  if(g.vertexBuf)vkDestroyBuffer(g.d,g.vertexBuf,nullptr);if(g.vertexMem)vkFreeMemory(g.d,g.vertexMem,nullptr);
  if(g.indexBuf)vkDestroyBuffer(g.d,g.indexBuf,nullptr);if(g.indexMem)vkFreeMemory(g.d,g.indexMem,nullptr);
  if(g.deviceResources){std::string ignored;(void)g.deviceResources->resetAfterDeviceIdle(ignored);g.deviceResources.reset();}
  if(g.pool)vkDestroyCommandPool(g.d,g.pool,nullptr);vkDestroyDevice(g.d,nullptr);
 }
 if(g.i)vkDestroyInstance(g.i,nullptr);
}
bool memtype(R&g,uint32_t bits,VkMemoryPropertyFlags flags,uint32_t&idx){VkPhysicalDeviceMemoryProperties m{};vkGetPhysicalDeviceMemoryProperties(g.p,&m);for(uint32_t n=0;n<m.memoryTypeCount;n++)if((bits&(1u<<n))&&(m.memoryTypes[n].propertyFlags&flags)==flags){idx=n;return true;}return false;}
VkResult makeHostBuffer(R&g,const uint8_t*data,VkDeviceSize size,VkBufferUsageFlags usage,VkBuffer&buffer,VkDeviceMemory&memory){
 if(!data||size==0)return VK_ERROR_INITIALIZATION_FAILED;
 VkBufferCreateInfo b{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};b.size=size;b.usage=usage;b.sharingMode=VK_SHARING_MODE_EXCLUSIVE;
 VkResult r=vkCreateBuffer(g.d,&b,nullptr,&buffer);if(r)return r;
 VkMemoryRequirements req{};vkGetBufferMemoryRequirements(g.d,buffer,&req);uint32_t type=0;
 if(!memtype(g,req.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,type))return VK_ERROR_FEATURE_NOT_PRESENT;
 VkMemoryAllocateInfo a{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};a.allocationSize=req.size;a.memoryTypeIndex=type;
 r=vkAllocateMemory(g.d,&a,nullptr,&memory);if(r)return r;
 r=vkBindBufferMemory(g.d,buffer,memory,0);if(r)return r;
 void*mapped=nullptr;r=vkMapMemory(g.d,memory,0,size,0,&mapped);if(r)return r;
 std::memcpy(mapped,data,static_cast<size_t>(size));vkUnmapMemory(g.d,memory);return VK_SUCCESS;
}
void pushMethod(std::vector<uint32_t>&words,uint16_t method,uint32_t value){words.push_back((5u<<29u)|(1u<<16u)|(method>>2u));words.push_back(value);}
bool buildGuestDrawFixture(peanuts::runtime::GuestDrawRuntime& guestRuntime,peanuts::maxwell::VulkanPipelineStateDescription&description,std::string&failure,size_t&mappedPackets,size_t&mappedWrites){
 mappedPackets=0;mappedWrites=0;using namespace peanuts;
 constexpr uint32_t memoryHandle=21;constexpr size_t allocationSize=0x10000,mappingSize=0x800,commandOffset=0x200;
 const float positions[9]={0.0f,0.82f,0.0f,0.82f,-0.72f,0.0f,-0.82f,-0.72f,0.0f};const uint16_t indices[3]={0,1,2};
 std::string runtimeError;
 if(!guestRuntime.initialize(0x10000000,0x1000,16,memoryHandle,allocationSize,mappingSize,runtimeError)){failure="guestDrawRuntimeInitialize:"+runtimeError;return false;}
 const uint64_t base=guestRuntime.mappedGpuVa(),indexBase=base+0x100,indexLimit=indexBase+sizeof(indices)+1u;
 std::vector<uint32_t>words;
 pushMethod(words,0x0000,maxwell::kMaxwellBClassId);pushMethod(words,0x1160,(2u<<21u)|(7u<<27u));pushMethod(words,0x1c00,0x100cu);
 pushMethod(words,0x1c04,static_cast<uint32_t>(base>>32u));pushMethod(words,0x1c08,static_cast<uint32_t>(base));
 pushMethod(words,0x1f00,static_cast<uint32_t>((base+mappingSize-1u)>>32u));
 pushMethod(words,0x1f04,static_cast<uint32_t>(base+mappingSize-1u));
 pushMethod(words,0x1880,0u);
 pushMethod(words,0x17c8,static_cast<uint32_t>(indexBase>>32u));pushMethod(words,0x17cc,static_cast<uint32_t>(indexBase));
 pushMethod(words,0x17d0,static_cast<uint32_t>(indexLimit>>32u));pushMethod(words,0x17d4,static_cast<uint32_t>(indexLimit));pushMethod(words,0x17d8,1u);pushMethod(words,0x17dc,0u);pushMethod(words,0x1618,4u);pushMethod(words,0x17e0,3u);
 if(words.empty()||words.size()>(mappingSize-commandOffset)/sizeof(uint32_t)){failure="guestCommandFixtureSizeInvalid";return false;}
 std::vector<uint8_t>backing(allocationSize,0);std::memcpy(backing.data(),positions,sizeof(positions));std::memcpy(backing.data()+0x100,indices,sizeof(indices));
 for(size_t i=0;i<words.size();++i){const uint32_t v=words[i];const size_t o=commandOffset+i*sizeof(uint32_t);backing[o]=uint8_t(v);backing[o+1]=uint8_t(v>>8u);backing[o+2]=uint8_t(v>>16u);backing[o+3]=uint8_t(v>>24u);}
 if(!guestRuntime.writeAllocation(memoryHandle,0,backing.data(),backing.size(),runtimeError)){failure="guestDrawRuntimeWrite:"+runtimeError;return false;}
 maxwell::GuestCommandProcessReport processed{};if(!guestRuntime.processPushbuffer(base+commandOffset,words.size(),processed)){failure="guestDrawRuntimeCommandProcessor:"+processed.error;return false;}
 mappedPackets=processed.commandPackets;mappedWrites=processed.methodWrites;
 if(processed.drawCommands!=1||processed.draws.size()!=1||processed.readyDraws!=1||processed.rejectedDraws!=0){failure="guestDrawRuntimeDrawValidationFailed";return false;}
 description=processed.draws.front().description;
 if(!description.readyForVulkanPipeline||!description.indexed||description.indexElementBytes!=sizeof(uint16_t)||description.elementCount!=3||description.bindings.size()!=1||description.attributes.size()!=1||description.indexGpuAddress!=indexBase||description.indexRequiredBytes!=sizeof(indices)){failure="guestDrawDescriptionNotReady:"+description.status;return false;}
 return true;
}
VkResult makeImage(R&g,uint32_t w,uint32_t h){
 VkImageCreateInfo x{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};x.imageType=VK_IMAGE_TYPE_2D;x.format=VK_FORMAT_R8G8B8A8_UNORM;x.extent={w,h,1};x.mipLevels=1;x.arrayLayers=1;x.samples=VK_SAMPLE_COUNT_1_BIT;x.tiling=VK_IMAGE_TILING_OPTIMAL;x.usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT;x.sharingMode=VK_SHARING_MODE_EXCLUSIVE;
 VkResult r=vkCreateImage(g.d,&x,nullptr,&g.image);if(r)return r;
 VkMemoryRequirements m{};vkGetImageMemoryRequirements(g.d,g.image,&m);uint32_t t;if(!memtype(g,m.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,t))return VK_ERROR_FEATURE_NOT_PRESENT;
 VkMemoryAllocateInfo a{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};a.allocationSize=m.size;a.memoryTypeIndex=t;r=vkAllocateMemory(g.d,&a,nullptr,&g.imem);if(r)return r;
 r=vkBindImageMemory(g.d,g.image,g.imem,0);if(r)return r;
 if(!g.deviceResources->adoptImageAllocation(g.image,g.imem,g.imageResource,g.resourceError))return VK_ERROR_INITIALIZATION_FAILED;
 VkImageViewCreateInfo v{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};v.image=g.image;v.viewType=VK_IMAGE_VIEW_TYPE_2D;v.format=VK_FORMAT_R8G8B8A8_UNORM;v.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};
 r=vkCreateImageView(g.d,&v,nullptr,&g.view);if(r)return r;
 if(!g.deviceResources->adoptImageView(g.view,{g.imageResource},g.viewResource,g.resourceError)){vkDestroyImageView(g.d,g.view,nullptr);g.view=VK_NULL_HANDLE;return VK_ERROR_INITIALIZATION_FAILED;}
 return VK_SUCCESS;
}
}
extern "C" JNIEXPORT jstring JNICALL Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderTriangle(JNIEnv*e,jobject){
 R g; struct DeferredDeviceCleanup { R& resources; ~DeferredDeviceCleanup() { destroy(resources); } } cleanup{g}; VkResult r;const uint32_t w=256,h=256;uint32_t loaderApiVersion=VK_API_VERSION_1_0;auto enumerateInstanceVersion=reinterpret_cast<PFN_vkEnumerateInstanceVersion>(vkGetInstanceProcAddr(VK_NULL_HANDLE,"vkEnumerateInstanceVersion"));if(!enumerateInstanceVersion||enumerateInstanceVersion(&loaderApiVersion)!=VK_SUCCESS||loaderApiVersion<VK_API_VERSION_1_1){auto s=error("vulkan11Required",VK_ERROR_INCOMPATIBLE_DRIVER);return e->NewStringUTF(s.c_str());}VkApplicationInfo a{VK_STRUCTURE_TYPE_APPLICATION_INFO};a.pApplicationName="Peanuts offscreen renderer";a.apiVersion=VK_API_VERSION_1_1;VkInstanceCreateInfo ic{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};ic.pApplicationInfo=&a;r=vkCreateInstance(&ic,nullptr,&g.i);if(r){auto s=error("instance",r);return e->NewStringUTF(s.c_str());}
 uint32_t n=0;r=vkEnumeratePhysicalDevices(g.i,&n,nullptr);if(r||!n){return e->NewStringUTF("{\"ok\":false,\"stage\":\"physicalDevices\"}");}std::vector<VkPhysicalDevice> ps(n);vkEnumeratePhysicalDevices(g.i,&n,ps.data());g.p=ps[0];VkPhysicalDeviceProperties deviceProperties{};vkGetPhysicalDeviceProperties(g.p,&deviceProperties);if(deviceProperties.apiVersion<VK_API_VERSION_1_1){auto s=error("vulkan11Required",VK_ERROR_FEATURE_NOT_PRESENT);return e->NewStringUTF(s.c_str());}VkPhysicalDeviceFeatures deviceFeatures{};vkGetPhysicalDeviceFeatures(g.p,&deviceFeatures);VkFormatProperties colorFormatProperties{};vkGetPhysicalDeviceFormatProperties(g.p,VK_FORMAT_R8G8B8A8_UNORM,&colorFormatProperties);const VkFormatFeatureFlags requiredColorFeatures=VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT|VK_FORMAT_FEATURE_TRANSFER_SRC_BIT;if((colorFormatProperties.optimalTilingFeatures&requiredColorFeatures)!=requiredColorFeatures){return e->NewStringUTF("{\"ok\":false,\"stage\":\"formatSupport\",\"format\":\"R8G8B8A8_UNORM\"}");}uint32_t qn=0;vkGetPhysicalDeviceQueueFamilyProperties(g.p,&qn,nullptr);std::vector<VkQueueFamilyProperties> qs(qn);vkGetPhysicalDeviceQueueFamilyProperties(g.p,&qn,qs.data());bool found=false;for(uint32_t x=0;x<qn;x++)if(qs[x].queueCount&&(qs[x].queueFlags&VK_QUEUE_GRAPHICS_BIT)){g.family=x;found=true;break;}if(!found){return e->NewStringUTF("{\"ok\":false,\"stage\":\"graphicsQueue\"}");}
 float pr=1;VkDeviceQueueCreateInfo qi{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};qi.queueFamilyIndex=g.family;qi.queueCount=1;qi.pQueuePriorities=&pr;VkDeviceCreateInfo di{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};di.queueCreateInfoCount=1;di.pQueueCreateInfos=&qi;r=vkCreateDevice(g.p,&di,nullptr,&g.d);if(r){auto s=error("device",r);return e->NewStringUTF(s.c_str());}vkGetDeviceQueue(g.d,g.family,0,&g.q);
 try {
  g.deviceResources=std::make_unique<peanuts::vulkan::VulkanDeviceResourceManager>(g.i,g.p,g.d);
 } catch (const std::bad_alloc&) {
  auto s=error("deviceResourceManagerHostAllocation",VK_ERROR_OUT_OF_HOST_MEMORY);
  return e->NewStringUTF(s.c_str());
 }
 std::string deviceResourceError;
 if(!g.deviceResources->initialize(deviceResourceError)){std::string message=R"({"ok":false,"stage":"deviceResourceManager","detail":")"+deviceResourceError+R"("})";return e->NewStringUTF(message.c_str());}
 r=makeImage(g,w,h);if(r){auto s=error("image",r);return e->NewStringUTF(s.c_str());}
 VkAttachmentDescription at{};at.format=VK_FORMAT_R8G8B8A8_UNORM;at.samples=VK_SAMPLE_COUNT_1_BIT;at.loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR;at.storeOp=VK_ATTACHMENT_STORE_OP_STORE;at.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED;at.finalLayout=VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;VkAttachmentReference ar{0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};VkSubpassDescription sub{};sub.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS;sub.colorAttachmentCount=1;sub.pColorAttachments=&ar;VkRenderPassCreateInfo rp{VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};rp.attachmentCount=1;rp.pAttachments=&at;rp.subpassCount=1;rp.pSubpasses=&sub;r=vkCreateRenderPass(g.d,&rp,nullptr,&g.pass);if(r){auto s=error("renderPass",r);return e->NewStringUTF(s.c_str());}if(!g.deviceResources->adoptRenderPass(g.pass,g.passResource,g.resourceError)){auto s=error("adoptRenderPass",VK_ERROR_INITIALIZATION_FAILED);return e->NewStringUTF(s.c_str());}
 VkFramebufferCreateInfo fb{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};fb.renderPass=g.pass;fb.attachmentCount=1;fb.pAttachments=&g.view;fb.width=w;fb.height=h;fb.layers=1;r=vkCreateFramebuffer(g.d,&fb,nullptr,&g.fb);if(r){auto s=error("framebuffer",r);return e->NewStringUTF(s.c_str());}if(!g.deviceResources->adoptFramebuffer(g.fb,{g.viewResource,g.passResource},g.framebufferResource,g.resourceError)){auto s=error("adoptFramebuffer",VK_ERROR_INITIALIZATION_FAILED);return e->NewStringUTF(s.c_str());}
 VkShaderModuleCreateInfo sm{VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};sm.codeSize=sizeof(peanuts_triangle_vert_spv);sm.pCode=peanuts_triangle_vert_spv;r=vkCreateShaderModule(g.d,&sm,nullptr,&g.vs);if(!r){sm.codeSize=sizeof(peanuts_triangle_frag_spv);sm.pCode=peanuts_triangle_frag_spv;r=vkCreateShaderModule(g.d,&sm,nullptr,&g.fs);}if(r){auto s=error("shaderModule",r);return e->NewStringUTF(s.c_str());}
 VkPipelineLayoutCreateInfo li{VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};r=vkCreatePipelineLayout(g.d,&li,nullptr,&g.layout);if(r){auto s=error("pipelineLayout",r);return e->NewStringUTF(s.c_str());}
 VkPipelineShaderStageCreateInfo st[2]{};st[0].sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;st[0].stage=VK_SHADER_STAGE_VERTEX_BIT;st[0].module=g.vs;st[0].pName="main";st[1].sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;st[1].stage=VK_SHADER_STAGE_FRAGMENT_BIT;st[1].module=g.fs;st[1].pName="main";VkPipelineVertexInputStateCreateInfo vi{VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};VkPipelineInputAssemblyStateCreateInfo ia{VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO};ia.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;VkViewport vp{0,0,float(w),float(h),0,1};VkRect2D sc{{0,0},{w,h}};VkPipelineViewportStateCreateInfo vps{VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};vps.viewportCount=1;vps.pViewports=&vp;vps.scissorCount=1;vps.pScissors=&sc;VkPipelineRasterizationStateCreateInfo rs{VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};rs.polygonMode=VK_POLYGON_MODE_FILL;rs.cullMode=VK_CULL_MODE_NONE;rs.lineWidth=1;VkPipelineMultisampleStateCreateInfo ms{VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};ms.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT;VkPipelineColorBlendAttachmentState ba{};ba.colorWriteMask=15;VkPipelineColorBlendStateCreateInfo cb{VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};cb.attachmentCount=1;cb.pAttachments=&ba;VkGraphicsPipelineCreateInfo gp{VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};gp.stageCount=2;gp.pStages=st;gp.pVertexInputState=&vi;gp.pInputAssemblyState=&ia;gp.pViewportState=&vps;gp.pRasterizationState=&rs;gp.pMultisampleState=&ms;gp.pColorBlendState=&cb;gp.layout=g.layout;gp.renderPass=g.pass;peanuts::maxwell::VulkanPipelineStateDescription pipelineDescription{};
 peanuts::runtime::GuestDrawRuntime guestRuntime;std::string guestFixtureError;
 size_t mappedCommandPackets=0,mappedCommandWrites=0;
 if(!buildGuestDrawFixture(guestRuntime,pipelineDescription,guestFixtureError,mappedCommandPackets,mappedCommandWrites)){std::string message=R"({"ok":false,"stage":"guestDrawFixture","detail":")"+guestFixtureError+R"("})";return e->NewStringUTF(message.c_str());}
 auto& pipelineCache=g.deviceResources->pipelines();
  std::string pipelineError;
 if(!pipelineCache.createGraphicsPipeline(pipelineDescription,gp,g.pipe,pipelineError)){
  std::string message=R"({"ok":false,"stage":"graphicsPipelineCache","detail":")"+pipelineError+R"("})";
  return e->NewStringUTF(message.c_str());
 }
 VkDeviceSize bytes=VkDeviceSize(w)*h*4;VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};bci.size=bytes;bci.usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT;bci.sharingMode=VK_SHARING_MODE_EXCLUSIVE;r=vkCreateBuffer(g.d,&bci,nullptr,&g.buf);if(r){auto s=error("readbackBuffer",r);return e->NewStringUTF(s.c_str());}VkMemoryRequirements br{};vkGetBufferMemoryRequirements(g.d,g.buf,&br);uint32_t mt;if(!memtype(g,br.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,mt)){return e->NewStringUTF("{\"ok\":false,\"stage\":\"hostVisibleMemory\"}");}VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};mai.allocationSize=br.size;mai.memoryTypeIndex=mt;r=vkAllocateMemory(g.d,&mai,nullptr,&g.bmem);if(!r)r=vkBindBufferMemory(g.d,g.buf,g.bmem,0);if(r){auto s=error("readbackMemory",r);return e->NewStringUTF(s.c_str());}if(!g.deviceResources->adoptBufferAllocation(g.buf,g.bmem,g.readbackResource,g.resourceError)){auto s=error("adoptReadbackBuffer",VK_ERROR_INITIALIZATION_FAILED);return e->NewStringUTF(s.c_str());}
 auto& guestBufferCache=g.deviceResources->guestBuffers();
 peanuts::vulkan::DrawRecordingResources drawResources{};
 std::vector<peanuts::gpu::GuestGpuBufferSnapshot> drawSnapshots;
 std::string bridgeError;
 if(!peanuts::vulkan::acquireGuestDrawResources(guestRuntime,pipelineDescription,guestBufferCache,false,drawResources,drawSnapshots,bridgeError)){
  std::string message=R"({"ok":false,"stage":"guestDrawResourceBridge","detail":")"+bridgeError+R"("})";return e->NewStringUTF(message.c_str());
 }
 if(drawSnapshots.size()!=2||drawResources.vertexBuffers.size()!=1||!drawResources.indexBufferLease){
  return e->NewStringUTF(R"({"ok":false,"stage":"guestDrawResourceBridgeShape"})");
 }
 const auto& guestVertexSnapshot=drawSnapshots[0];
 const auto& guestIndexSnapshot=drawSnapshots[1];
 peanuts::vulkan::GuestBufferLease guestVertexLease=drawResources.vertexBuffers.front().lease;
 peanuts::vulkan::GuestBufferLease guestIndexLease=drawResources.indexBufferLease;
 peanuts::vulkan::GuestBufferLease reusedVertex,reusedIndex;bool vertexReuseHit=false,indexReuseHit=false;
 if(!guestBufferCache.acquireLease(guestVertexSnapshot.identity,guestVertexSnapshot.contentRevision,guestVertexSnapshot.bytes.data(),guestVertexSnapshot.bytes.size(),VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,reusedVertex,vertexReuseHit,bridgeError)||
    !guestBufferCache.acquireLease(guestIndexSnapshot.identity,guestIndexSnapshot.contentRevision,guestIndexSnapshot.bytes.data(),guestIndexSnapshot.bytes.size(),VK_BUFFER_USAGE_INDEX_BUFFER_BIT,reusedIndex,indexReuseHit,bridgeError)||
    !vertexReuseHit||!indexReuseHit){return e->NewStringUTF(R"({"ok":false,"stage":"guestBufferCacheReuse"})");}
  VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};pci.queueFamilyIndex=g.family;r=vkCreateCommandPool(g.d,&pci,nullptr,&g.pool);if(r){auto s=error("commandPool",r);return e->NewStringUTF(s.c_str());}VkCommandBuffer cmd;VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};cai.commandPool=g.pool;cai.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY;cai.commandBufferCount=1;r=vkAllocateCommandBuffers(g.d,&cai,&cmd);if(r){auto s=error("commandBuffer",r);return e->NewStringUTF(s.c_str());}
 VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};begin.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;r=vkBeginCommandBuffer(cmd,&begin);if(r){auto s=error("beginCommandBuffer",r);return e->NewStringUTF(s.c_str());}VkClearValue clear{};clear.color={{0.02f,0.03f,0.05f,1.f}};VkRenderPassBeginInfo rb{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};rb.renderPass=g.pass;rb.framebuffer=g.fb;rb.renderArea={{0,0},{w,h}};rb.clearValueCount=1;rb.pClearValues=&clear;vkCmdBeginRenderPass(cmd,&rb,VK_SUBPASS_CONTENTS_INLINE);peanuts::vulkan::DrawRecordingReport drawReport{};if(!peanuts::vulkan::recordValidatedDraw(cmd,g.pipe,pipelineDescription,drawResources,drawReport)){std::string message=R"({"ok":false,"stage":"indexedDrawRecord","detail":")"+drawReport.error+R"("})";return e->NewStringUTF(message.c_str());}vkCmdEndRenderPass(cmd);
 VkImageMemoryBarrier ib{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};ib.srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;ib.dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT;ib.oldLayout=VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;ib.newLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;ib.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;ib.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;ib.image=g.image;ib.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,nullptr,0,nullptr,1,&ib);VkBufferImageCopy cp{};cp.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1};cp.imageExtent={w,h,1};vkCmdCopyImageToBuffer(cmd,g.image,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,g.buf,1,&cp);VkBufferMemoryBarrier hb{VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER};hb.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;hb.dstAccessMask=VK_ACCESS_HOST_READ_BIT;hb.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;hb.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;hb.buffer=g.buf;hb.size=bytes;vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,0,nullptr,1,&hb,0,nullptr);r=vkEndCommandBuffer(cmd);if(r){auto s=error("endCommandBuffer",r);return e->NewStringUTF(s.c_str());}
  VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
  r=vkCreateFence(g.d,&fci,nullptr,&g.fence);
  const auto submitStart=std::chrono::steady_clock::now();
  VkSubmitInfo si{VK_STRUCTURE_TYPE_SUBMIT_INFO};
  si.commandBufferCount=1;
  si.pCommandBuffers=&cmd;
  std::vector<peanuts::vulkan::VulkanResourceLease> renderSubmissionResources={
      g.framebufferResource,g.imageResource,g.viewResource,g.passResource,g.readbackResource};
  bool reservationCanceledBeforeSubmit=false;
  bool prematureCollectionRejected=false;
  bool submissionReservedBeforeQueue=false;
  bool submissionCommittedAfterQueue=false;
  if(!r){
   // Exercise cancellation and pre-submit completion rejection, then reuse
   // serial 1 for the real queue submission.
   if(!g.deviceResources->prepareResourceSubmission(1,renderSubmissionResources,bridgeError))
    r=VK_ERROR_INITIALIZATION_FAILED;
   else{
    submissionReservedBeforeQueue=true;
    std::string prematureError;
    prematureCollectionRejected=
        !g.deviceResources->collectCompletedSubmission(1,prematureError) &&
        prematureError=="vulkanCompletionForPreparedSubmission";
    if(!g.deviceResources->cancelPreparedResourceSubmission(1,bridgeError))
     r=VK_ERROR_INITIALIZATION_FAILED;
    else reservationCanceledBeforeSubmit=true;
    if(!prematureCollectionRejected)r=VK_ERROR_INITIALIZATION_FAILED;
   }
  }
  if(!r&&!g.deviceResources->prepareResourceSubmission(1,renderSubmissionResources,bridgeError))
   r=VK_ERROR_INITIALIZATION_FAILED;
  if(!r){
   r=vkQueueSubmit(g.q,1,&si,g.fence);
   if(r!=VK_SUCCESS){
    std::string cancelError;
    (void)g.deviceResources->cancelPreparedResourceSubmission(1,cancelError);
   }else{
    if(!g.deviceResources->commitResourceSubmission(1,bridgeError))
     r=VK_ERROR_INITIALIZATION_FAILED;
    else submissionCommittedAfterQueue=true;
   }
  }
  // The manager now owns prepared/committed references. Release this temporary
  // caller vector so it cannot keep resources alive past fence collection.
  renderSubmissionResources.clear();
  bool revisionsReplaced=false,retainedBeforeFence=false,releasedAfterFence=false;
  if(!r){
   // Guest-buffer cache revisions are marked only after Vulkan accepts the
   // submission. Typed Vulkan resources were reserved before queue submission.
   if(!g.deviceResources->markSubmissionUsed(drawReport,1,bridgeError))
    r=VK_ERROR_INITIALIZATION_FAILED;
   if(!r){
    std::vector<uint8_t> changedVertex=guestVertexSnapshot.bytes;
    std::vector<uint8_t> changedIndex=guestIndexSnapshot.bytes;
    changedVertex[0]^=0x5Au;
    changedIndex[0]^=0xA5u;
    peanuts::vulkan::GuestBufferLease nextVertex,nextIndex;
    bool hit=false;
    if(!guestBufferCache.acquireLease(guestVertexSnapshot.identity,
       guestVertexSnapshot.contentRevision+1,changedVertex.data(),changedVertex.size(),
       VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,nextVertex,hit,bridgeError)||hit||!nextVertex)
     r=VK_ERROR_INITIALIZATION_FAILED;
    if(!r&&(!guestBufferCache.acquireLease(guestIndexSnapshot.identity,
       guestIndexSnapshot.contentRevision+1,changedIndex.data(),changedIndex.size(),
       VK_BUFFER_USAGE_INDEX_BUFFER_BIT,nextIndex,hit,bridgeError)||hit||!nextIndex))
     r=VK_ERROR_INITIALIZATION_FAILED;
    if(!r){
     revisionsReplaced=guestBufferCache.retiredCount()==2;
     if(!g.deviceResources->collectCompletedSubmission(0,bridgeError))
      r=VK_ERROR_INITIALIZATION_FAILED;
     retainedBeforeFence=revisionsReplaced&&guestBufferCache.retiredCount()==2;
     if(!retainedBeforeFence)r=VK_ERROR_INITIALIZATION_FAILED;
    }
   }
   if(!r)r=vkWaitForFences(g.d,1,&g.fence,VK_TRUE,10000000000ULL);
   if(!r){
    drawReport.retainedBufferLeases.clear();
    drawResources.vertexBuffers.clear();
    drawResources.indexBufferLease.reset();
    guestVertexLease.reset();
    guestIndexLease.reset();
    reusedVertex.reset();
    reusedIndex.reset();
    if(!g.deviceResources->collectCompletedSubmission(1,bridgeError))
     r=VK_ERROR_INITIALIZATION_FAILED;
    releasedAfterFence=guestBufferCache.retiredCount()==0;
    if(!releasedAfterFence)r=VK_ERROR_INITIALIZATION_FAILED;
   }
  }
  const auto fenceWaitNanoseconds=static_cast<uint64_t>(
      std::chrono::duration_cast<std::chrono::nanoseconds>(
          std::chrono::steady_clock::now()-submitStart).count());
  if(r){
   vkDeviceWaitIdle(g.d);
   drawReport.retainedBufferLeases.clear();
   drawResources.vertexBuffers.clear();
   drawResources.indexBufferLease.reset();
   guestVertexLease.reset();
   guestIndexLease.reset();
   reusedVertex.reset();
   reusedIndex.reset();
   auto s=error("drawLeaseSubmitFenceLifecycle",r);
   return e->NewStringUTF(s.c_str());
  }
 void*data=nullptr;r=vkMapMemory(g.d,g.bmem,0,bytes,0,&data);if(r){auto s=error("mapReadback",r);return e->NewStringUTF(s.c_str());}const uint8_t*p=static_cast<const uint8_t*>(data);uint32_t colored=0;uint64_t hash=1469598103934665603ULL;for(VkDeviceSize x=0;x<bytes;x++){hash^=p[x];hash*=1099511628211ULL;}for(uint32_t y=0;y<h;y++)for(uint32_t x=0;x<w;x++){size_t k=(size_t(y)*w+x)*4;if(p[k]>32||p[k+1]>32||p[k+2]>32)colored++;}vkUnmapMemory(g.d,g.bmem);
 if(g.pipe){vkDestroyPipeline(g.d,g.pipe,nullptr);g.pipe=VK_NULL_HANDLE;}
 if(g.layout){vkDestroyPipelineLayout(g.d,g.layout,nullptr);g.layout=VK_NULL_HANDLE;}
 if(g.vs){vkDestroyShaderModule(g.d,g.vs,nullptr);g.vs=VK_NULL_HANDLE;}
 if(g.fs){vkDestroyShaderModule(g.d,g.fs,nullptr);g.fs=VK_NULL_HANDLE;}
 g.framebufferResource.reset();g.fb=VK_NULL_HANDLE;
 g.passResource.reset();g.pass=VK_NULL_HANDLE;
 g.viewResource.reset();g.view=VK_NULL_HANDLE;
 g.imageResource.reset();g.image=VK_NULL_HANDLE;g.imem=VK_NULL_HANDLE;
 g.readbackResource.reset();g.buf=VK_NULL_HANDLE;g.bmem=VK_NULL_HANDLE;
 if(!g.deviceResources->resetAfterDeviceIdle(deviceResourceError)){std::string message=R"({"ok":false,"stage":"deviceResourceRetirement","detail":")"+deviceResourceError+R"("})";return e->NewStringUTF(message.c_str());}if(colored==0){return e->NewStringUTF(R"({"ok":false,"stage":"readbackValidation","detail":"noNonBackgroundPixels"})");}std::ostringstream out;out<<"{\"ok\":true,\"renderer\":\"offscreen Vulkan triangle\",\"deviceName\":\""<<jsonEscape(deviceProperties.deviceName)<<"\",\"vendorId\":"<<deviceProperties.vendorID<<",\"deviceId\":"<<deviceProperties.deviceID<<",\"deviceType\":"<<static_cast<uint32_t>(deviceProperties.deviceType)<<",\"apiVersion\":"<<deviceProperties.apiVersion<<",\"driverVersion\":"<<deviceProperties.driverVersion<<",\"queueFamilyIndex\":"<<g.family<<",\"queueFlags\":"<<qs[g.family].queueFlags<<",\"formatR8G8B8A8ColorAttachment\":true,\"formatTransferSource\":true,\"samplerAnisotropy\":"<<(deviceFeatures.samplerAnisotropy?"true":"false")<<",\"fenceWaitNanoseconds\":"<<fenceWaitNanoseconds<<",\"drawBufferLeaseCount\":2,\"drawSubmissionSerialMarked\":1,\"vertexAndIndexRevisionsReplacedWhileDrawPending\":"<<(revisionsReplaced?"true":"false")<<",\"oldRevisionsRetainedBeforeFence\":"<<(retainedBeforeFence?"true":"false")<<",\"oldRevisionsReleasedAfterFenceAndReportRelease\":"<<(releasedAfterFence?"true":"false")<<",\"width\":"<<w<<",\"height\":"<<h<<",\"drawCalls\":1,\"drawMode\":\"vkCmdDrawIndexed\",\"drawRecorded\":true,\"commandSource\":\"mappedGuestGpuVaAllocation\",\"commandPackets\":"<<mappedCommandPackets<<",\"commandMethodWrites\":"<<mappedCommandWrites<<",\"indexCount\":3,\"coloredPixels\":"<<colored<<",\"readbackValidated\":true,\"checksum\":\""<<std::hex<<hash<<"\",\"fenceWait\":\"passed\",\"submissionReservedBeforeQueueSubmit\":"<<(submissionReservedBeforeQueue?"true":"false")<<",\"preparedSerialCollectionRejected\":"<<(prematureCollectionRejected?"true":"false")<<",\"unusedReservationCancelled\":"<<(reservationCanceledBeforeSubmit?"true":"false")<<",\"submissionCommittedAfterQueueAccept\":"<<(submissionCommittedAfterQueue?"true":"false")<<"}";auto result=out.str();return e->NewStringUTF(result.c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_runGuestBufferRendererLifecycleTest(
    JNIEnv* env, jobject object) {
    return Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderTriangle(env, object);
}
