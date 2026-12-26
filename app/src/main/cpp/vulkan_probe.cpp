#include <jni.h>
#include <adrenotools/driver.h>
#include <dlfcn.h>
#include <vulkan/vulkan.h>
#include <algorithm>
#include <cstring>
#include <sstream>
#include <string>
#include <vector>
namespace {
std::string ver(uint32_t v){std::ostringstream s;s<<VK_VERSION_MAJOR(v)<<"."<<VK_VERSION_MINOR(v)<<"."<<VK_VERSION_PATCH(v);return s.str();}
std::string esc(const char*p){std::string o;if(p)for(unsigned char c:std::string(p)){if(c=='"'||c=='\\'){o+='\\';o+=char(c);}else if(c>=32)o+=char(c);}return o;}
bool has(const std::vector<VkExtensionProperties>&v,const char*n){return std::any_of(v.begin(),v.end(),[n](const auto&e){return std::string(e.extensionName)==n;});}
}
extern "C" JNIEXPORT jstring JNICALL Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_query(JNIEnv*env,jobject){
 uint32_t loader=VK_API_VERSION_1_0;auto ev=reinterpret_cast<PFN_vkEnumerateInstanceVersion>(vkGetInstanceProcAddr(VK_NULL_HANDLE,"vkEnumerateInstanceVersion"));if(ev)ev(&loader);
 VkApplicationInfo ai{VK_STRUCTURE_TYPE_APPLICATION_INFO};ai.pApplicationName="Peanuts Atmosphere";ai.apiVersion=std::min(loader,uint32_t(VK_API_VERSION_1_1));
 VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};ici.pApplicationInfo=&ai;VkInstance inst=VK_NULL_HANDLE;VkResult r=vkCreateInstance(&ici,nullptr,&inst);
 if(r!=VK_SUCCESS){std::string s="{\"ok\":false,\"stage\":\"vkCreateInstance\",\"vkResult\":"+std::to_string(r)+"}";return env->NewStringUTF(s.c_str());}
 uint32_t n=0;r=vkEnumeratePhysicalDevices(inst,&n,nullptr);if(r!=VK_SUCCESS||!n){vkDestroyInstance(inst,nullptr);return env->NewStringUTF("{\"ok\":false,\"stage\":\"physicalDevices\"}");}
 std::vector<VkPhysicalDevice> ds(n);vkEnumeratePhysicalDevices(inst,&n,ds.data());std::ostringstream o;o<<"{\"ok\":true,\"loaderVersion\":\""<<ver(loader)<<"\",\"deviceCount\":"<<n<<",\"devices\":[";
 for(uint32_t i=0;i<n;i++){if(i)o<<",";auto p=ds[i];VkPhysicalDeviceProperties pr{};vkGetPhysicalDeviceProperties(p,&pr);VkPhysicalDeviceMemoryProperties mp{};vkGetPhysicalDeviceMemoryProperties(p,&mp);VkPhysicalDeviceFeatures f{};vkGetPhysicalDeviceFeatures(p,&f);
 uint32_t qn=0;vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,nullptr);std::vector<VkQueueFamilyProperties> qv(qn);if(qn)vkGetPhysicalDeviceQueueFamilyProperties(p,&qn,qv.data());uint32_t en=0;VkResult er=vkEnumerateDeviceExtensionProperties(p,nullptr,&en,nullptr);std::vector<VkExtensionProperties> ex;if(er==VK_SUCCESS&&en){ex.resize(en);er=vkEnumerateDeviceExtensionProperties(p,nullptr,&en,ex.data());}
 uint32_t gf=UINT32_MAX;for(uint32_t q=0;q<qn;q++)if(qv[q].queueCount&&(qv[q].queueFlags&VK_QUEUE_GRAPHICS_BIT)){gf=q;break;}
 bool dc=false,bc=false,ma=false,mb=false;VkResult dr=VK_SUCCESS,br=VK_SUCCESS,mr=VK_SUCCESS;VkDeviceSize allocSize=0;uint32_t mt=UINT32_MAX;VkMemoryPropertyFlags mf=0;
 if(gf!=UINT32_MAX){float priority=1.f;VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};qci.queueFamilyIndex=gf;qci.queueCount=1;qci.pQueuePriorities=&priority;VkPhysicalDeviceFeatures enabled{};VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};dci.queueCreateInfoCount=1;dci.pQueueCreateInfos=&qci;dci.pEnabledFeatures=&enabled;VkDevice dev=VK_NULL_HANDLE;dr=vkCreateDevice(p,&dci,nullptr,&dev);if(dr==VK_SUCCESS){dc=true;VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};bci.size=4096;bci.usage=VK_BUFFER_USAGE_TRANSFER_SRC_BIT|VK_BUFFER_USAGE_TRANSFER_DST_BIT;bci.sharingMode=VK_SHARING_MODE_EXCLUSIVE;VkBuffer b=VK_NULL_HANDLE;br=vkCreateBuffer(dev,&bci,nullptr,&b);if(br==VK_SUCCESS){bc=true;VkMemoryRequirements req{};vkGetBufferMemoryRequirements(dev,b,&req);allocSize=req.size;int pick=-1;for(uint32_t t=0;t<mp.memoryTypeCount;t++)if((req.memoryTypeBits&(1u<<t))&&(mp.memoryTypes[t].propertyFlags&VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)){pick=int(t);break;}if(pick<0)for(uint32_t t=0;t<mp.memoryTypeCount;t++)if(req.memoryTypeBits&(1u<<t)){pick=int(t);break;}if(pick>=0){mt=uint32_t(pick);mf=mp.memoryTypes[pick].propertyFlags;VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};mai.allocationSize=req.size;mai.memoryTypeIndex=mt;VkDeviceMemory mem=VK_NULL_HANDLE;mr=vkAllocateMemory(dev,&mai,nullptr,&mem);if(mr==VK_SUCCESS){ma=true;VkResult bind=vkBindBufferMemory(dev,b,mem,0);mb=bind==VK_SUCCESS;if(!mb)mr=bind;vkDestroyBuffer(dev,b,nullptr);b=VK_NULL_HANDLE;vkFreeMemory(dev,mem,nullptr);}}else mr=VK_ERROR_FEATURE_NOT_PRESENT;if(b!=VK_NULL_HANDLE)vkDestroyBuffer(dev,b,nullptr);}vkDestroyDevice(dev,nullptr);}}
 VkPhysicalDeviceDriverProperties dp{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};VkPhysicalDeviceProperties2 p2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2};bool dpAvail=loader>=VK_API_VERSION_1_1&&has(ex,VK_KHR_DRIVER_PROPERTIES_EXTENSION_NAME);if(dpAvail){p2.pNext=&dp;vkGetPhysicalDeviceProperties2(p,&p2);}
 const std::string driverName=dpAvail?dp.driverName:"";const std::string driverInfo=dpAvail?dp.driverInfo:"";const bool adreno810NameMatch=std::string(pr.deviceName).find("Adreno (TM) 810")!=std::string::npos;const bool turnipDriverDetected=driverName.find("Turnip")!=std::string::npos||driverInfo.find("Turnip")!=std::string::npos||driverName.find("freedreno")!=std::string::npos||driverInfo.find("freedreno")!=std::string::npos;o<<"{\"name\":\""<<esc(pr.deviceName)<<"\",\"vendorId\":"<<pr.vendorID<<",\"deviceId\":"<<pr.deviceID<<",\"adreno810NameMatch\":"<<(adreno810NameMatch?"true":"false")<<",\"turnipDriverDetected\":"<<(turnipDriverDetected?"true":"false")<<",\"driverIdentityEvidence\":\""<<(dpAvail?"VK_KHR_driver_properties":"unavailable")<<"\",\"apiVersion\":\""<<ver(pr.apiVersion)<<"\",\"driverVersionRaw\":"<<pr.driverVersion<<",\"driverPropertiesAvailable\":"<<(dpAvail?"true":"false")<<",\"driverName\":\""<<esc(driverName.c_str())<<"\",\"driverInfo\":\""<<esc(driverInfo.c_str())<<"\",\"maxImageDimension2D\":"<<pr.limits.maxImageDimension2D<<",\"maxBoundDescriptorSets\":"<<pr.limits.maxBoundDescriptorSets<<",\"maxPerStageDescriptorSamplers\":"<<pr.limits.maxPerStageDescriptorSamplers<<",\"maxSamplerAllocationCount\":"<<pr.limits.maxSamplerAllocationCount<<",\"maxMemoryAllocationCount\":"<<pr.limits.maxMemoryAllocationCount<<",\"maxPushConstantsSize\":"<<pr.limits.maxPushConstantsSize<<",\"maxUniformBufferRange\":"<<pr.limits.maxUniformBufferRange<<",\"maxStorageBufferRange\":"<<pr.limits.maxStorageBufferRange;
 o<<",\"features\":{\"robustBufferAccess\":"<<(f.robustBufferAccess?"true":"false")<<",\"geometryShader\":"<<(f.geometryShader?"true":"false")<<",\"tessellationShader\":"<<(f.tessellationShader?"true":"false")<<",\"multiDrawIndirect\":"<<(f.multiDrawIndirect?"true":"false")<<",\"samplerAnisotropy\":"<<(f.samplerAnisotropy?"true":"false")<<",\"shaderInt64\":"<<(f.shaderInt64?"true":"false")<<",\"shaderFloat64\":"<<(f.shaderFloat64?"true":"false")<<"},\"memoryTypes\":[";
 for(uint32_t t=0;t<mp.memoryTypeCount;t++){if(t)o<<",";auto fl=mp.memoryTypes[t].propertyFlags;o<<"{\"index\":"<<t<<",\"heapIndex\":"<<mp.memoryTypes[t].heapIndex<<",\"flags\":"<<fl<<",\"deviceLocal\":"<<((fl&VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)?"true":"false")<<",\"hostVisible\":"<<((fl&VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)?"true":"false")<<",\"hostCoherent\":"<<((fl&VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)?"true":"false")<<",\"hostCached\":"<<((fl&VK_MEMORY_PROPERTY_HOST_CACHED_BIT)?"true":"false")<<"}";}
 o<<"],\"memoryHeaps\":[";for(uint32_t h=0;h<mp.memoryHeapCount;h++){if(h)o<<",";o<<"{\"sizeBytes\":"<<mp.memoryHeaps[h].size<<",\"deviceLocal\":"<<((mp.memoryHeaps[h].flags&VK_MEMORY_HEAP_DEVICE_LOCAL_BIT)?"true":"false")<<"}";}
 o<<"],\"allocationProbe\":{\"graphicsQueueFamily\":"<<gf<<",\"deviceCreated\":"<<(dc?"true":"false")<<",\"bufferCreated\":"<<(bc?"true":"false")<<",\"memoryAllocated\":"<<(ma?"true":"false")<<",\"memoryBound\":"<<(mb?"true":"false")<<",\"deviceResult\":"<<dr<<",\"bufferResult\":"<<br<<",\"memoryResult\":"<<mr<<",\"requestedBytes\":4096,\"allocationBytes\":"<<allocSize<<",\"memoryType\":"<<mt<<",\"memoryFlags\":"<<mf<<"},\"queueFamilies\":[";
 for(uint32_t q=0;q<qn;q++){if(q)o<<",";o<<"{\"index\":"<<q<<",\"queueCount\":"<<qv[q].queueCount<<",\"graphics\":"<<((qv[q].queueFlags&VK_QUEUE_GRAPHICS_BIT)?"true":"false")<<",\"compute\":"<<((qv[q].queueFlags&VK_QUEUE_COMPUTE_BIT)?"true":"false")<<",\"transfer\":"<<((qv[q].queueFlags&VK_QUEUE_TRANSFER_BIT)?"true":"false")<<"}";}
 o<<"],\"extensions\":[";if(er==VK_SUCCESS)for(size_t e=0;e<ex.size();e++){if(e)o<<",";o<<"\""<<esc(ex[e].extensionName)<<"\"";}o<<"]}";
 }
 o<<"]}";vkDestroyInstance(inst,nullptr);auto s=o.str();return env->NewStringUTF(s.c_str());
}

// This probe deliberately uses a private libvulkan loader handle. It does not
// replace or mutate Android's process-global/system Vulkan loader. The renderer
// remains on the system loader until a separate, fully dispatched renderer path
// has passed device validation.
extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_queryCustomTurnip(
    JNIEnv* env, jobject, jstring javaDriverDirectory, jstring javaHookDirectory) {
    const char* driverChars = env->GetStringUTFChars(javaDriverDirectory, nullptr);
    const char* hookChars = env->GetStringUTFChars(javaHookDirectory, nullptr);
    if (!driverChars || !hookChars) {
        if (driverChars) env->ReleaseStringUTFChars(javaDriverDirectory, driverChars);
        if (hookChars) env->ReleaseStringUTFChars(javaHookDirectory, hookChars);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"jniArguments\"}");
    }
    std::string driverDirectory(driverChars);
    const std::string hookDirectory(hookChars);
    env->ReleaseStringUTFChars(javaDriverDirectory, driverChars);
    env->ReleaseStringUTFChars(javaHookDirectory, hookChars);
    if (!driverDirectory.empty() && driverDirectory.back() != '/') driverDirectory.push_back('/');

    void* loader = adrenotools_open_libvulkan(
        RTLD_NOW | RTLD_LOCAL, ADRENOTOOLS_DRIVER_CUSTOM, nullptr,
        hookDirectory.c_str(), driverDirectory.c_str(),
        "libvulkan_freedreno.so", nullptr, nullptr);
    if (!loader) {
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"customLoaderOpen\",\"reason\":\"adrenotools_open_libvulkan returned null; check private driver path, hook directory and linker logs\"}");
    }

    auto gipa = reinterpret_cast<PFN_vkGetInstanceProcAddr>(
        dlsym(loader, "vkGetInstanceProcAddr"));
    if (!gipa) {
        dlclose(loader);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"vkGetInstanceProcAddr\",\"reason\":\"symbol missing from private loader\"}");
    }
    auto createInstance = reinterpret_cast<PFN_vkCreateInstance>(
        gipa(VK_NULL_HANDLE, "vkCreateInstance"));
    if (!createInstance) {
        dlclose(loader);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"vkCreateInstance\",\"reason\":\"entrypoint unavailable\"}");
    }

    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts Atmosphere Turnip Probe";
    app.apiVersion = VK_API_VERSION_1_1;
    VkInstanceCreateInfo createInfo{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    createInfo.pApplicationInfo = &app;
    VkInstance instance = VK_NULL_HANDLE;
    VkResult result = createInstance(&createInfo, nullptr, &instance);
    if (result != VK_SUCCESS) {
        dlclose(loader);
        return env->NewStringUTF((std::string("{\"ok\":false,\"stage\":\"vkCreateInstance\",\"vkResult\":") +
            std::to_string(result) + "}").c_str());
    }

    auto destroyInstance = reinterpret_cast<PFN_vkDestroyInstance>(
        gipa(instance, "vkDestroyInstance"));
    auto enumerateDevices = reinterpret_cast<PFN_vkEnumeratePhysicalDevices>(
        gipa(instance, "vkEnumeratePhysicalDevices"));
    auto getProperties = reinterpret_cast<PFN_vkGetPhysicalDeviceProperties>(
        gipa(instance, "vkGetPhysicalDeviceProperties"));
    auto enumerateExtensions = reinterpret_cast<PFN_vkEnumerateDeviceExtensionProperties>(
        gipa(instance, "vkEnumerateDeviceExtensionProperties"));
    auto getProperties2 = reinterpret_cast<PFN_vkGetPhysicalDeviceProperties2>(
        gipa(instance, "vkGetPhysicalDeviceProperties2"));
    if (!destroyInstance || !enumerateDevices || !getProperties) {
        if (destroyInstance) destroyInstance(instance, nullptr);
        dlclose(loader);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"instanceDispatch\",\"reason\":\"required instance entrypoint unavailable\"}");
    }

    uint32_t count = 0;
    result = enumerateDevices(instance, &count, nullptr);
    if (result != VK_SUCCESS || count == 0) {
        destroyInstance(instance, nullptr);
        dlclose(loader);
        return env->NewStringUTF((std::string("{\"ok\":false,\"stage\":\"physicalDeviceEnumeration\",\"vkResult\":") +
            std::to_string(result) + ",\"deviceCount\":" + std::to_string(count) + "}").c_str());
    }
    std::vector<VkPhysicalDevice> devices(count);
    result = enumerateDevices(instance, &count, devices.data());
    if (result != VK_SUCCESS || count == 0) {
        destroyInstance(instance, nullptr);
        dlclose(loader);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"physicalDeviceEnumerationSecondCall\"}");
    }

    VkPhysicalDeviceProperties properties{};
    getProperties(devices[0], &properties);
    std::string driverName;
    std::string driverInfo;
    if (enumerateExtensions && getProperties2) {
        uint32_t extensionCount = 0;
        if (enumerateExtensions(devices[0], nullptr, &extensionCount, nullptr) == VK_SUCCESS) {
            std::vector<VkExtensionProperties> extensions(extensionCount);
            if (extensionCount &&
                enumerateExtensions(devices[0], nullptr, &extensionCount, extensions.data()) == VK_SUCCESS) {
                const bool supportsDriverProperties = std::any_of(
                    extensions.begin(), extensions.end(), [](const VkExtensionProperties& ext) {
                        return std::string(ext.extensionName) == VK_KHR_DRIVER_PROPERTIES_EXTENSION_NAME;
                    });
                if (supportsDriverProperties) {
                    VkPhysicalDeviceDriverProperties driver{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
                    VkPhysicalDeviceProperties2 properties2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2};
                    properties2.pNext = &driver;
                    getProperties2(devices[0], &properties2);
                    driverName = driver.driverName;
                    driverInfo = driver.driverInfo;
                }
            }
        }
    }
    const std::string deviceName = properties.deviceName;
    const bool turnip = driverName.find("Turnip") != std::string::npos ||
        driverInfo.find("Turnip") != std::string::npos ||
        driverName.find("freedreno") != std::string::npos ||
        driverInfo.find("freedreno") != std::string::npos;
    std::ostringstream output;
    output << "{\"ok\":true,\"loader\":\"adrenotools-private-loader\",\"deviceCount\":"
           << count << ",\"deviceName\":\"" << esc(deviceName.c_str())
           << "\",\"driverName\":\"" << esc(driverName.c_str())
           << "\",\"driverInfo\":\"" << esc(driverInfo.c_str())
           << "\",\"turnipIdentified\":" << (turnip ? "true" : "false")
           << ",\"rendererSwitched\":false,\"note\":\"probe only; production renderer remains on Android system Vulkan loader\"}";
    destroyInstance(instance, nullptr);
    dlclose(loader);
    return env->NewStringUTF(output.str().c_str());
}

#include <mutex>
#include "peanuts_rust_core_ffi.h"

extern "C" {
void peanuts_android_shell_set_vulkan_loader(const void* get_instance_proc_addr, uint32_t is_custom);
void peanuts_android_shell_set_session_ownership(uint64_t session_handle);
void peanuts_android_shell_set_audio_muted(uint32_t muted);
void peanuts_android_shell_set_paused(uint32_t paused);
void peanuts_android_shell_request_exit();
size_t peanuts_android_shell_copy_logs(uint8_t* out_ptr, size_t out_cap);
size_t peanuts_android_shell_copy_status(uint8_t* out_ptr, size_t out_cap);
void peanuts_android_shell_update_system_status(
    uint8_t wifi_state, uint8_t wifi_bars, uint8_t bt_state,
    uint8_t battery_pct, uint8_t battery_charging, uint16_t clock_minutes,
    uint8_t prod_keys_loaded, uint8_t title_keys_loaded,
    uint8_t driver_is_turnip, uint8_t gamepad_connected);
void peanuts_android_shell_set_library_tsv(const uint8_t* ptr, size_t len);
uint64_t peanuts_android_shell_poll_ui_action();
}

namespace {
std::mutex g_custom_vulkan_mutex;
void* g_custom_vulkan_loader = nullptr;
PFN_vkGetInstanceProcAddr g_custom_vulkan_gipa = nullptr;
std::string g_custom_driver_dir;
std::string g_custom_driver_lib;

bool is_safe_so_name(const std::string& name) {
    if (name.empty() || name.size() > 128) return false;
    if (name.find('/') != std::string::npos || name.find('\\') != std::string::npos) return false;
    if (name.find("..") != std::string::npos) return false;
    return name.size() > 3 && name.compare(name.size() - 3, 3, ".so") == 0;
}
}  // namespace

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_activateCustomTurnipForShell(
    JNIEnv* env, jobject, jstring javaDriverDirectory, jstring javaHookDirectory,
    jstring javaLibraryName) {
    const char* driverChars = env->GetStringUTFChars(javaDriverDirectory, nullptr);
    const char* hookChars = env->GetStringUTFChars(javaHookDirectory, nullptr);
    const char* libChars = env->GetStringUTFChars(javaLibraryName, nullptr);
    if (!driverChars || !hookChars || !libChars) {
        if (driverChars) env->ReleaseStringUTFChars(javaDriverDirectory, driverChars);
        if (hookChars) env->ReleaseStringUTFChars(javaHookDirectory, hookChars);
        if (libChars) env->ReleaseStringUTFChars(javaLibraryName, libChars);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"jniArguments\"}");
    }
    std::string driverDirectory(driverChars);
    const std::string hookDirectory(hookChars);
    const std::string libraryName(libChars);
    env->ReleaseStringUTFChars(javaDriverDirectory, driverChars);
    env->ReleaseStringUTFChars(javaHookDirectory, hookChars);
    env->ReleaseStringUTFChars(javaLibraryName, libChars);
    if (!driverDirectory.empty() && driverDirectory.back() != '/') driverDirectory.push_back('/');
    if (driverDirectory.empty() || hookDirectory.empty() || !is_safe_so_name(libraryName)) {
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"invalidDriverArgs\"}");
    }

    std::lock_guard<std::mutex> lock(g_custom_vulkan_mutex);
    if (g_custom_vulkan_loader && g_custom_vulkan_gipa &&
        g_custom_driver_dir == driverDirectory && g_custom_driver_lib == libraryName) {
        peanuts_android_shell_set_vulkan_loader(reinterpret_cast<const void*>(g_custom_vulkan_gipa), 1);
        return env->NewStringUTF("{\"ok\":true,\"loader\":\"adrenotools-custom-turnip\",\"reused\":true,\"activeForRustShell\":true}");
    }
    if (peanuts_title_session_active_handle() != 0) {
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"sessionActive\",\"reason\":\"Stop active title session before switching Vulkan driver\"}");
    }

    dlerror(); // clear stale linker error
    void* loader = adrenotools_open_libvulkan(
        RTLD_NOW | RTLD_LOCAL, ADRENOTOOLS_DRIVER_CUSTOM, nullptr,
        hookDirectory.c_str(), driverDirectory.c_str(),
        libraryName.c_str(), nullptr, nullptr);
    if (!loader) {
        const char* dlErr = dlerror();
        std::string json = "{\"ok\":false,\"stage\":\"customLoaderOpen\",\"reason\":\"adrenotools_open_libvulkan returned null";
        if (dlErr && dlErr[0] != '\0') {
            json += ": ";
            json += esc(dlErr);
        }
        json += "\"}";
        return env->NewStringUTF(json.c_str());
    }
    auto gipa = reinterpret_cast<PFN_vkGetInstanceProcAddr>(
        dlsym(loader, "vkGetInstanceProcAddr"));
    if (!gipa) {
        const char* dlErr = dlerror();
        dlclose(loader);
        std::string json = "{\"ok\":false,\"stage\":\"vkGetInstanceProcAddr\",\"reason\":\"";
        json += esc(dlErr ? dlErr : "symbol vkGetInstanceProcAddr missing");
        json += "\"}";
        return env->NewStringUTF(json.c_str());
    }
    auto createInstance = reinterpret_cast<PFN_vkCreateInstance>(
        gipa(VK_NULL_HANDLE, "vkCreateInstance"));
    if (!createInstance) {
        dlclose(loader);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"vkCreateInstance\",\"reason\":\"vkCreateInstance proc missing\"}");
    }
    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.pApplicationName = "Peanuts Atmosphere Turnip Shell";
    app.apiVersion = VK_API_VERSION_1_1;
    const char* requiredSurfaceExts[] = {
        "VK_KHR_surface",
        "VK_KHR_android_surface",
    };
    VkInstanceCreateInfo createInfo{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    createInfo.pApplicationInfo = &app;
    createInfo.enabledExtensionCount = 2;
    createInfo.ppEnabledExtensionNames = requiredSurfaceExts;
    VkInstance instance = VK_NULL_HANDLE;
    VkResult result = createInstance(&createInfo, nullptr, &instance);
    if (result != VK_SUCCESS) {
        dlclose(loader);
        return env->NewStringUTF((std::string("{\"ok\":false,\"stage\":\"vkCreateInstance\",\"vkResult\":") +
            std::to_string(result) + ",\"reason\":\"Custom driver failed VkInstance creation with VK_KHR_surface + VK_KHR_android_surface\"}").c_str());
    }
    auto destroyInstance = reinterpret_cast<PFN_vkDestroyInstance>(
        gipa(instance, "vkDestroyInstance"));
    auto enumerateDevices = reinterpret_cast<PFN_vkEnumeratePhysicalDevices>(
        gipa(instance, "vkEnumeratePhysicalDevices"));
    auto getProperties = reinterpret_cast<PFN_vkGetPhysicalDeviceProperties>(
        gipa(instance, "vkGetPhysicalDeviceProperties"));
    auto enumerateExtensions = reinterpret_cast<PFN_vkEnumerateDeviceExtensionProperties>(
        gipa(instance, "vkEnumerateDeviceExtensionProperties"));
    auto getProperties2 = reinterpret_cast<PFN_vkGetPhysicalDeviceProperties2>(
        gipa(instance, "vkGetPhysicalDeviceProperties2"));
    if (!destroyInstance || !enumerateDevices || !getProperties) {
        if (destroyInstance) destroyInstance(instance, nullptr);
        dlclose(loader);
        return env->NewStringUTF("{\"ok\":false,\"stage\":\"instanceDispatch\",\"reason\":\"Required Vulkan instance entrypoints missing\"}");
    }
    uint32_t count = 0;
    result = enumerateDevices(instance, &count, nullptr);
    if (result != VK_SUCCESS || count == 0) {
        destroyInstance(instance, nullptr);
        dlclose(loader);
        return env->NewStringUTF((std::string("{\"ok\":false,\"stage\":\"physicalDeviceEnumeration\",\"vkResult\":") +
            std::to_string(result) + ",\"count\":" + std::to_string(count) + "}").c_str());
    }
    std::vector<VkPhysicalDevice> devices(count);
    result = enumerateDevices(instance, &count, devices.data());
    if (result != VK_SUCCESS || count == 0) {
        destroyInstance(instance, nullptr);
        dlclose(loader);
        return env->NewStringUTF((std::string("{\"ok\":false,\"stage\":\"physicalDeviceEnumerationSecondCall\",\"vkResult\":") +
            std::to_string(result) + ",\"count\":" + std::to_string(count) + "}").c_str());
    }
    VkPhysicalDeviceProperties properties{};
    getProperties(devices[0], &properties);
    std::string driverName;
    std::string driverInfo;
    if (enumerateExtensions && getProperties2) {
        uint32_t extensionCount = 0;
        if (enumerateExtensions(devices[0], nullptr, &extensionCount, nullptr) == VK_SUCCESS) {
            std::vector<VkExtensionProperties> extensions(extensionCount);
            if (extensionCount &&
                enumerateExtensions(devices[0], nullptr, &extensionCount, extensions.data()) == VK_SUCCESS) {
                if (has(extensions, VK_KHR_DRIVER_PROPERTIES_EXTENSION_NAME)) {
                    VkPhysicalDeviceDriverProperties driver{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
                    VkPhysicalDeviceProperties2 properties2{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2};
                    properties2.pNext = &driver;
                    getProperties2(devices[0], &properties2);
                    driverName = driver.driverName;
                    driverInfo = driver.driverInfo;
                }
            }
        }
    }
    destroyInstance(instance, nullptr);

    // Keep the custom loader handle resident for the lifetime of the process so
    // VulkanAndroidDevice instances never observe a dlclose()d proc table.
    g_custom_vulkan_loader = loader;
    g_custom_vulkan_gipa = gipa;
    g_custom_driver_dir = driverDirectory;
    g_custom_driver_lib = libraryName;
    peanuts_android_shell_set_vulkan_loader(reinterpret_cast<const void*>(gipa), 1);

    const bool turnip = driverName.find("Turnip") != std::string::npos ||
        driverName.find("turnip") != std::string::npos ||
        driverInfo.find("Turnip") != std::string::npos ||
        driverInfo.find("turnip") != std::string::npos ||
        driverName.find("freedreno") != std::string::npos ||
        driverInfo.find("freedreno") != std::string::npos;
    std::ostringstream output;
    output << "{\"ok\":true,\"loader\":\"adrenotools-custom-turnip\",\"deviceName\":\""
           << esc(properties.deviceName) << "\",\"driverName\":\"" << esc(driverName.c_str())
           << "\",\"driverInfo\":\"" << esc(driverInfo.c_str())
           << "\",\"libraryName\":\"" << esc(libraryName.c_str())
           << "\",\"turnipIdentified\":" << (turnip ? "true" : "false")
           << ",\"activeForRustShell\":true}";
    return env->NewStringUTF(output.str().c_str());
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_clearCustomTurnipForShell(
    JNIEnv*, jobject) {
    std::lock_guard<std::mutex> lock(g_custom_vulkan_mutex);
    peanuts_android_shell_set_vulkan_loader(nullptr, 0);
    // Clear cached identity so re-importing a different Turnip .so with the
    // same filename forces a fresh load instead of reusing the stale handle.
    g_custom_driver_dir.clear();
    g_custom_driver_lib.clear();
    g_custom_vulkan_gipa = nullptr;
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_handOffTitleSessionToRustShell(
    JNIEnv*, jobject, jlong sessionHandle) {
    peanuts_android_shell_set_session_ownership(
        sessionHandle > 0 ? static_cast<uint64_t>(sessionHandle) : 0ULL);
}

extern "C" JNIEXPORT jlong JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_activeTitleSessionHandle(
    JNIEnv*, jobject) {
    return static_cast<jlong>(peanuts_title_session_active_handle());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_getRustShellLogs(
    JNIEnv* env, jobject) {
    std::vector<uint8_t> buf(65536, 0);
    const size_t n = peanuts_android_shell_copy_logs(buf.data(), buf.size() - 1);
    std::string out(reinterpret_cast<const char*>(buf.data()), n);
    return env->NewStringUTF(out.c_str());
}

extern "C" JNIEXPORT jstring JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_getRustShellStatus(
    JNIEnv* env, jobject) {
    std::vector<uint8_t> buf(8192, 0);
    const size_t n = peanuts_android_shell_copy_status(buf.data(), buf.size() - 1);
    std::string out(reinterpret_cast<const char*>(buf.data()), n);
    if (out.empty()) out = "{}";
    return env->NewStringUTF(out.c_str());
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_setRustShellAudioMuted(
    JNIEnv*, jobject, jboolean muted) {
    peanuts_android_shell_set_audio_muted(muted == JNI_TRUE ? 1u : 0u);
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_setRustShellPaused(
    JNIEnv*, jobject, jboolean paused) {
    peanuts_android_shell_set_paused(paused == JNI_TRUE ? 1u : 0u);
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_requestRustShellExit(
    JNIEnv*, jobject) {
    peanuts_android_shell_request_exit();
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_updateRustShellSystemStatus(
    JNIEnv*, jobject, jint wifiState, jint wifiBars, jint btState,
    jint batteryPct, jboolean batteryCharging, jint clockMinutes,
    jboolean prodKeysLoaded, jboolean titleKeysLoaded,
    jboolean driverIsTurnip, jboolean gamepadConnected) {
    peanuts_android_shell_update_system_status(
        static_cast<uint8_t>(wifiState < 0 ? 0 : wifiState),
        static_cast<uint8_t>(wifiBars < 0 ? 0 : wifiBars),
        static_cast<uint8_t>(btState < 0 ? 0 : btState),
        static_cast<uint8_t>(batteryPct < 0 ? 0 : batteryPct),
        batteryCharging == JNI_TRUE ? 1u : 0u,
        static_cast<uint16_t>(clockMinutes < 0 ? 0 : clockMinutes),
        prodKeysLoaded == JNI_TRUE ? 1u : 0u,
        titleKeysLoaded == JNI_TRUE ? 1u : 0u,
        driverIsTurnip == JNI_TRUE ? 1u : 0u,
        gamepadConnected == JNI_TRUE ? 1u : 0u);
}

extern "C" JNIEXPORT void JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_setRustShellLibraryTsv(
    JNIEnv* env, jobject, jstring tsv) {
    if (tsv == nullptr) {
        peanuts_android_shell_set_library_tsv(nullptr, 0);
        return;
    }
    const char* chars = env->GetStringUTFChars(tsv, nullptr);
    if (chars == nullptr) {
        return;
    }
    peanuts_android_shell_set_library_tsv(
        reinterpret_cast<const uint8_t*>(chars), std::strlen(chars));
    env->ReleaseStringUTFChars(tsv, chars);
}

extern "C" JNIEXPORT jlong JNICALL
Java_org_peanuts_atmosphere_graphics_NativeVulkanProbe_pollRustShellUiAction(
    JNIEnv*, jobject) {
    return static_cast<jlong>(peanuts_android_shell_poll_ui_action());
}
