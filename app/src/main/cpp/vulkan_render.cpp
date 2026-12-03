
#include <jni.h>
#include <vulkan/vulkan.h>
#include "triangle_shaders.h"
#include "vulkan_pipeline_cache.h"
#include "vulkan_draw_recorder.h"
#include "vulkan_guest_buffer_bridge.h"
#include "vulkan_guest_buffer_cache.h"
#include "maxwell_decoder.h"
#include "maxwell_command_stream.h"
#include "maxwell_b_state.h"
#include "maxwell_vulkan_draw_description.h"
#include "guest_gpu_memory.h"
#include "guest_gpu_buffer_snapshot.h"
#include "tegra_gpu_address_space.h"
#include "tegra_gpu_buffer_validation.h"
#include <cstdint>
#include <cstring>
#include <sstream>
#include <string>
#include <vector>
namespace {
struct R { VkInstance i=VK_NULL_HANDLE; VkPhysicalDevice p=VK_NULL_HANDLE; VkDevice d=VK_NULL_HANDLE; VkQueue q=VK_NULL_HANDLE; uint32_t family=0; VkImage image=VK_NULL_HANDLE; VkDeviceMemory imem=VK_NULL_HANDLE; VkImageView view=VK_NULL_HANDLE; VkRenderPass pass=VK_NULL_HANDLE; VkFramebuffer fb=VK_NULL_HANDLE; VkShaderModule vs=VK_NULL_HANDLE,fs=VK_NULL_HANDLE; VkPipelineLayout layout=VK_NULL_HANDLE; VkPipeline pipe=VK_NULL_HANDLE; VkBuffer buf=VK_NULL_HANDLE; VkDeviceMemory bmem=VK_NULL_HANDLE; VkBuffer vertexBuf=VK_NULL_HANDLE; VkDeviceMemory vertexMem=VK_NULL_HANDLE; VkBuffer indexBuf=VK_NULL_HANDLE; VkDeviceMemory indexMem=VK_NULL_HANDLE; VkCommandPool pool=VK_NULL_HANDLE; VkFence fence=VK_NULL_HANDLE; };
std::string error(const char*s,VkResult r){return std::string("{\"ok\":false,\"stage\":\"")+s+"\",\"vkResult\":"+std::to_string(r)+"}";}
void destroy(R&g){if(g.d)vkDeviceWaitIdle(g.d);if(g.d){if(g.fence)vkDestroyFence(g.d,g.fence,nullptr);if(g.pipe)vkDestroyPipeline(g.d,g.pipe,nullptr);if(g.layout)vkDestroyPipelineLayout(g.d,g.layout,nullptr);if(g.vs)vkDestroyShaderModule(g.d,g.vs,nullptr);if(g.fs)vkDestroyShaderModule(g.d,g.fs,nullptr);if(g.fb)vkDestroyFramebuffer(g.d,g.fb,nullptr);if(g.pass)vkDestroyRenderPass(g.d,g.pass,nullptr);if(g.view)vkDestroyImageView(g.d,g.view,nullptr);if(g.image)vkDestroyImage(g.d,g.image,nullptr);if(g.imem)vkFreeMemory(g.d,g.imem,nullptr);if(g.buf)vkDestroyBuffer(g.d,g.buf,nullptr);if(g.bmem)vkFreeMemory(g.d,g.bmem,nullptr);if(g.vertexBuf)vkDestroyBuffer(g.d,g.vertexBuf,nullptr);if(g.vertexMem)vkFreeMemory(g.d,g.vertexMem,nullptr);if(g.indexBuf)vkDestroyBuffer(g.d,g.indexBuf,nullptr);if(g.indexMem)vkFreeMemory(g.d,g.indexMem,nullptr);if(g.pool)vkDestroyCommandPool(g.d,g.pool,nullptr);vkDestroyDevice(g.d,nullptr);}if(g.i)vkDestroyInstance(g.i,nullptr);}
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
void pushMethod(std::vector<uint32_t>&words,uint16_t method,uint32_t value){words.push_back((3u<<29u)|(method>>2u));words.push_back(value);}
bool buildGuestDrawFixture(peanuts::maxwell::VulkanPipelineStateDescription&description,peanuts::gpu::GuestGpuBufferSnapshot&vertexSnapshot,peanuts::gpu::GuestGpuBufferSnapshot&indexSnapshot,std::string&failure,size_t&mappedPackets,size_t&mappedWrites){
 mappedPackets=0;mappedWrites=0;
 using namespace peanuts;
 gpu::TegraGpuAddressSpace addressSpace;
 if(!addressSpace.addVaRegion(0x10000000,0x1000,16)||!addressSpace.registerMemory(21,0x10000)){failure="guestAddressSpaceSetup";return false;}
 uint64_t base=0;if(!addressSpace.allocateSpace(16,0x1000,0x1000,base)||!addressSpace.mapBufferAt(21,0,0x800,base)){failure="guestAddressMapping";return false;}
 gpu::GuestGpuMemory guestMemory;std::vector<uint8_t>backing(0x10000,0);
 const float positions[9]={0.0f,0.82f,0.0f,0.82f,-0.72f,0.0f,-0.82f,-0.72f,0.0f};const uint16_t indices[3]={0,1,2};
 std::memcpy(backing.data(),positions,sizeof(positions));std::memcpy(backing.data()+0x100,indices,sizeof(indices));
 std::vector<uint32_t>words;
 pushMethod(words,0x0000,maxwell::kMaxwellBClassId);pushMethod(words,0x1160,(2u<<21u)|(7u<<27u));
 pushMethod(words,0x1c00,12u|(1u<<12u));pushMethod(words,0x1c04,0u);pushMethod(words,0x1c08,static_cast<uint32_t>(base));
 pushMethod(words,0x17c8,0u);pushMethod(words,0x17cc,static_cast<uint32_t>(base+0x100));pushMethod(words,0x17d0,0u);pushMethod(words,0x17d4,static_cast<uint32_t>(base+0x1ff));pushMethod(words,0x17d8,1u);
 pushMethod(words,0x17e8,(4u<<28u)|(3u<<16u));
 constexpr size_t commandOffset=0x200;
 if(words.empty()||words.size()>(0x800-commandOffset)/sizeof(uint32_t)){failure="guestCommandFixtureSizeInvalid";return false;}
 for(size_t i=0;i<words.size();++i){const uint32_t word=words[i];const size_t offset=commandOffset+i*sizeof(uint32_t);backing[offset]=static_cast<uint8_t>(word);backing[offset+1]=static_cast<uint8_t>(word>>8u);backing[offset+2]=static_cast<uint8_t>(word>>16u);backing[offset+3]=static_cast<uint8_t>(word>>24u);}
 if(!guestMemory.mapAllocation(21,backing.data(),backing.size()).ok){failure="guestAllocationBacking";return false;}
 gpu::TegraGpuBufferValidation buffers(addressSpace,&guestMemory);
 maxwell::DecodeResult decoded;std::string decodeError;
 if(!maxwell::decodeMappedPushbuffer(buffers,base+commandOffset,words.size(),decoded,decodeError)){failure="mappedMaxwellPushbufferDecode:"+decodeError;return false;}
 mappedPackets=decoded.packets;mappedWrites=decoded.writes.size();
 maxwell::MaxwellBState state;const auto applied=state.apply(decoded);if(!applied.ok||applied.draws!=1){failure="maxwellStateApply:"+applied.error;return false;}
 maxwell::MaxwellVulkanDrawDescriptionBuilder builder(state,buffers);std::vector<maxwell::VulkanPipelineStateDescription>descriptions;
 if(!builder.build(0,descriptions)||descriptions.size()!=1){failure="maxwellDrawDescription:"+builder.error();return false;}
 description=descriptions.front();if(!description.readyForVulkanPipeline||!description.indexed||description.bindings.size()!=1||description.attributes.size()!=1){failure="guestDrawDescriptionNotReady:"+description.status;return false;}
 if(!gpu::snapshotMappedGuestBuffer(addressSpace,buffers,base,sizeof(positions),vertexSnapshot,failure))return false;
 if(!gpu::snapshotMappedGuestBuffer(addressSpace,buffers,base+0x100,sizeof(indices),indexSnapshot,failure))return false;
 return true;
}
VkResult makeImage(R&g,uint32_t w,uint32_t h){VkImageCreateInfo x{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};x.imageType=VK_IMAGE_TYPE_2D;x.format=VK_FORMAT_R8G8B8A8_UNORM;x.extent={w,h,1};x.mipLevels=1;x.arrayLayers=1;x.samples=VK_SAMPLE_COUNT_1_BIT;x.tiling=VK_IMAGE_TILING_OPTIMAL;x.usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT;x.sharingMode=VK_SHARING_MODE_EXCLUSIVE;VkResult r=vkCreateImage(g.d,&x,nullptr,&g.image);if(r)return r;VkMemoryRequirements m{};vkGetImageMemoryRequirements(g.d,g.image,&m);uint32_t t;if(!memtype(g,m.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,t))return VK_ERROR_FEATURE_NOT_PRESENT;VkMemoryAllocateInfo a{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};a.allocationSize=m.size;a.memoryTypeIndex=t;r=vkAllocateMemory(g.d,&a,nullptr,&g.imem);if(r)return r;r=vkBindImageMemory(g.d,g.image,g.imem,0);if(r)return r;VkImageViewCreateInfo v{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};v.image=g.image;v.viewType=VK_IMAGE_VIEW_TYPE_2D;v.format=VK_FORMAT_R8G8B8A8_UNORM;v.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};return vkCreateImageView(g.d,&v,nullptr,&g.view);}
}
extern "C" JNIEXPORT jstring JNICALL Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_renderTriangle(JNIEnv*e,jobject){
 R g;VkResult r;const uint32_t w=256,h=256;VkApplicationInfo a{VK_STRUCTURE_TYPE_APPLICATION_INFO};a.pApplicationName="Peanuts offscreen renderer";a.apiVersion=VK_API_VERSION_1_0;VkInstanceCreateInfo ic{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};ic.pApplicationInfo=&a;r=vkCreateInstance(&ic,nullptr,&g.i);if(r){auto s=error("instance",r);return e->NewStringUTF(s.c_str());}
 uint32_t n=0;r=vkEnumeratePhysicalDevices(g.i,&n,nullptr);if(r||!n){destroy(g);return e->NewStringUTF("{\"ok\":false,\"stage\":\"physicalDevices\"}");}std::vector<VkPhysicalDevice> ps(n);vkEnumeratePhysicalDevices(g.i,&n,ps.data());g.p=ps[0];uint32_t qn=0;vkGetPhysicalDeviceQueueFamilyProperties(g.p,&qn,nullptr);std::vector<VkQueueFamilyProperties> qs(qn);vkGetPhysicalDeviceQueueFamilyProperties(g.p,&qn,qs.data());bool found=false;for(uint32_t x=0;x<qn;x++)if(qs[x].queueCount&&(qs[x].queueFlags&VK_QUEUE_GRAPHICS_BIT)){g.family=x;found=true;break;}if(!found){destroy(g);return e->NewStringUTF("{\"ok\":false,\"stage\":\"graphicsQueue\"}");}
 float pr=1;VkDeviceQueueCreateInfo qi{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};qi.queueFamilyIndex=g.family;qi.queueCount=1;qi.pQueuePriorities=&pr;VkDeviceCreateInfo di{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};di.queueCreateInfoCount=1;di.pQueueCreateInfos=&qi;r=vkCreateDevice(g.p,&di,nullptr,&g.d);if(r){destroy(g);auto s=error("device",r);return e->NewStringUTF(s.c_str());}vkGetDeviceQueue(g.d,g.family,0,&g.q);
 r=makeImage(g,w,h);if(r){destroy(g);auto s=error("image",r);return e->NewStringUTF(s.c_str());}
 VkAttachmentDescription at{};at.format=VK_FORMAT_R8G8B8A8_UNORM;at.samples=VK_SAMPLE_COUNT_1_BIT;at.loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR;at.storeOp=VK_ATTACHMENT_STORE_OP_STORE;at.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED;at.finalLayout=VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;VkAttachmentReference ar{0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};VkSubpassDescription sub{};sub.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS;sub.colorAttachmentCount=1;sub.pColorAttachments=&ar;VkRenderPassCreateInfo rp{VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};rp.attachmentCount=1;rp.pAttachments=&at;rp.subpassCount=1;rp.pSubpasses=&sub;r=vkCreateRenderPass(g.d,&rp,nullptr,&g.pass);if(r){destroy(g);auto s=error("renderPass",r);return e->NewStringUTF(s.c_str());}
 VkFramebufferCreateInfo fb{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO};fb.renderPass=g.pass;fb.attachmentCount=1;fb.pAttachments=&g.view;fb.width=w;fb.height=h;fb.layers=1;r=vkCreateFramebuffer(g.d,&fb,nullptr,&g.fb);if(r){destroy(g);auto s=error("framebuffer",r);return e->NewStringUTF(s.c_str());}
 VkShaderModuleCreateInfo sm{VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO};sm.codeSize=sizeof(peanuts_triangle_vert_spv);sm.pCode=peanuts_triangle_vert_spv;r=vkCreateShaderModule(g.d,&sm,nullptr,&g.vs);if(!r){sm.codeSize=sizeof(peanuts_triangle_frag_spv);sm.pCode=peanuts_triangle_frag_spv;r=vkCreateShaderModule(g.d,&sm,nullptr,&g.fs);}if(r){destroy(g);auto s=error("shaderModule",r);return e->NewStringUTF(s.c_str());}
 VkPipelineLayoutCreateInfo li{VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};r=vkCreatePipelineLayout(g.d,&li,nullptr,&g.layout);if(r){destroy(g);auto s=error("pipelineLayout",r);return e->NewStringUTF(s.c_str());}
 VkPipelineShaderStageCreateInfo st[2]{};st[0].sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;st[0].stage=VK_SHADER_STAGE_VERTEX_BIT;st[0].module=g.vs;st[0].pName="main";st[1].sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO;st[1].stage=VK_SHADER_STAGE_FRAGMENT_BIT;st[1].module=g.fs;st[1].pName="main";VkPipelineVertexInputStateCreateInfo vi{VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};VkPipelineInputAssemblyStateCreateInfo ia{VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO};ia.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;VkViewport vp{0,0,float(w),float(h),0,1};VkRect2D sc{{0,0},{w,h}};VkPipelineViewportStateCreateInfo vps{VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO};vps.viewportCount=1;vps.pViewports=&vp;vps.scissorCount=1;vps.pScissors=&sc;VkPipelineRasterizationStateCreateInfo rs{VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};rs.polygonMode=VK_POLYGON_MODE_FILL;rs.cullMode=VK_CULL_MODE_NONE;rs.lineWidth=1;VkPipelineMultisampleStateCreateInfo ms{VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};ms.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT;VkPipelineColorBlendAttachmentState ba{};ba.colorWriteMask=15;VkPipelineColorBlendStateCreateInfo cb{VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};cb.attachmentCount=1;cb.pAttachments=&ba;VkGraphicsPipelineCreateInfo gp{VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};gp.stageCount=2;gp.pStages=st;gp.pVertexInputState=&vi;gp.pInputAssemblyState=&ia;gp.pViewportState=&vps;gp.pRasterizationState=&rs;gp.pMultisampleState=&ms;gp.pColorBlendState=&cb;gp.layout=g.layout;gp.renderPass=g.pass;peanuts::maxwell::VulkanPipelineStateDescription pipelineDescription{};
 peanuts::gpu::GuestGpuBufferSnapshot guestVertexSnapshot{},guestIndexSnapshot{};std::string guestFixtureError;
 size_t mappedCommandPackets=0,mappedCommandWrites=0;
 if(!buildGuestDrawFixture(pipelineDescription,guestVertexSnapshot,guestIndexSnapshot,guestFixtureError,mappedCommandPackets,mappedCommandWrites)){destroy(g);std::string message=R"({"ok":false,"stage":"guestDrawFixture","detail":")"+guestFixtureError+R"("})";return e->NewStringUTF(message.c_str());}
 peanuts::vulkan::PipelineCache pipelineCache(g.p,g.d);
 if(!pipelineCache.initialize()){destroy(g);return e->NewStringUTF(R"({"ok":false,"stage":"pipelineCacheCreate"})");}
 std::string pipelineError;
 if(!pipelineCache.createGraphicsPipeline(pipelineDescription,gp,g.pipe,pipelineError)){
  pipelineCache.reset();destroy(g);std::string message=R"({"ok":false,"stage":"graphicsPipelineCache","detail":")"+pipelineError+R"("})";
  return e->NewStringUTF(message.c_str());
 }
 pipelineCache.reset();
 VkDeviceSize bytes=VkDeviceSize(w)*h*4;VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};bci.size=bytes;bci.usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT;bci.sharingMode=VK_SHARING_MODE_EXCLUSIVE;r=vkCreateBuffer(g.d,&bci,nullptr,&g.buf);if(r){destroy(g);auto s=error("readbackBuffer",r);return e->NewStringUTF(s.c_str());}VkMemoryRequirements br{};vkGetBufferMemoryRequirements(g.d,g.buf,&br);uint32_t mt;if(!memtype(g,br.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,mt)){destroy(g);return e->NewStringUTF("{\"ok\":false,\"stage\":\"hostVisibleMemory\"}");}VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};mai.allocationSize=br.size;mai.memoryTypeIndex=mt;r=vkAllocateMemory(g.d,&mai,nullptr,&g.bmem);if(!r)r=vkBindBufferMemory(g.d,g.buf,g.bmem,0);if(r){destroy(g);auto s=error("readbackMemory",r);return e->NewStringUTF(s.c_str());}
 peanuts::vulkan::GuestBufferCache guestBufferCache(g.p,g.d);
 peanuts::vulkan::GuestBuffer *guestVertexBuffer=nullptr,*guestIndexBuffer=nullptr;
 bool vertexCacheHit=false,indexCacheHit=false;std::string bridgeError;
 if(!guestBufferCache.acquire(guestVertexSnapshot.cacheKey,1,guestVertexSnapshot.bytes.data(),guestVertexSnapshot.bytes.size(),VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,guestVertexBuffer,vertexCacheHit,bridgeError)){guestBufferCache.reset();destroy(g);std::string message=R"({"ok":false,"stage":"guestVertexCache","detail":")"+bridgeError+R"("})";return e->NewStringUTF(message.c_str());}
 if(!guestBufferCache.acquire(guestIndexSnapshot.cacheKey,1,guestIndexSnapshot.bytes.data(),guestIndexSnapshot.bytes.size(),VK_BUFFER_USAGE_INDEX_BUFFER_BIT,guestIndexBuffer,indexCacheHit,bridgeError)){guestBufferCache.reset();destroy(g);std::string message=R"({"ok":false,"stage":"guestIndexCache","detail":")"+bridgeError+R"("})";return e->NewStringUTF(message.c_str());}
 peanuts::vulkan::GuestBuffer *reusedVertex=nullptr,*reusedIndex=nullptr;bool vertexReuseHit=false,indexReuseHit=false;
 if(!guestBufferCache.acquire(guestVertexSnapshot.cacheKey,1,guestVertexSnapshot.bytes.data(),guestVertexSnapshot.bytes.size(),VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,reusedVertex,vertexReuseHit,bridgeError)||
    !guestBufferCache.acquire(guestIndexSnapshot.cacheKey,1,guestIndexSnapshot.bytes.data(),guestIndexSnapshot.bytes.size(),VK_BUFFER_USAGE_INDEX_BUFFER_BIT,reusedIndex,indexReuseHit,bridgeError)||
    !vertexReuseHit||!indexReuseHit){guestBufferCache.reset();destroy(g);return e->NewStringUTF(R"({"ok":false,"stage":"guestBufferCacheReuse"})");}
 guestVertexBuffer=reusedVertex;guestIndexBuffer=reusedIndex;
  VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};pci.queueFamilyIndex=g.family;r=vkCreateCommandPool(g.d,&pci,nullptr,&g.pool);if(r){destroy(g);auto s=error("commandPool",r);return e->NewStringUTF(s.c_str());}VkCommandBuffer cmd;VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};cai.commandPool=g.pool;cai.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY;cai.commandBufferCount=1;r=vkAllocateCommandBuffers(g.d,&cai,&cmd);if(r){destroy(g);auto s=error("commandBuffer",r);return e->NewStringUTF(s.c_str());}
 VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};begin.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;r=vkBeginCommandBuffer(cmd,&begin);if(r){destroy(g);auto s=error("beginCommandBuffer",r);return e->NewStringUTF(s.c_str());}VkClearValue clear{};clear.color={{0.02f,0.03f,0.05f,1.f}};VkRenderPassBeginInfo rb{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO};rb.renderPass=g.pass;rb.framebuffer=g.fb;rb.renderArea={{0,0},{w,h}};rb.clearValueCount=1;rb.pClearValues=&clear;vkCmdBeginRenderPass(cmd,&rb,VK_SUBPASS_CONTENTS_INLINE);peanuts::vulkan::DrawRecordingResources drawResources{};drawResources.vertexBuffers.push_back({false,0,guestVertexBuffer->buffer,0,guestVertexBuffer->size});drawResources.indexBuffer=guestIndexBuffer->buffer;drawResources.indexBufferSize=guestIndexSnapshot.bytes.size();peanuts::vulkan::DrawRecordingReport drawReport{};if(!peanuts::vulkan::recordValidatedDraw(cmd,g.pipe,pipelineDescription,drawResources,drawReport)){guestBufferCache.reset();destroy(g);std::string message=R"({"ok":false,"stage":"indexedDrawRecord","detail":")"+drawReport.error+R"("})";return e->NewStringUTF(message.c_str());}vkCmdEndRenderPass(cmd);
 VkImageMemoryBarrier ib{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};ib.srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;ib.dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT;ib.oldLayout=VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;ib.newLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;ib.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;ib.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;ib.image=g.image;ib.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,nullptr,0,nullptr,1,&ib);VkBufferImageCopy cp{};cp.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1};cp.imageExtent={w,h,1};vkCmdCopyImageToBuffer(cmd,g.image,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,g.buf,1,&cp);VkBufferMemoryBarrier hb{VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER};hb.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;hb.dstAccessMask=VK_ACCESS_HOST_READ_BIT;hb.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;hb.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;hb.buffer=g.buf;hb.size=bytes;vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,0,nullptr,1,&hb,0,nullptr);r=vkEndCommandBuffer(cmd);if(r){guestBufferCache.reset();destroy(g);auto s=error("endCommandBuffer",r);return e->NewStringUTF(s.c_str());}
 VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};r=vkCreateFence(g.d,&fci,nullptr,&g.fence);VkSubmitInfo si{VK_STRUCTURE_TYPE_SUBMIT_INFO};si.commandBufferCount=1;si.pCommandBuffers=&cmd;if(!r)r=vkQueueSubmit(g.q,1,&si,g.fence);if(!r){guestBufferCache.markUsed(guestVertexSnapshot.cacheKey,VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,1);guestBufferCache.markUsed(guestIndexSnapshot.cacheKey,VK_BUFFER_USAGE_INDEX_BUFFER_BIT,1);r=vkWaitForFences(g.d,1,&g.fence,VK_TRUE,10000000000ULL);}if(r){vkDeviceWaitIdle(g.d);guestBufferCache.reset();destroy(g);auto s=error("submitFenceWait",r);return e->NewStringUTF(s.c_str());}
 guestBufferCache.collect(1);guestBufferCache.reset();void*data=nullptr;r=vkMapMemory(g.d,g.bmem,0,bytes,0,&data);if(r){destroy(g);auto s=error("mapReadback",r);return e->NewStringUTF(s.c_str());}const uint8_t*p=static_cast<const uint8_t*>(data);uint32_t colored=0;uint64_t hash=1469598103934665603ULL;for(VkDeviceSize x=0;x<bytes;x++){hash^=p[x];hash*=1099511628211ULL;}for(uint32_t y=0;y<h;y++)for(uint32_t x=0;x<w;x++){size_t k=(size_t(y)*w+x)*4;if(p[k]>32||p[k+1]>32||p[k+2]>32)colored++;}vkUnmapMemory(g.d,g.bmem);destroy(g);std::ostringstream out;out<<"{\"ok\":true,\"renderer\":\"offscreen Vulkan triangle\",\"width\":"<<w<<",\"height\":"<<h<<",\"drawCalls\":1,\"drawMode\":\"vkCmdDrawIndexed\",\"drawRecorded\":true,\"commandSource\":\"mappedGuestGpuVaAllocation\",\"commandPackets\":"<<mappedCommandPackets<<",\"commandMethodWrites\":"<<mappedCommandWrites<<",\"indexCount\":3,\"coloredPixels\":"<<colored<<",\"checksum\":\""<<std::hex<<hash<<"\",\"fenceWait\":\"passed\"}";auto result=out.str();return e->NewStringUTF(result.c_str());
}
