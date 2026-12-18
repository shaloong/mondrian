// SPDX-License-Identifier: BSD-3-Clause
#pragma once
// Vulkan allocation, release and readback shared by the hardware fixtures.
#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#define VK_USE_PLATFORM_WIN32_KHR
#include <windows.h>
#else
#include <unistd.h>
#endif
#include <vulkan/vulkan.h>

#include "render.h"
#include "ofxPixels.h"

#include <array>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <stdexcept>
#include <vector>

namespace MondrianVulkanTest {
inline void require(bool result, const char* message) {
  if (!result) { throw std::runtime_error(message); }
}
inline void check(VkResult status, const char* message) {
  if (status != VK_SUCCESS) {
    std::fprintf(stderr, "Vulkan status %d: %s\n", int(status), message);
    throw std::runtime_error(message);
  }
}

#ifdef _WIN32
constexpr auto memoryKind = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_WIN32_BIT;
constexpr auto semaphoreKind = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_WIN32_BIT;
constexpr const char* extensions[]{VK_KHR_EXTERNAL_MEMORY_WIN32_EXTENSION_NAME,
                                   VK_KHR_EXTERNAL_SEMAPHORE_WIN32_EXTENSION_NAME};
constexpr auto openclKind = MONDRIAN_OPENFX_OPENCL_IMPORT_OPAQUE_WIN32;
constexpr auto glOpenclKind = MONDRIAN_OPENFX_OPENCL_IMPORT_GL_OPAQUE_WIN32;
#else
constexpr auto memoryKind = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
constexpr auto semaphoreKind = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT;
constexpr const char* extensions[]{VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME,
                                   VK_KHR_EXTERNAL_SEMAPHORE_FD_EXTENSION_NAME};
constexpr auto openclKind = MONDRIAN_OPENFX_OPENCL_IMPORT_OPAQUE_FD;
constexpr auto glOpenclKind = MONDRIAN_OPENFX_OPENCL_IMPORT_GL_OPAQUE_FD;
#endif

struct Buffer { VkBuffer value = VK_NULL_HANDLE; VkDeviceMemory memory = VK_NULL_HANDLE; };

struct Target {
  VkInstance instance = VK_NULL_HANDLE;
  VkPhysicalDevice adapter = VK_NULL_HANDLE;
  VkDevice device = VK_NULL_HANDLE;
  VkQueue queue = VK_NULL_HANDLE;
  VkCommandPool pool = VK_NULL_HANDLE;
  VkCommandBuffer command = VK_NULL_HANDLE;
  VkSemaphore semaphore = VK_NULL_HANDLE;
  VkFence fence = VK_NULL_HANDLE;
  Buffer gpu, readback;
  MondrianOpenFxOpenClOutput loan{};
  bool ownMemory = false, ownSemaphore = false, rejectIdentity = false;
  uint32_t expectedRoute = openclKind;
  size_t bytes = 0;
  size_t reusable = 0;
  unsigned acquired = 0;

  ~Target() {
    const auto closeHandle = [](uintptr_t handle) {
#ifdef _WIN32
      CloseHandle(reinterpret_cast<HANDLE>(handle));
#else
      close(static_cast<int>(handle));
#endif
    };
    if (ownSemaphore) { closeHandle(loan.semaphore); }
    if (ownMemory) { closeHandle(loan.memory); }
    if (device) {
      vkDestroyFence(device, fence, nullptr);
      vkDestroySemaphore(device, semaphore, nullptr);
      vkDestroyCommandPool(device, pool, nullptr);
      vkDestroyBuffer(device, readback.value, nullptr);
      vkFreeMemory(device, readback.memory, nullptr);
      vkDestroyBuffer(device, gpu.value, nullptr);
      vkFreeMemory(device, gpu.memory, nullptr);
      vkDestroyDevice(device, nullptr);
    }
    if (instance) { vkDestroyInstance(instance, nullptr); }
  }

  void makeBuffer(Buffer& buffer, VkBufferUsageFlags usage, VkMemoryPropertyFlags flags, bool shared) {
    VkExternalMemoryBufferCreateInfo properties{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO};
    properties.handleTypes = memoryKind;
    VkBufferCreateInfo spec{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
    spec.pNext = shared ? &properties : nullptr;
    spec.size = bytes; spec.usage = usage; spec.sharingMode = VK_SHARING_MODE_EXCLUSIVE;
    check(vkCreateBuffer(device, &spec, nullptr, &buffer.value), "create test Vulkan buffer");
    VkMemoryRequirements requirements{};
    vkGetBufferMemoryRequirements(device, buffer.value, &requirements);
    VkPhysicalDeviceMemoryProperties memory{};
    vkGetPhysicalDeviceMemoryProperties(adapter, &memory);
    uint32_t type = 0;
    while (type < memory.memoryTypeCount &&
           (!(requirements.memoryTypeBits & (1u << type)) ||
            (memory.memoryTypes[type].propertyFlags & flags) != flags)) { ++type; }
    require(type < memory.memoryTypeCount, "compatible Vulkan test memory");
    VkMemoryDedicatedAllocateInfo dedicated{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO};
    dedicated.buffer = buffer.value;
    VkExportMemoryAllocateInfo exportInfo{VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO};
    exportInfo.pNext = &dedicated; exportInfo.handleTypes = memoryKind;
    VkMemoryAllocateInfo allocation{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
    allocation.pNext = shared ? &exportInfo : nullptr;
    allocation.allocationSize = requirements.size; allocation.memoryTypeIndex = type;
    check(vkAllocateMemory(device, &allocation, nullptr, &buffer.memory), "allocate test Vulkan buffer");
    check(vkBindBufferMemory(device, buffer.value, buffer.memory, 0), "bind test Vulkan buffer");
    if (shared) {
      loan.allocation_bytes = static_cast<size_t>(requirements.size);
      loan.dedicated = 1;
    }
  }

  void exportHandles() {
#ifdef _WIN32
    VkMemoryGetWin32HandleInfoKHR mem{VK_STRUCTURE_TYPE_MEMORY_GET_WIN32_HANDLE_INFO_KHR};
    VkSemaphoreGetWin32HandleInfoKHR sem{VK_STRUCTURE_TYPE_SEMAPHORE_GET_WIN32_HANDLE_INFO_KHR};
    auto memoryExport = reinterpret_cast<PFN_vkGetMemoryWin32HandleKHR>(vkGetDeviceProcAddr(device, "vkGetMemoryWin32HandleKHR"));
    auto semaphoreExport = reinterpret_cast<PFN_vkGetSemaphoreWin32HandleKHR>(vkGetDeviceProcAddr(device, "vkGetSemaphoreWin32HandleKHR"));
    HANDLE memory = nullptr, sync = nullptr;
#else
    VkMemoryGetFdInfoKHR mem{VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR};
    VkSemaphoreGetFdInfoKHR sem{VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR};
    auto memoryExport = reinterpret_cast<PFN_vkGetMemoryFdKHR>(vkGetDeviceProcAddr(device, "vkGetMemoryFdKHR"));
    auto semaphoreExport = reinterpret_cast<PFN_vkGetSemaphoreFdKHR>(vkGetDeviceProcAddr(device, "vkGetSemaphoreFdKHR"));
    int memory = -1, sync = -1;
#endif
    require(memoryExport && semaphoreExport, "locate Vulkan export functions");
    mem.memory = gpu.memory; mem.handleType = memoryKind;
    sem.semaphore = semaphore; sem.handleType = semaphoreKind;
    check(memoryExport(device, &mem, &memory), "export Vulkan test memory");
#ifdef _WIN32
    loan.memory = reinterpret_cast<uintptr_t>(memory);
#else
    loan.memory = static_cast<uintptr_t>(memory);
#endif
    ownMemory = true;
    check(semaphoreExport(device, &sem, &sync), "export Vulkan test semaphore");
#ifdef _WIN32
    loan.semaphore = reinterpret_cast<uintptr_t>(sync);
#else
    loan.semaphore = static_cast<uintptr_t>(sync);
#endif
    ownSemaphore = true;
  }

  void submit(uint32_t family, bool release) {
    check(vkResetCommandPool(device, pool, 0), "reset test Vulkan command pool");
    check(vkResetFences(device, 1, &fence), "reset test Vulkan fence");
    VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    check(vkBeginCommandBuffer(command, &begin), "begin test Vulkan command");
    VkBufferMemoryBarrier barrier{VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER};
    barrier.buffer = gpu.value; barrier.size = VK_WHOLE_SIZE;
    barrier.srcQueueFamilyIndex = release ? family : VK_QUEUE_FAMILY_EXTERNAL;
    barrier.dstQueueFamilyIndex = release ? VK_QUEUE_FAMILY_EXTERNAL : family;
    barrier.dstAccessMask = release ? 0 : VK_ACCESS_TRANSFER_READ_BIT;
    vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
        release ? VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT : VK_PIPELINE_STAGE_TRANSFER_BIT,
        0, 0, nullptr, 1, &barrier, 0, nullptr);
    if (!release) {
      VkBufferCopy copy{0, 0, bytes};
      vkCmdCopyBuffer(command, gpu.value, readback.value, 1, &copy);
    }
    check(vkEndCommandBuffer(command), "end test Vulkan command");
    VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
    VkPipelineStageFlags waitStage = VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT;
    submit.commandBufferCount = 1; submit.pCommandBuffers = &command;
    if (release) {
      submit.signalSemaphoreCount = 1; submit.pSignalSemaphores = &semaphore;
    } else {
      submit.waitSemaphoreCount = 1; submit.pWaitSemaphores = &semaphore; submit.pWaitDstStageMask = &waitStage;
    }
    check(vkQueueSubmit(queue, 1, &submit, fence), "submit test Vulkan command");
    // A timed-out GPU cannot be destroyed safely inside this qualification process.
    if (vkWaitForFences(device, 1, &fence, VK_TRUE, 8'000'000'000) != VK_SUCCESS) {
      std::fprintf(stderr, "test Vulkan ownership operation did not retire\n");
      std::abort();
    }
  }

  uint32_t family = 0;
  void prepare(size_t packedBytes, const unsigned char* deviceUuid, const unsigned char* driverUuid = nullptr) {
    require(packedBytes != 0,"nonempty Vulkan test buffer");
    bytes = packedBytes;
    VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
    app.apiVersion = VK_API_VERSION_1_1;
    VkInstanceCreateInfo instanceInfo{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    instanceInfo.pApplicationInfo = &app;
    check(vkCreateInstance(&instanceInfo, nullptr, &instance), "create Vulkan test instance");
    uint32_t count = 0;
    check(vkEnumeratePhysicalDevices(instance, &count, nullptr), "count Vulkan devices");
    std::vector<VkPhysicalDevice> devices(count);
    check(vkEnumeratePhysicalDevices(instance, &count, devices.data()), "find Vulkan devices");
    for (auto selected : devices) {
      VkPhysicalDeviceIDProperties identity{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES};
      VkPhysicalDeviceProperties2 props{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2};
      props.pNext = &identity;
      vkGetPhysicalDeviceProperties2(selected, &props);
      if (std::memcmp(identity.deviceUUID, deviceUuid, VK_UUID_SIZE) == 0 &&
          (!driverUuid || std::memcmp(identity.driverUUID, driverUuid, VK_UUID_SIZE) == 0)) {
        adapter = selected;
        break;
      }
    }
    require(adapter != VK_NULL_HANDLE, "match Vulkan adapter to the external identity");
    vkGetPhysicalDeviceQueueFamilyProperties(adapter, &count, nullptr);
    std::vector<VkQueueFamilyProperties> families(count);
    vkGetPhysicalDeviceQueueFamilyProperties(adapter, &count, families.data());
    while (family < count && !(families[family].queueFlags & VK_QUEUE_COMPUTE_BIT)) { ++family; }
    require(family < count, "find Vulkan compute queue on matching adapter");
    const float priority = 1;
    VkDeviceQueueCreateInfo queueInfo{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
    queueInfo.queueFamilyIndex = family; queueInfo.queueCount = 1; queueInfo.pQueuePriorities = &priority;
    VkDeviceCreateInfo deviceInfo{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
    deviceInfo.queueCreateInfoCount = 1; deviceInfo.pQueueCreateInfos = &queueInfo;
    deviceInfo.enabledExtensionCount = 2; deviceInfo.ppEnabledExtensionNames = extensions;
    check(vkCreateDevice(adapter, &deviceInfo, nullptr, &device), "open matching Vulkan adapter");
    vkGetDeviceQueue(device, family, 0, &queue);
    makeBuffer(gpu, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
               VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, true);
    makeBuffer(readback, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
               VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT, false);
    VkCommandPoolCreateInfo poolInfo{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    poolInfo.queueFamilyIndex = family;
    check(vkCreateCommandPool(device, &poolInfo, nullptr, &pool), "create test Vulkan command pool");
    VkCommandBufferAllocateInfo commandInfo{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    commandInfo.commandPool = pool; commandInfo.commandBufferCount = 1;
    check(vkAllocateCommandBuffers(device, &commandInfo, &command), "allocate test Vulkan command");
    VkExportSemaphoreCreateInfo exportInfo{VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO};
    exportInfo.handleTypes = semaphoreKind;
    VkSemaphoreCreateInfo semaphoreInfo{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
    semaphoreInfo.pNext = &exportInfo;
    check(vkCreateSemaphore(device, &semaphoreInfo, nullptr, &semaphore), "allocate shareable Vulkan semaphore");
    VkFenceCreateInfo fenceInfo{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    check(vkCreateFence(device, &fenceInfo, nullptr, &fence), "allocate test Vulkan fence");
    exportHandles();
    submit(family, true);
  }

  static int acquire(const void* raw, const MondrianOpenFxOutputImageSpec* spec, void** data,
                     size_t reusable, size_t* capacity) noexcept {
    auto& target = *const_cast<Target*>(static_cast<const Target*>(raw));
    try {
      ++target.acquired;
      target.reusable = reusable;
      require(spec->opencl_buffer_interop.import_handle == target.expectedRoute,
              "native renderer offered the requested OpenCL import route");
      target.loan.identity = spec->opencl_buffer_interop;
      target.prepare(spec->bytes, target.loan.identity.device_uuid,
                     target.expectedRoute == glOpenclKind ? target.loan.identity.driver_uuid : nullptr);
      if (target.rejectIdentity) target.loan.identity.driver_uuid[0] ^= 0x80;
      *data = nullptr; *capacity = 0;
      return 1;
    } catch (const std::exception& e) {
      std::fprintf(stderr, "%s\n", e.what());
      return -1;
    }
  }

  static const MondrianOpenFxOpenClOutput* output(const void* raw) {
    return &static_cast<const Target*>(raw)->loan;
  }
};

}
