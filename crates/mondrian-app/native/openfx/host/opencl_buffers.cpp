#include "opencl_buffers.h"
#include "device_frame_layout.h"
#include "external_output_handle.h"
#include "opencl_gl_bridge.h"
#include "opencl_dx12_bridge.h"
#include "render.h"

#define CL_TARGET_OPENCL_VERSION 120
#include <CL/cl.h>

#include <algorithm>
#include <array>
#include <cstring>
#include <limits>
#include <utility>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#else
#include <dlfcn.h>
#ifdef __linux__
#include <fcntl.h>
#include <unistd.h>
#endif
#endif

namespace MondrianOpenFx {
  namespace {
    class OpenClLibrary {
#ifdef _WIN32
      HMODULE library = LoadLibraryExW(L"OpenCL.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
#elif defined(__APPLE__)
      void* library = dlopen("/System/Library/Frameworks/OpenCL.framework/OpenCL",
                             RTLD_NOW | RTLD_LOCAL);
#else
      void* library = dlopen("libOpenCL.so.1", RTLD_NOW | RTLD_LOCAL);
#endif
    public:
      OpenClLibrary() = default;
      OpenClLibrary(const OpenClLibrary&) = delete;
      ~OpenClLibrary() {
        if (!library) { return; }
#ifdef _WIN32
        FreeLibrary(library);
#else
        dlclose(library);
#endif
      }

      template<class Function>
      Function load(const char* name) const noexcept {
        if (!library) { return nullptr; }
#ifdef _WIN32
        return reinterpret_cast<Function>(GetProcAddress(library, name));
#else
        return reinterpret_cast<Function>(dlsym(library, name));
#endif
      }
    };
    // OpenCL 3.0 core and KHR extension signatures, resolved against the
    // chosen ICD. The ordinary queue continues to require only OpenCL 1.2.
    using ClSemaphore = struct _cl_semaphore_khr*;
    struct ExternalOpenClApi {
      using CreateBuffer = cl_mem (CL_API_CALL *)(cl_context, const cl_properties*,
          cl_mem_flags, size_t, void*, cl_int*);
      using CreateSemaphore = ClSemaphore (CL_API_CALL *)(cl_context, const cl_properties*, cl_int*);
      using SemaphoreCommand = cl_int (CL_API_CALL *)(cl_command_queue, cl_uint,
          const ClSemaphore*, const cl_ulong*, cl_uint, const cl_event*, cl_event*);
      using MemoryCommand = cl_int (CL_API_CALL *)(cl_command_queue, cl_uint,
          const cl_mem*, cl_uint, const cl_event*, cl_event*);
      using ReleaseSemaphore = cl_int (CL_API_CALL *)(ClSemaphore);

      CreateBuffer createBuffer = nullptr;
      CreateSemaphore createSemaphore = nullptr;
      SemaphoreCommand waitSemaphore = nullptr;
      SemaphoreCommand signalSemaphore = nullptr;
      MemoryCommand acquire = nullptr;
      MemoryCommand release = nullptr;
      ReleaseSemaphore releaseSemaphore = nullptr;

      bool bind(const OpenClLibrary& library, cl_platform_id platform) noexcept {
        const auto resolve = library.load<decltype(&clGetExtensionFunctionAddressForPlatform)>(
            "clGetExtensionFunctionAddressForPlatform");
        if (!resolve) { return false; }
        createBuffer = library.load<CreateBuffer>("clCreateBufferWithProperties");
        createSemaphore = reinterpret_cast<CreateSemaphore>(
            resolve(platform, "clCreateSemaphoreWithPropertiesKHR"));
        waitSemaphore = reinterpret_cast<SemaphoreCommand>(
            resolve(platform, "clEnqueueWaitSemaphoresKHR"));
        signalSemaphore = reinterpret_cast<SemaphoreCommand>(
            resolve(platform, "clEnqueueSignalSemaphoresKHR"));
        acquire = reinterpret_cast<MemoryCommand>(
            resolve(platform, "clEnqueueAcquireExternalMemObjectsKHR"));
        release = reinterpret_cast<MemoryCommand>(
            resolve(platform, "clEnqueueReleaseExternalMemObjectsKHR"));
        releaseSemaphore = reinterpret_cast<ReleaseSemaphore>(
            resolve(platform, "clReleaseSemaphoreKHR"));
        return createBuffer && createSemaphore && waitSemaphore && signalSemaphore &&
            acquire && release && releaseSemaphore;
      }
    };

    struct Event {
      decltype(&clReleaseEvent) drop;
      cl_event value = nullptr;
      explicit Event(decltype(drop) release) : drop(release) {}
      Event(const Event&) = delete;
      ~Event() { if (value) { drop(value); } }
      bool complete(decltype(&clWaitForEvents) wait) const noexcept {
        return value && wait(1, &value) == CL_SUCCESS;
      }
    };

    constexpr cl_properties kSemaphoreType = 0x203D; // CL_SEMAPHORE_TYPE_KHR
    constexpr cl_properties kBinarySemaphore = 1;
#ifdef _WIN32
    constexpr cl_uint kOpaqueMemory = 0x2061; // CL_EXTERNAL_MEMORY_HANDLE_OPAQUE_WIN32_KHR
    constexpr cl_uint kOpaqueSemaphore = 0x2056; // CL_SEMAPHORE_HANDLE_OPAQUE_WIN32_KHR
#else
    constexpr cl_uint kOpaqueMemory = 0x2060; // CL_EXTERNAL_MEMORY_HANDLE_OPAQUE_FD_KHR
    constexpr cl_uint kOpaqueSemaphore = 0x2055; // CL_SEMAPHORE_HANDLE_OPAQUE_FD_KHR
#endif

#if defined(_WIN32) || defined(__linux__)
    // Khronos cl_khr_device_uuid, cl_khr_external_memory and
    // cl_khr_external_semaphore. The loader still uses the OpenCL 1.2 headers.
    constexpr cl_device_info kDeviceUuid = 0x106A;
    constexpr cl_device_info kDriverUuid = 0x106B;
    constexpr cl_device_info kMemoryImportHandles = 0x204F;
    constexpr cl_device_info kSemaphoreImportHandles = 0x204D;

    bool listsHandle(decltype(&clGetDeviceInfo) info, cl_device_id device,
                     cl_device_info property, cl_uint handle) noexcept {
      std::array<cl_uint, 32> values{};
      size_t bytes = 0;
      if (info(device, property, sizeof(values), values.data(), &bytes) != CL_SUCCESS ||
          bytes > sizeof(values) || bytes % sizeof(cl_uint) != 0) return false;
      const auto end = values.begin() + bytes / sizeof(cl_uint);
      return std::find(values.begin(), end, handle) != end;
    }
#endif

    MondrianOpenFxOpenClBufferInterop queryBufferInterop(
        decltype(&clGetDeviceInfo) info, cl_device_id device) noexcept {
#if defined(_WIN32) || defined(__linux__)
#ifdef _WIN32
      constexpr auto handle = MONDRIAN_OPENFX_OPENCL_IMPORT_OPAQUE_WIN32;
#else
      constexpr auto handle = MONDRIAN_OPENFX_OPENCL_IMPORT_OPAQUE_FD;
#endif
      if (!info || !listsHandle(info, device, kMemoryImportHandles, kOpaqueMemory) ||
          !listsHandle(info, device, kSemaphoreImportHandles, kOpaqueSemaphore)) return {};
      MondrianOpenFxOpenClBufferInterop result{};
      const auto readUuid = [&](cl_device_info property, uint8_t (&uuid)[16]) {
        size_t bytes = 0;
        return info(device, property, sizeof(uuid), uuid, &bytes) == CL_SUCCESS &&
            bytes == sizeof(uuid) &&
            std::any_of(uuid, uuid + sizeof(uuid), [](uint8_t byte) { return byte != 0; });
      };
      if (!readUuid(kDeviceUuid, result.device_uuid) ||
          !readUuid(kDriverUuid, result.driver_uuid)) return {};
      result.import_handle = handle;
      return result;
#else
      (void)info;
      (void)device;
      return {};
#endif
    }
  }

  struct OpenClQueue::Storage {
    OpenClLibrary library;
    decltype(&clGetPlatformIDs) platforms = library.load<decltype(platforms)>("clGetPlatformIDs");
    decltype(&clGetDeviceIDs) devices = library.load<decltype(devices)>("clGetDeviceIDs");
    decltype(&clGetDeviceInfo) deviceInfo = library.load<decltype(deviceInfo)>("clGetDeviceInfo");
    cl_ulong maxBufferBytes = 0;
    MondrianOpenFxOpenClBufferInterop bufferInterop{};
    ExternalOpenClApi external;
#ifdef _WIN32
    decltype(&clEnqueueCopyBufferToImage) copyToImage =
        library.load<decltype(copyToImage)>("clEnqueueCopyBufferToImage");
    std::unique_ptr<OpenClDx12Bridge> dx12Bridge;
#endif
#if defined(_WIN32) || defined(__linux__)
    using GlDeviceQuery = cl_int (CL_API_CALL *)(const cl_context_properties*, cl_uint, size_t, void*, size_t*);
    using FromGlBuffer = cl_mem (CL_API_CALL *)(cl_context, cl_mem_flags, cl_uint, cl_int*);
    FromGlBuffer fromGlBuffer = library.load<FromGlBuffer>("clCreateFromGLBuffer");
    ExternalOpenClApi::MemoryCommand acquireGl =
        library.load<ExternalOpenClApi::MemoryCommand>("clEnqueueAcquireGLObjects");
    ExternalOpenClApi::MemoryCommand releaseGl =
        library.load<ExternalOpenClApi::MemoryCommand>("clEnqueueReleaseGLObjects");
    std::unique_ptr<OpenClGlBridge> glBridge;
#endif
    decltype(&clCreateContext) createContext = library.load<decltype(createContext)>("clCreateContext");
    decltype(&clReleaseContext) releaseContext = library.load<decltype(releaseContext)>("clReleaseContext");
    decltype(&clCreateCommandQueue) createQueue = library.load<decltype(createQueue)>("clCreateCommandQueue");
    decltype(&clReleaseCommandQueue) releaseQueue = library.load<decltype(releaseQueue)>("clReleaseCommandQueue");
    decltype(&clCreateBuffer) createBuffer = library.load<decltype(createBuffer)>("clCreateBuffer");
    decltype(&clReleaseMemObject) releaseBuffer = library.load<decltype(releaseBuffer)>("clReleaseMemObject");
    decltype(&clEnqueueWriteBuffer) write = library.load<decltype(write)>("clEnqueueWriteBuffer");
    decltype(&clEnqueueReadBuffer) read = library.load<decltype(read)>("clEnqueueReadBuffer");
    decltype(&clEnqueueCopyBuffer) copy = library.load<decltype(copy)>("clEnqueueCopyBuffer");
    decltype(&clFinish) finish = library.load<decltype(finish)>("clFinish");
    decltype(&clEnqueueFillBuffer) fill = library.load<decltype(fill)>("clEnqueueFillBuffer");
    decltype(&clWaitForEvents) waitEvents = library.load<decltype(waitEvents)>("clWaitForEvents");
    decltype(&clReleaseEvent) releaseEvent = library.load<decltype(releaseEvent)>("clReleaseEvent");
    cl_context context = nullptr;
    cl_command_queue queue = nullptr;

    std::unique_ptr<OpenClFrame::Storage> idleFrame;

    ~Storage();

    bool openDevice(cl_device_id device, const cl_context_properties* properties) {
      cl_int status = CL_SUCCESS;
      context = createContext(properties, 1, &device, nullptr, nullptr, &status);
      if (context && status == CL_SUCCESS) {
        // Flags zero preserve the in-order upload, render and return contract.
        queue = createQueue(context, device, 0, &status);
        if (queue && status == CL_SUCCESS) {
          cl_ulong limit = 0;
          if (deviceInfo && deviceInfo(device, CL_DEVICE_MAX_MEM_ALLOC_SIZE,
                                       sizeof(limit), &limit, nullptr) == CL_SUCCESS) {
            maxBufferBytes = limit;
          }
          return true;
        }
      }
      if (queue) { releaseQueue(queue); queue = nullptr; }
      if (context) { releaseContext(context); context = nullptr; }
      return false;
    }

#if defined(_WIN32) || defined(__linux__)
    bool openShared(const MondrianOpenFxVulkanDevice& expected, const cl_platform_id* ids, cl_uint count) {
      const auto resolve = library.load<decltype(&clGetExtensionFunctionAddressForPlatform)>(
          "clGetExtensionFunctionAddressForPlatform");
      if (!resolve || !fill || !fromGlBuffer || !acquireGl || !releaseGl ||
          !std::any_of(expected.driver_uuid, expected.driver_uuid + 16, [](uint8_t b) { return b != 0; })) return false;
      auto candidate = std::make_unique<OpenClGlBridge>(expected);
      if (!candidate->ready()) return false;
      auto bindDevice = [&](std::intptr_t glContext, std::intptr_t displayKey, std::intptr_t display) {
        for (cl_uint i = 0; i < count; ++i) {
          const auto query = reinterpret_cast<GlDeviceQuery>(resolve(ids[i], "clGetGLContextInfoKHR"));
          if (!query) continue;
          const cl_context_properties properties[]{
              CL_CONTEXT_PLATFORM, reinterpret_cast<cl_context_properties>(ids[i]),
              0x2008, glContext, displayKey, display, 0}; // CL_GL_CONTEXT_KHR
          cl_device_id device = nullptr;
          size_t returned = 0;
          if (query(properties, 0x2006, sizeof(device), &device, &returned) == CL_SUCCESS &&
              device && returned == sizeof(device) && openDevice(device, properties)) return true;
        }
        return false;
      };
      if (!candidate->withCurrent(bindDevice)) return false;
      std::memcpy(bufferInterop.device_uuid, expected.device_uuid, sizeof(expected.device_uuid));
      std::memcpy(bufferInterop.driver_uuid, expected.driver_uuid, sizeof(expected.driver_uuid));
#ifdef _WIN32
      bufferInterop.import_handle = MONDRIAN_OPENFX_OPENCL_IMPORT_GL_OPAQUE_WIN32;
#else
      bufferInterop.import_handle = MONDRIAN_OPENFX_OPENCL_IMPORT_GL_OPAQUE_FD;
#endif
      glBridge = std::move(candidate);
      return true;
    }
#endif

#ifdef _WIN32
    bool openDx12(std::uint64_t luid, const cl_platform_id* ids, cl_uint count) {
      const auto resolve = library.load<decltype(&clGetExtensionFunctionAddressForPlatform)>(
          "clGetExtensionFunctionAddressForPlatform");
      if (!resolve || !deviceInfo || !copyToImage || !fill) return false;
      auto candidate = std::make_unique<OpenClDx12Bridge>(luid);
      for (cl_uint i = 0; i < count; ++i) {
        cl_device_id device = nullptr;
        std::array<cl_context_properties, 5> properties{};
        if (!candidate->bind(ids[i], resolve, deviceInfo, device, properties) ||
            !openDevice(device, properties.data())) continue;
        bufferInterop.import_handle = MONDRIAN_OPENFX_OPENCL_IMPORT_DX12_TEXTURE;
        bufferInterop.dx12_adapter_luid = luid;
        dx12Bridge = std::move(candidate);
        return true;
      }
      return false;
    }
#endif

    void open(const MondrianOpenFxVulkanDevice* glDevice, std::uint64_t dx12AdapterLuid) {
      if (!platforms || !devices || !createContext || !releaseContext || !createQueue ||
          !releaseQueue || !createBuffer || !releaseBuffer || !write || !read || !finish) {
        return;
      }
      cl_uint platformCount = 0;
      if (platforms(0, nullptr, &platformCount) != CL_SUCCESS || !platformCount) { return; }
      auto platformIds = std::make_unique<cl_platform_id[]>(platformCount);
      if (platforms(platformCount, platformIds.get(), nullptr) != CL_SUCCESS) { return; }
#ifdef _WIN32
      if (dx12AdapterLuid && openDx12(dx12AdapterLuid, platformIds.get(), platformCount)) return;
#else
      (void)dx12AdapterLuid;
#endif
#if defined(_WIN32) || defined(__linux__)
      if (glDevice && openShared(*glDevice, platformIds.get(), platformCount)) return;
#else
      (void)glDevice;
#endif
      for (cl_uint i = 0; i < platformCount; ++i) {
        const auto platform = platformIds[i];
        cl_uint deviceCount = 0;
        if (devices(platform, CL_DEVICE_TYPE_GPU, 0, nullptr, &deviceCount) != CL_SUCCESS ||
            !deviceCount) { continue; }
        auto deviceIds = std::make_unique<cl_device_id[]>(deviceCount);
        if (devices(platform, CL_DEVICE_TYPE_GPU, deviceCount, deviceIds.get(), nullptr) !=
            CL_SUCCESS) { continue; }
        const cl_context_properties properties[] = {
            CL_CONTEXT_PLATFORM, reinterpret_cast<cl_context_properties>(platform), 0};
        for (cl_uint j = 0; j < deviceCount; ++j) {
          const auto device = deviceIds[j];
          if (!openDevice(device, properties)) continue;
          auto offered = queryBufferInterop(deviceInfo, device);
          if (offered.import_handle && fill && waitEvents && releaseEvent &&
              external.bind(library, platform)) {
            bufferInterop = offered;
          }
          return;
        }
      }
    }
  };


  struct OpenClFrame::Storage {
    OpenClQueue::Storage& driver;
    std::unique_ptr<unsigned char[]> staging;
    const size_t sourceBytes;
    const size_t outputBytes;
    cl_mem source = nullptr;
    cl_mem output = nullptr;
    ClSemaphore externalSemaphore = nullptr;
#ifdef _WIN32
    const MondrianOpenFxOpenClOutput* dx12Output = nullptr;
    size_t dx12Width = 0;
    size_t dx12Height = 0;
#endif
#if defined(_WIN32) || defined(__linux__)
    std::unique_ptr<OpenClGlBridge::Output> glOutput;
#endif
    bool externalAcquired = false;
    bool settled = false;

    Storage(OpenClQueue::Storage& driver, const DeviceFrameLayout& layout, size_t stagingBytes)
        : driver(driver), staging(stagingBytes ? new unsigned char[stagingBytes] : nullptr),
          sourceBytes(layout.sourceBytes()), outputBytes(layout.outputBytes()) {}

    size_t bytes() const noexcept {
      return sourceBytes + outputBytes + (staging ? std::max(sourceBytes, outputBytes) : 0);
    }
    ~Storage() {
      // Early render exit can leave device commands in flight. Settle before
      // releasing their frame buffers. The worker deadline bounds driver stalls.
      if (externalAcquired) {
        auto release = driver.external.release;
#if defined(_WIN32) || defined(__linux__)
        if (glOutput) release = driver.releaseGl;
#endif
        if (release(driver.queue, 1, &output, 0, nullptr, nullptr) == CL_SUCCESS) {
          externalAcquired = false;
        } else {
          driver.bufferInterop = {};
        }
      }
      const bool retired = settled || driver.finish(driver.queue) == CL_SUCCESS;
      if (!retired && externalSemaphore) { driver.bufferInterop = {}; }
#if defined(_WIN32) || defined(__linux__)
      if (glOutput && (!retired || externalAcquired)) {
        // Unproven CL ownership must never trigger GL object deletion.
        driver.bufferInterop = {};
        glOutput->abandon();
      }
#endif
      if (output) { driver.releaseBuffer(output); }
      if (source) { driver.releaseBuffer(source); }
      if (externalSemaphore) { driver.external.releaseSemaphore(externalSemaphore); }
    }

    void beginOutputLoan(const MondrianOpenFxOpenClOutput& loan) {
      const auto& expected = driver.bufferInterop;
      if (!expected.import_handle || expected.import_handle != loan.identity.import_handle ||
          std::memcmp(expected.device_uuid, loan.identity.device_uuid, sizeof(expected.device_uuid)) ||
          std::memcmp(expected.driver_uuid, loan.identity.driver_uuid, sizeof(expected.driver_uuid)) ||
          expected.dx12_adapter_luid != loan.identity.dx12_adapter_luid ||
          loan.allocation_bytes < outputBytes || loan.memory == loan.semaphore || loan.dedicated > 1) {
        throw OpenClStagingFailure("OpenFX OpenCL output loan differs from the admitted queue or extent");
      }
      if (output) {
        // A reused frame may already own private output on the same queue.
        // Discard it before borrowing the externally charged output.
        if (driver.releaseBuffer(output) != CL_SUCCESS) {
          throw OpenClStagingFailure("OpenFX OpenCL private output retirement failed");
        }
        output = nullptr;
      }
    }

#if defined(_WIN32) || defined(__linux__)
    void importGlOutput(const MondrianOpenFxOpenClOutput& loan) {
      auto& bridge = *driver.glBridge;
      glOutput = std::make_unique<OpenClGlBridge::Output>(bridge, outputBytes);
      if (!glOutput->importAndWait(loan)) {
        driver.bufferInterop = {};
        throw OpenClStagingFailure("OpenFX OpenGL output import or Vulkan wait failed");
      }
      auto wrap = [&](std::intptr_t, std::intptr_t, std::intptr_t) {
        cl_int status = CL_SUCCESS;
        output = driver.fromGlBuffer(driver.context, CL_MEM_READ_WRITE, glOutput->buffer(), &status);
        if (!output && status == CL_INVALID_GL_OBJECT) {
          // Some conforming share contexts reject external GL buffer names.
          // The original private Output grant covers one GPU staging buffer.
          const auto stagingBuffer = glOutput->allocateStaging();
          if (!stagingBuffer) return false;
          output = driver.fromGlBuffer(driver.context, CL_MEM_READ_WRITE, stagingBuffer, &status);
        }
        return output && status == CL_SUCCESS;
      };
      if (!bridge.withCurrent(wrap) ||
          driver.acquireGl(driver.queue, 1, &output, 0, nullptr, nullptr) != CL_SUCCESS) {
        driver.bufferInterop = {};
        throw OpenClStagingFailure("OpenFX OpenCL could not acquire the OpenGL output");
      }
      externalAcquired = true;
      const cl_uint sentinel = std::numeric_limits<cl_uint>::max();
      if (driver.fill(driver.queue, output, &sentinel, sizeof(sentinel), 0, outputBytes,
                      0, nullptr, nullptr) != CL_SUCCESS || driver.finish(driver.queue) != CL_SUCCESS) {
        driver.bufferInterop = {};
        throw OpenClStagingFailure("OpenFX OpenCL shared output initialization failed");
      }
    }
#endif

    void importOutput(const MondrianOpenFxOpenClOutput& loan) {
#if defined(_WIN32) || defined(__linux__)
      if (driver.glBridge) {
        importGlOutput(loan);
        return;
      }
#endif
      ImportHandle memory(loan.memory);
      ImportHandle semaphore(loan.semaphore);
      const cl_properties memoryProperties[]{kOpaqueMemory, static_cast<cl_properties>(memory.property()), 0};
      const cl_properties semaphoreProperties[]{kSemaphoreType, kBinarySemaphore,
                                                kOpaqueSemaphore, static_cast<cl_properties>(semaphore.property()), 0};
      cl_int status = CL_SUCCESS;
      output = driver.external.createBuffer(driver.context, memoryProperties, CL_MEM_READ_WRITE,
                                            outputBytes, nullptr, &status);
      if (output && status == CL_SUCCESS) { memory.imported(); }
      else { throw OpenClStagingFailure("OpenFX OpenCL external output import failed"); }
      status = CL_SUCCESS;
      externalSemaphore = driver.external.createSemaphore(driver.context, semaphoreProperties, &status);
      if (externalSemaphore && status == CL_SUCCESS) { semaphore.imported(); }
      else { throw OpenClStagingFailure("OpenFX OpenCL external semaphore import failed"); }

      Event waited(driver.releaseEvent), acquired(driver.releaseEvent), initialized(driver.releaseEvent);
      if (driver.external.waitSemaphore(driver.queue, 1, &externalSemaphore, nullptr, 0, nullptr,
                                        &waited.value) != CL_SUCCESS ||
          !waited.value ||
          driver.external.acquire(driver.queue, 1, &output, 1, &waited.value,
                                  &acquired.value) != CL_SUCCESS ||
          !acquired.value) {
        driver.bufferInterop = {};
        throw OpenClStagingFailure("OpenFX OpenCL external output acquisition failed");
      }
      // Match the private output sentinel, without a host upload. Do not
      // expose the buffer to the plug-in until acquisition and fill succeed.
      const cl_uint sentinel = std::numeric_limits<cl_uint>::max();
      if (driver.fill(driver.queue, output, &sentinel, sizeof(sentinel), 0, outputBytes,
                      1, &acquired.value, &initialized.value) != CL_SUCCESS ||
          !initialized.complete(driver.waitEvents)) {
        externalAcquired = acquired.complete(driver.waitEvents);
        driver.bufferInterop = {};
        throw OpenClStagingFailure("OpenFX OpenCL external output initialization failed");
      }
      externalAcquired = true;
    }

    bool returnOutput(const MondrianOpenFxInvocationControl* control) noexcept {
#ifdef _WIN32
      if (dx12Output) {
        settled = driver.dx12Bridge->publish(driver.context, driver.queue, output,
            dx12Width, dx12Height, *dx12Output, driver.copyToImage,
            driver.releaseBuffer, driver.finish, control);
        return settled;
      }
#else
      (void)control;
#endif
      if (!externalAcquired) { return false; }
#if defined(_WIN32) || defined(__linux__)
      if (glOutput) {
        if (driver.releaseGl(driver.queue, 1, &output, 0, nullptr, nullptr) == CL_SUCCESS) {
          externalAcquired = false;
          settled = driver.finish(driver.queue) == CL_SUCCESS && glOutput->signalReturn();
        }
        if (!settled) { driver.bufferInterop = {}; }
        return settled;
      }
#endif
      Event released(driver.releaseEvent), signaled(driver.releaseEvent);
      if (driver.external.release(driver.queue, 1, &output, 0, nullptr, &released.value) != CL_SUCCESS) {
        driver.bufferInterop = {};
        return false;
      }
      externalAcquired = false;
      settled = released.value &&
          driver.external.signalSemaphore(driver.queue, 1, &externalSemaphore, nullptr,
                                          1, &released.value, &signaled.value) == CL_SUCCESS &&
          signaled.complete(driver.waitEvents);
      if (!settled) { driver.bufferInterop = {}; }
      return settled;
    }

    void allocate(cl_mem& buffer, cl_mem_flags flags, size_t bytes, const char* failure) {
      if (buffer) { return; }
      cl_int status = CL_SUCCESS;
      buffer = driver.createBuffer(driver.context, flags, bytes, nullptr, &status);
      if (!buffer || status != CL_SUCCESS) { throw OpenClStagingFailure(failure); }
    }

    void upload(cl_mem buffer, size_t offset, size_t bytes, const unsigned char* pixels,
                const char* failure) {
      // Complete the transfer before the next use of shared host staging.
      if (driver.write(driver.queue, buffer, CL_TRUE, offset, bytes, pixels, 0, nullptr,
                       nullptr) != CL_SUCCESS) {
        throw OpenClStagingFailure(failure);
      }
    }

    void seedOutput(unsigned char* pixels) {
      constexpr size_t prefixBytes = 1024 * 1024;
      constexpr const char* failure = "OpenFX OpenCL output buffer initialization failed";
      const size_t seedBytes = driver.copy ? std::min(outputBytes, prefixBytes) : outputBytes;
      std::memset(pixels, 0xff, seedBytes);
      upload(output, 0, seedBytes, pixels, failure);
      // Propagate exact NaN bits from the initialized prefix using disjoint
      // ranges. Every copy and the plug-in Render use the same in-order queue.
      for (size_t initialized = seedBytes; initialized < outputBytes;) {
        const size_t copied = std::min(initialized, outputBytes - initialized);
        if (driver.copy(driver.queue, output, output, 0, initialized, copied,
                        0, nullptr, nullptr) != CL_SUCCESS) {
          // The blocking write follows all previously accepted copies.
          std::memset(pixels, 0xff, outputBytes);
          upload(output, 0, outputBytes, pixels, failure);
          return;
        }
        initialized += copied;
      }
    }
  };

  OpenClQueue::Storage::~Storage() {
    idleFrame.reset();
    if (queue) {
      finish(queue);
      releaseQueue(queue);
    }
    if (context) { releaseContext(context); }
  }

  OpenClQueue::OpenClQueue(const MondrianOpenFxVulkanDevice* glDevice, std::uint64_t dx12AdapterLuid)
      : storage(std::make_unique<Storage>()) { storage->open(glDevice, dx12AdapterLuid); }
  OpenClQueue::~OpenClQueue() = default;
  void* OpenClQueue::handle() const noexcept { return storage->queue; }
  MondrianOpenFxOpenClBufferInterop OpenClQueue::bufferInterop() const noexcept {
    return storage->bufferInterop;
  }

  bool OpenClQueue::admitsFrame(const DeviceFrameLayout& layout) const noexcept {
    const auto limit = storage->maxBufferBytes;
    return !limit || (layout.sourceBytes() <= limit && layout.outputBytes() <= limit);
  }

  size_t OpenClQueue::idleFrameBytes() const noexcept {
    return storage->idleFrame ? storage->idleFrame->bytes() : 0;
  }

  size_t OpenClQueue::idleFrameBytesFor(const DeviceFrameLayout& layout, bool borrowedStaging) const noexcept {
    const auto& idle = storage->idleFrame;
    if (!idle || idle->sourceBytes != layout.sourceBytes() ||
        idle->outputBytes != layout.outputBytes() || bool(idle->staging) == borrowedStaging) {
      return 0;
    }
    return idle->bytes();
  }

  void OpenClQueue::releaseIdleFrame() noexcept { storage->idleFrame.reset(); }

  OpenClFrame::OpenClFrame(const OpenClQueue& queue, const void* input,
                           const DeviceFrameLayout& layout, bool backingAdmitted,
                           unsigned char* borrowedStaging,
                           const MondrianOpenFxOpenClOutput* externalOutput)
      : backingAdmitted(backingAdmitted) {
    if (!queue.handle() || !input) {
      throw std::invalid_argument("invalid OpenFX OpenCL frame storage");
    }
    auto& driver = *queue.storage;
    const bool borrowsStaging = borrowedStaging != nullptr || externalOutput;
    // An external output replaces the private device Output. Its former grant
    // can cover a bounded upload batch without borrowing a host raster target.
    const size_t externalStaging = externalOutput
        ? std::max(layout.sourceRowBytes(), std::min(layout.outputBytes(), size_t{1024 * 1024})) : 0;
    if (externalOutput && (backingAdmitted || borrowedStaging || externalStaging > layout.outputBytes())) {
      throw OpenClStagingFailure("OpenFX OpenCL external output staging does not fit the grant");
    }
    const size_t stagingBytes = externalOutput ? externalStaging :
        borrowsStaging ? layout.outputBytes() : layout.stagingBytes();
    const size_t rowsPerUpload = stagingBytes / layout.sourceRowBytes();
    if (!rowsPerUpload) { throw std::invalid_argument("OpenFX staging cannot hold a Source row"); }
    if (queue.idleFrameBytesFor(layout, borrowsStaging) == 0) {
      // Incompatible old backing must be gone before making the new allocation.
      driver.idleFrame.reset();
    }
    auto frame = std::move(driver.idleFrame);
    if (!frame) {
      frame = std::make_unique<Storage>(driver, layout,
          borrowsStaging ? 0 : stagingBytes);
    }
    frame->settled = false;
    if (externalOutput) {
      frame->beginOutputLoan(*externalOutput);
      frame->staging = std::make_unique<unsigned char[]>(externalStaging);
    }
    staging = borrowedStaging ? borrowedStaging : frame->staging.get();
    frame->allocate(frame->source, CL_MEM_READ_ONLY, frame->sourceBytes,
                    "OpenFX OpenCL source buffer allocation failed");
    for (size_t firstRow = 0; firstRow < layout.rows(); firstRow += rowsPerUpload) {
      const size_t rows = std::min(rowsPerUpload, layout.rows() - firstRow);
      layout.stageSourceRows(staging, input, firstRow, rows);
      frame->upload(frame->source, firstRow * layout.sourceRowBytes(),
                    rows * layout.sourceRowBytes(), staging, "OpenFX OpenCL source buffer upload failed");
    }
    if (externalOutput) {
      // The private Output grant covers host upload staging first, then any
      // GL staging allocation. Their storage lifetimes do not overlap.
      frame->staging.reset();
      staging = nullptr;
#ifdef _WIN32
      if (externalOutput->identity.import_handle == MONDRIAN_OPENFX_OPENCL_IMPORT_DX12_TEXTURE) {
        constexpr size_t rgbaBytes = 4 * sizeof(float);
        if (!driver.dx12Bridge || layout.outputRowBytes() % rgbaBytes)
          throw OpenClStagingFailure("invalid DX12 output texture layout or queue");
        frame->allocate(frame->output, CL_MEM_READ_WRITE, frame->outputBytes,
                        "OpenFX OpenCL output buffer allocation failed");
        const cl_uint sentinel = std::numeric_limits<cl_uint>::max();
        if (driver.fill(driver.queue, frame->output, &sentinel, sizeof(sentinel), 0,
                        frame->outputBytes, 0, nullptr, nullptr) != CL_SUCCESS)
          throw OpenClStagingFailure("OpenFX DX12 packed output initialization failed");
        frame->dx12Output = externalOutput;
        frame->dx12Width = layout.outputRowBytes() / rgbaBytes;
        frame->dx12Height = layout.rows();
      } else
#endif
      {
        frame->importOutput(*externalOutput);
      }
    } else {
      frame->allocate(frame->output, CL_MEM_READ_WRITE, frame->outputBytes,
                      "OpenFX OpenCL output buffer allocation failed");
      frame->seedOutput(staging);
    }
    storage = std::move(frame);
  }

  OpenClFrame::~OpenClFrame() = default;
  void* OpenClFrame::source() const noexcept { return storage ? storage->source : nullptr; }
  void* OpenClFrame::output() const noexcept { return storage ? storage->output : nullptr; }
  bool OpenClFrame::retain() && noexcept {
    if (!backingAdmitted || !storage || !storage->settled || storage->driver.idleFrame) {
      return false;
    }
    auto& idle = storage->driver.idleFrame;
    idle = std::move(storage);
    staging = nullptr;
    return true;
  }

  const unsigned char* OpenClFrame::finish() noexcept {
    if (!storage || storage->externalSemaphore) { return nullptr; }
#ifdef _WIN32
    if (storage->dx12Output) return nullptr;
#endif
#if defined(_WIN32) || defined(__linux__)
    if (storage->glOutput) return nullptr;
#endif
    auto& frame = *storage;
    if (!frame.settled) {
      const auto& driver = frame.driver;
      frame.settled = driver.read(driver.queue, frame.output, CL_TRUE, 0, frame.outputBytes,
                                  staging, 0, nullptr, nullptr) == CL_SUCCESS;
    }
    return frame.settled ? staging : nullptr;
  }

  bool OpenClFrame::finishExternal(const MondrianOpenFxInvocationControl* control) noexcept {
    return storage && storage->returnOutput(control);
  }
}
