#include <jni.h>
#include "vulkan_device_resources.h"
#include <vulkan/vulkan.h>
#include <algorithm>
#include <cstdint>
#include <new>
#include <sstream>
#include <string>
#include <vector>

namespace {
struct ResourceTest {
 std::unique_ptr<peanuts::vulkan::VulkanDeviceResourceManager> deviceResources;
 peanuts::vulkan::VulkanResourceLease stagingResource,textureResource,viewResource,samplerResource,descriptorResource;
 VkInstance instance=VK_NULL_HANDLE;
 VkPhysicalDevice physical=VK_NULL_HANDLE;
 VkDevice device=VK_NULL_HANDLE;
 VkQueue queue=VK_NULL_HANDLE;
 uint32_t family=0;
 VkBuffer staging=VK_NULL_HANDLE;
 VkDeviceMemory stagingMemory=VK_NULL_HANDLE;
 VkImage texture=VK_NULL_HANDLE;
 VkDeviceMemory textureMemory=VK_NULL_HANDLE;
 VkImageView view=VK_NULL_HANDLE;
 VkSampler sampler=VK_NULL_HANDLE;
 VkDescriptorSetLayout setLayout=VK_NULL_HANDLE;
 VkDescriptorPool descriptorPool=VK_NULL_HANDLE;
 VkDescriptorSet descriptorSet=VK_NULL_HANDLE;
 VkCommandPool commandPool=VK_NULL_HANDLE;
 VkFence fence=VK_NULL_HANDLE;
 VkDeviceSize stagingBytes=0;
 VkDeviceSize textureBytes=0;
 VkDeviceSize heapBytes=0;
 uint32_t stagingType=UINT32_MAX;
 uint32_t textureType=UINT32_MAX;
 VkPhysicalDeviceMemoryProperties memory{};
};
void destroy(ResourceTest& g) {
 if(g.device) vkDeviceWaitIdle(g.device);
 // Release dependants before their image/view/sampler parents.
 if(g.descriptorResource){g.descriptorResource.reset();g.descriptorPool=VK_NULL_HANDLE;g.setLayout=VK_NULL_HANDLE;g.descriptorSet=VK_NULL_HANDLE;}
 if(g.samplerResource){g.samplerResource.reset();g.sampler=VK_NULL_HANDLE;}
 if(g.viewResource){g.viewResource.reset();g.view=VK_NULL_HANDLE;}
 if(g.textureResource){g.textureResource.reset();g.texture=VK_NULL_HANDLE;g.textureMemory=VK_NULL_HANDLE;}
 if(g.stagingResource){g.stagingResource.reset();g.staging=VK_NULL_HANDLE;g.stagingMemory=VK_NULL_HANDLE;}
 if(g.deviceResources){std::string ignored;(void)g.deviceResources->resetAfterDeviceIdle(ignored);g.deviceResources.reset();}
 if(g.device) {
  if(g.fence) vkDestroyFence(g.device,g.fence,nullptr);
  if(g.commandPool) vkDestroyCommandPool(g.device,g.commandPool,nullptr);
  if(g.descriptorPool) vkDestroyDescriptorPool(g.device,g.descriptorPool,nullptr);
  if(g.sampler) vkDestroySampler(g.device,g.sampler,nullptr);
  if(g.view) vkDestroyImageView(g.device,g.view,nullptr);
  if(g.setLayout) vkDestroyDescriptorSetLayout(g.device,g.setLayout,nullptr);
  if(g.texture) vkDestroyImage(g.device,g.texture,nullptr);
  if(g.textureMemory) vkFreeMemory(g.device,g.textureMemory,nullptr);
  if(g.staging) vkDestroyBuffer(g.device,g.staging,nullptr);
  if(g.stagingMemory) vkFreeMemory(g.device,g.stagingMemory,nullptr);
  vkDestroyDevice(g.device,nullptr);
 }
 if(g.instance) vkDestroyInstance(g.instance,nullptr);
}
std::string fail(ResourceTest& g,const char* stage,VkResult r) {
 destroy(g);
 return std::string("{\"ok\":false,\"stage\":\"")+stage+"\",\"vkResult\":"+std::to_string(r)+"}";
}
bool chooseMemory(ResourceTest& g,uint32_t bits,VkMemoryPropertyFlags required,VkMemoryPropertyFlags preferred,uint32_t& out) {
 int fallback=-1;
 for(uint32_t i=0;i<g.memory.memoryTypeCount;i++) {
  if(!(bits&(1u<<i))) continue;
  VkMemoryPropertyFlags f=g.memory.memoryTypes[i].propertyFlags;
  if((f&required)!=required) continue;
  if((f&preferred)==preferred){out=i;return true;}
  if(fallback<0)fallback=int(i);
 }
 if(fallback<0)return false;
 out=uint32_t(fallback);return true;
}
}
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_validateResources(JNIEnv* env,jobject) {
 ResourceTest g;
 bool textureSubmissionPrepared=false,textureSubmissionCommitted=false,textureSubmissionFenceCollected=false;
 VkApplicationInfo ai{VK_STRUCTURE_TYPE_APPLICATION_INFO};
 ai.pApplicationName="Peanuts Vulkan Resource Validation";
 ai.apiVersion=VK_API_VERSION_1_0;
 VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};ici.pApplicationInfo=&ai;
 VkResult r=vkCreateInstance(&ici,nullptr,&g.instance);
 if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateInstance",r);return env->NewStringUTF(s.c_str());}
 uint32_t count=0;r=vkEnumeratePhysicalDevices(g.instance,&count,nullptr);
 if(r!=VK_SUCCESS||count==0){auto s=fail(g,"vkEnumeratePhysicalDevices",r==VK_SUCCESS?VK_ERROR_INITIALIZATION_FAILED:r);return env->NewStringUTF(s.c_str());}
 std::vector<VkPhysicalDevice> devices(count);r=vkEnumeratePhysicalDevices(g.instance,&count,devices.data());
 if(r!=VK_SUCCESS){auto s=fail(g,"vkEnumeratePhysicalDevices",r);return env->NewStringUTF(s.c_str());}
 g.physical=devices[0];vkGetPhysicalDeviceMemoryProperties(g.physical,&g.memory);
 for(uint32_t i=0;i<g.memory.memoryHeapCount;i++)g.heapBytes+=g.memory.memoryHeaps[i].size;
 uint32_t qcount=0;vkGetPhysicalDeviceQueueFamilyProperties(g.physical,&qcount,nullptr);
 std::vector<VkQueueFamilyProperties> queues(qcount);vkGetPhysicalDeviceQueueFamilyProperties(g.physical,&qcount,queues.data());
 bool found=false;for(uint32_t i=0;i<qcount;i++)if(queues[i].queueCount&&(queues[i].queueFlags&VK_QUEUE_GRAPHICS_BIT)&&(queues[i].queueFlags&VK_QUEUE_TRANSFER_BIT)){g.family=i;found=true;break;}
 if(!found){auto s=fail(g,"graphicsTransferQueue",VK_ERROR_FEATURE_NOT_PRESENT);return env->NewStringUTF(s.c_str());}
 float priority=1.f;VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};qci.queueFamilyIndex=g.family;qci.queueCount=1;qci.pQueuePriorities=&priority;
 VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};dci.queueCreateInfoCount=1;dci.pQueueCreateInfos=&qci;
 r=vkCreateDevice(g.physical,&dci,nullptr,&g.device);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateDevice",r);return env->NewStringUTF(s.c_str());}
 vkGetDeviceQueue(g.device,g.family,0,&g.queue);
 try {
  g.deviceResources=std::make_unique<peanuts::vulkan::VulkanDeviceResourceManager>(g.physical,g.device);
 } catch (const std::bad_alloc&) {
  auto s=fail(g,"deviceResourceManagerHostAllocation",VK_ERROR_OUT_OF_HOST_MEMORY);
  return env->NewStringUTF(s.c_str());
 }
 std::string resourceManagerError;
 if(!g.deviceResources->initialize(resourceManagerError)){auto s=fail(g,"deviceResourceManager",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 constexpr uint32_t width=4,height=4;constexpr VkDeviceSize uploadBytes=width*height*4;
 VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};bci.size=uploadBytes;bci.usage=VK_BUFFER_USAGE_TRANSFER_SRC_BIT;bci.sharingMode=VK_SHARING_MODE_EXCLUSIVE;
 r=vkCreateBuffer(g.device,&bci,nullptr,&g.staging);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateBuffer_staging",r);return env->NewStringUTF(s.c_str());}
 VkMemoryRequirements breq{};vkGetBufferMemoryRequirements(g.device,g.staging,&breq);g.stagingBytes=breq.size;
 if(!chooseMemory(g,breq.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT,VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,g.stagingType)){auto s=fail(g,"selectHostVisibleMemory",VK_ERROR_FEATURE_NOT_PRESENT);return env->NewStringUTF(s.c_str());}
 VkMemoryAllocateInfo bai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};bai.allocationSize=breq.size;bai.memoryTypeIndex=g.stagingType;
 r=vkAllocateMemory(g.device,&bai,nullptr,&g.stagingMemory);if(r!=VK_SUCCESS){auto s=fail(g,"vkAllocateMemory_staging",r);return env->NewStringUTF(s.c_str());}
 r=vkBindBufferMemory(g.device,g.staging,g.stagingMemory,0);if(r!=VK_SUCCESS){auto s=fail(g,"vkBindBufferMemory_staging",r);return env->NewStringUTF(s.c_str());}
 if(!g.deviceResources->adoptBufferAllocation(g.staging,g.stagingMemory,g.stagingResource,resourceManagerError)){auto s=fail(g,"adoptStagingAllocation",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 void* mapped=nullptr;r=vkMapMemory(g.device,g.stagingMemory,0,breq.size,0,&mapped);if(r!=VK_SUCCESS){auto s=fail(g,"vkMapMemory_staging",r);return env->NewStringUTF(s.c_str());}
 uint8_t pixels[uploadBytes];for(uint32_t i=0;i<uploadBytes;i+=4){pixels[i]=uint8_t(32+i*3);pixels[i+1]=uint8_t(180-i*2);pixels[i+2]=uint8_t(220);pixels[i+3]=255;}
 std::copy(pixels,pixels+uploadBytes,static_cast<uint8_t*>(mapped));
 VkMemoryPropertyFlags stagingFlags=g.memory.memoryTypes[g.stagingType].propertyFlags;
 if(!(stagingFlags&VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)){VkMappedMemoryRange range{VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE};range.memory=g.stagingMemory;range.offset=0;range.size=VK_WHOLE_SIZE;r=vkFlushMappedMemoryRanges(g.device,1,&range);}
 vkUnmapMemory(g.device,g.stagingMemory);if(r!=VK_SUCCESS){auto s=fail(g,"vkFlushMappedMemoryRanges",r);return env->NewStringUTF(s.c_str());}
 VkFormatProperties fp{};vkGetPhysicalDeviceFormatProperties(g.physical,VK_FORMAT_R8G8B8A8_UNORM,&fp);
 VkFormatFeatureFlags needed=VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT|VK_FORMAT_FEATURE_TRANSFER_DST_BIT;
 if((fp.optimalTilingFeatures&needed)!=needed){auto s=fail(g,"textureFormatFeatures",VK_ERROR_FORMAT_NOT_SUPPORTED);return env->NewStringUTF(s.c_str());}
 VkImageCreateInfo im{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};im.imageType=VK_IMAGE_TYPE_2D;im.format=VK_FORMAT_R8G8B8A8_UNORM;im.extent={width,height,1};im.mipLevels=1;im.arrayLayers=1;im.samples=VK_SAMPLE_COUNT_1_BIT;im.tiling=VK_IMAGE_TILING_OPTIMAL;im.usage=VK_IMAGE_USAGE_TRANSFER_DST_BIT|VK_IMAGE_USAGE_SAMPLED_BIT;im.sharingMode=VK_SHARING_MODE_EXCLUSIVE;im.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED;
 r=vkCreateImage(g.device,&im,nullptr,&g.texture);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateImage_texture",r);return env->NewStringUTF(s.c_str());}
 VkMemoryRequirements ireq{};vkGetImageMemoryRequirements(g.device,g.texture,&ireq);g.textureBytes=ireq.size;
 if(!chooseMemory(g,ireq.memoryTypeBits,0,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,g.textureType)){auto s=fail(g,"selectTextureMemory",VK_ERROR_FEATURE_NOT_PRESENT);return env->NewStringUTF(s.c_str());}
 VkMemoryAllocateInfo iai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};iai.allocationSize=ireq.size;iai.memoryTypeIndex=g.textureType;
 r=vkAllocateMemory(g.device,&iai,nullptr,&g.textureMemory);if(r!=VK_SUCCESS){auto s=fail(g,"vkAllocateMemory_texture",r);return env->NewStringUTF(s.c_str());}
 r=vkBindImageMemory(g.device,g.texture,g.textureMemory,0);if(r!=VK_SUCCESS){auto s=fail(g,"vkBindImageMemory_texture",r);return env->NewStringUTF(s.c_str());}
 if(!g.deviceResources->adoptImageAllocation(g.texture,g.textureMemory,g.textureResource,resourceManagerError)){auto s=fail(g,"adoptTextureAllocation",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 VkImageViewCreateInfo vi{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};vi.image=g.texture;vi.viewType=VK_IMAGE_VIEW_TYPE_2D;vi.format=VK_FORMAT_R8G8B8A8_UNORM;vi.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};
 r=vkCreateImageView(g.device,&vi,nullptr,&g.view);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateImageView",r);return env->NewStringUTF(s.c_str());}
 if(!g.deviceResources->adoptImageView(g.view,{g.textureResource},g.viewResource,resourceManagerError)){auto s=fail(g,"adoptTextureView",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 VkSamplerCreateInfo si{VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO};si.magFilter=VK_FILTER_LINEAR;si.minFilter=VK_FILTER_LINEAR;si.mipmapMode=VK_SAMPLER_MIPMAP_MODE_NEAREST;si.addressModeU=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;si.addressModeV=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;si.addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;si.maxLod=0.f;
 r=vkCreateSampler(g.device,&si,nullptr,&g.sampler);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateSampler",r);return env->NewStringUTF(s.c_str());}
 if(!g.deviceResources->adoptSampler(g.sampler,g.samplerResource,resourceManagerError)){auto s=fail(g,"adoptTextureSampler",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 VkDescriptorSetLayoutBinding binding{};binding.binding=0;binding.descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;binding.descriptorCount=1;binding.stageFlags=VK_SHADER_STAGE_FRAGMENT_BIT;
 VkDescriptorSetLayoutCreateInfo dl{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO};dl.bindingCount=1;dl.pBindings=&binding;
 r=vkCreateDescriptorSetLayout(g.device,&dl,nullptr,&g.setLayout);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateDescriptorSetLayout",r);return env->NewStringUTF(s.c_str());}
 VkDescriptorPoolSize ps{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,1};VkDescriptorPoolCreateInfo pi{VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};pi.maxSets=1;pi.poolSizeCount=1;pi.pPoolSizes=&ps;
 r=vkCreateDescriptorPool(g.device,&pi,nullptr,&g.descriptorPool);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateDescriptorPool",r);return env->NewStringUTF(s.c_str());}
 VkDescriptorSetAllocateInfo dai{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO};dai.descriptorPool=g.descriptorPool;dai.descriptorSetCount=1;dai.pSetLayouts=&g.setLayout;
 r=vkAllocateDescriptorSets(g.device,&dai,&g.descriptorSet);if(r!=VK_SUCCESS){auto s=fail(g,"vkAllocateDescriptorSets",r);return env->NewStringUTF(s.c_str());}
 if(!g.deviceResources->adoptDescriptorBundle(g.descriptorPool,g.setLayout,g.descriptorSet,{g.viewResource,g.samplerResource},g.descriptorResource,resourceManagerError)){auto s=fail(g,"adoptTextureDescriptorBundle",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 VkCommandPoolCreateInfo pci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};pci.queueFamilyIndex=g.family;
 r=vkCreateCommandPool(g.device,&pci,nullptr,&g.commandPool);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateCommandPool",r);return env->NewStringUTF(s.c_str());}
 VkCommandBuffer cmd=VK_NULL_HANDLE;VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};cai.commandPool=g.commandPool;cai.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY;cai.commandBufferCount=1;
 r=vkAllocateCommandBuffers(g.device,&cai,&cmd);if(r!=VK_SUCCESS){auto s=fail(g,"vkAllocateCommandBuffers",r);return env->NewStringUTF(s.c_str());}
 VkCommandBufferBeginInfo cbi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};cbi.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT;
 r=vkBeginCommandBuffer(cmd,&cbi);if(r!=VK_SUCCESS){auto s=fail(g,"vkBeginCommandBuffer",r);return env->NewStringUTF(s.c_str());}
 VkImageMemoryBarrier toTransfer{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};toTransfer.srcAccessMask=0;toTransfer.dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;toTransfer.oldLayout=VK_IMAGE_LAYOUT_UNDEFINED;toTransfer.newLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;toTransfer.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toTransfer.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toTransfer.image=g.texture;toTransfer.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};
 vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,nullptr,0,nullptr,1,&toTransfer);
 VkBufferImageCopy region{};region.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1};region.imageExtent={width,height,1};
 vkCmdCopyBufferToImage(cmd,g.staging,g.texture,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,1,&region);
 VkImageMemoryBarrier toShader{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};toShader.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;toShader.dstAccessMask=VK_ACCESS_SHADER_READ_BIT;toShader.oldLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;toShader.newLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;toShader.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toShader.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED;toShader.image=g.texture;toShader.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1};
 vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,0,0,nullptr,0,nullptr,1,&toShader);
 r=vkEndCommandBuffer(cmd);if(r!=VK_SUCCESS){auto s=fail(g,"vkEndCommandBuffer",r);return env->NewStringUTF(s.c_str());}
 VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};r=vkCreateFence(g.device,&fci,nullptr,&g.fence);if(r!=VK_SUCCESS){auto s=fail(g,"vkCreateFence",r);return env->NewStringUTF(s.c_str());}
 VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};submit.commandBufferCount=1;submit.pCommandBuffers=&cmd;
 if(!g.deviceResources->prepareResourceSubmission(1,{g.stagingResource,g.textureResource},resourceManagerError)){auto s=fail(g,"prepareTextureUploadResources",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 textureSubmissionPrepared=true;
 r=vkQueueSubmit(g.queue,1,&submit,g.fence);if(r!=VK_SUCCESS){std::string cancelError;(void)g.deviceResources->cancelPreparedResourceSubmission(1,cancelError);auto s=fail(g,"vkQueueSubmit",r);return env->NewStringUTF(s.c_str());}
 if(!g.deviceResources->commitResourceSubmission(1,resourceManagerError)){auto s=fail(g,"commitTextureUploadResources",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 textureSubmissionCommitted=true;
 r=vkWaitForFences(g.device,1,&g.fence,VK_TRUE,10000000000ULL);if(r!=VK_SUCCESS){auto s=fail(g,"vkWaitForFences",r);return env->NewStringUTF(s.c_str());}
 if(!g.deviceResources->collectCompletedSubmission(1,resourceManagerError)){auto s=fail(g,"collectTextureUploadResources",VK_ERROR_INITIALIZATION_FAILED);return env->NewStringUTF(s.c_str());}
 textureSubmissionFenceCollected=true;
 VkDescriptorImageInfo imageInfo{};imageInfo.sampler=g.sampler;imageInfo.imageView=g.view;imageInfo.imageLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
 VkWriteDescriptorSet write{VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET};write.dstSet=g.descriptorSet;write.dstBinding=0;write.descriptorCount=1;write.descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;write.pImageInfo=&imageInfo;
 vkUpdateDescriptorSets(g.device,1,&write,0,nullptr);
 // Drop the independent owner leases. The descriptor bundle must keep its
 // view/sampler alive, and the view must keep the texture allocation alive.
 g.viewResource.reset();g.view=VK_NULL_HANDLE;
 g.samplerResource.reset();g.sampler=VK_NULL_HANDLE;
 g.textureResource.reset();g.texture=VK_NULL_HANDLE;g.textureMemory=VK_NULL_HANDLE;
 std::string resetError;
 const bool resetRejectedWhileDescriptorOwnsDependencies=
     !g.deviceResources->resetAfterDeviceIdle(resetError) &&
     resetError=="vulkanOwnedResourceLeasesStillOwned";
 if(!resetRejectedWhileDescriptorOwnsDependencies){
  auto s=fail(g,"descriptorDependencyRetention",VK_ERROR_INITIALIZATION_FAILED);
  return env->NewStringUTF(s.c_str());
 }
 g.descriptorResource.reset();g.descriptorPool=VK_NULL_HANDLE;
 g.setLayout=VK_NULL_HANDLE;g.descriptorSet=VK_NULL_HANDLE;
 g.stagingResource.reset();g.staging=VK_NULL_HANDLE;g.stagingMemory=VK_NULL_HANDLE;
 if(!g.deviceResources->resetAfterDeviceIdle(resourceManagerError)){
  auto s=fail(g,"resourceManagerResetAfterLeaseRelease",VK_ERROR_INITIALIZATION_FAILED);
  return env->NewStringUTF(s.c_str());
 }
 VkPhysicalDeviceProperties props{};vkGetPhysicalDeviceProperties(g.physical,&props);
 const uint64_t tracked=g.stagingBytes+g.textureBytes;
 std::ostringstream out;out<<"{\"ok\":true,\"stage\":\"complete\",\"textureWidth\":"<<width<<",\"textureHeight\":"<<height<<",\"uploadBytes\":"<<uploadBytes<<",\"stagingAllocationBytes\":"<<g.stagingBytes<<",\"textureAllocationBytes\":"<<g.textureBytes<<",\"trackedAllocationBytes\":"<<tracked<<",\"reportedHeapBytes\":"<<g.heapBytes<<",\"stagingHostCoherent\":"<<((stagingFlags&VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)?"true":"false")<<",\"descriptorSetsAllocated\":1,\"descriptorUpdated\":true,\"descriptorBundleHeldViewSamplerAndTextureUntilRelease\":true,\"deviceResourceResetRejectedWhileDependenciesLeased\":true,\"deviceResourceResetSucceededAfterRelease\":true,\"textureLayout\":\"SHADER_READ_ONLY_OPTIMAL\",\"submissionPreparedBeforeQueueSubmit\":"<<(textureSubmissionPrepared?"true":"false")<<",\"submissionCommittedAfterQueueAccept\":"<<(textureSubmissionCommitted?"true":"false")<<",\"submissionFenceCollected\":"<<(textureSubmissionFenceCollected?"true":"false")<<",\"fence\":\"VK_SUCCESS\"}";
 std::string result=out.str();destroy(g);return env->NewStringUTF(result.c_str());
}
