#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <d3d11_4.h>
#include <dxgi1_2.h>
#include <wrl/client.h>

#include "opencl_dx12_bridge.h"
#include "render.h"

#include <chrono>
#include <limits>
#include <string_view>

namespace MondrianOpenFx {
  namespace {
    // Khronos cl_khr_d3d11_sharing and the NV precursor use the same tokens.
    constexpr cl_uint d3d11Device = 0x4019;
    constexpr cl_uint preferredDevice = 0x401b;
    constexpr cl_context_properties contextD3d11Device = 0x401d;
    using Query = cl_int (CL_API_CALL *)(cl_platform_id, cl_uint, void*, cl_uint,
                                        cl_uint, cl_device_id*, cl_uint*);
    using Import = cl_mem (CL_API_CALL *)(cl_context, cl_mem_flags, ID3D11Texture2D*, UINT, cl_int*);
    using MemCommand = cl_int (CL_API_CALL *)(cl_command_queue, cl_uint, const cl_mem*,
                                             cl_uint, const cl_event*, cl_event*);
    using Microsoft::WRL::ComPtr;

    std::uint64_t adapterLuid(LUID luid) noexcept {
      return (static_cast<std::uint64_t>(static_cast<std::uint32_t>(luid.HighPart)) << 32) |
             static_cast<std::uint32_t>(luid.LowPart);
    }

    struct EventOwner {
      HANDLE value = CreateEventW(nullptr, FALSE, FALSE, nullptr);
      ~EventOwner() { if (value) CloseHandle(value); }
    };

    bool advertises(cl_device_id device, decltype(&clGetDeviceInfo) info,
                    std::string_view wanted) noexcept {
      std::array<char, 16384> extensions{};
      size_t used = 0;
      if (info(device, CL_DEVICE_EXTENSIONS, extensions.size(), extensions.data(), &used) != CL_SUCCESS ||
          !used || used > extensions.size() || extensions[used - 1] != '\0') return false;
      std::string_view remaining(extensions.data(), used - 1);
      while (!remaining.empty()) {
        const auto separator = remaining.find(' ');
        if (remaining.substr(0, separator) == wanted) return true;
        if (separator == std::string_view::npos) break;
        remaining.remove_prefix(separator + 1);
      }
      return false;
    }
  }

  struct OpenClDx12Bridge::Storage {
    ComPtr<ID3D11Device5> device;
    ComPtr<ID3D11DeviceContext4> context;
    Import import = nullptr;
    MemCommand acquire = nullptr;
    MemCommand release = nullptr;
    std::uint64_t luid;
  };

  OpenClDx12Bridge::OpenClDx12Bridge(std::uint64_t luid)
      : storage(std::make_unique<Storage>()) {
    storage->luid = luid;
    if (!luid) return;
    ComPtr<IDXGIFactory1> factory;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return;
    for (UINT index = 0; ; ++index) {
      ComPtr<IDXGIAdapter1> adapter;
      if (FAILED(factory->EnumAdapters1(index, &adapter))) return;
      DXGI_ADAPTER_DESC1 desc{};
      if (FAILED(adapter->GetDesc1(&desc))) return;
      if (adapterLuid(desc.AdapterLuid) != luid) continue;
      ComPtr<ID3D11Device> device;
      ComPtr<ID3D11DeviceContext> context;
      if (SUCCEEDED(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0,
                                      nullptr, 0, D3D11_SDK_VERSION, &device, nullptr, &context)) &&
          SUCCEEDED(context.As(&storage->context))) {
        if (FAILED(device.As(&storage->device))) storage->context.Reset();
      }
      return;
    }
  }

  OpenClDx12Bridge::~OpenClDx12Bridge() = default;

  bool OpenClDx12Bridge::bind(cl_platform_id platform,
                             decltype(&clGetExtensionFunctionAddressForPlatform) resolve,
                             decltype(&clGetDeviceInfo) info, cl_device_id& device,
                             std::array<cl_context_properties, 5>& properties) noexcept {
    if (!storage->device || !resolve || !info) return false;
    const struct {
      const char* extension;
      const char* device;
      const char* texture;
      const char* acquire;
      const char* release;
    } apis[] = {
        {"cl_khr_d3d11_sharing", "clGetDeviceIDsFromD3D11KHR", "clCreateFromD3D11Texture2DKHR",
         "clEnqueueAcquireD3D11ObjectsKHR", "clEnqueueReleaseD3D11ObjectsKHR"},
        {"cl_nv_d3d11_sharing", "clGetDeviceIDsFromD3D11NV", "clCreateFromD3D11Texture2DNV",
         "clEnqueueAcquireD3D11ObjectsNV", "clEnqueueReleaseD3D11ObjectsNV"},
    };
    auto native = ComPtr<ID3D11Device>();
    if (FAILED(storage->device.As(&native))) return false;
    for (const auto& api : apis) {
      const auto query = reinterpret_cast<Query>(resolve(platform, api.device));
      const auto import = reinterpret_cast<Import>(resolve(platform, api.texture));
      const auto acquire = reinterpret_cast<MemCommand>(resolve(platform, api.acquire));
      const auto release = reinterpret_cast<MemCommand>(resolve(platform, api.release));
      cl_device_id selected = nullptr;
      if (!query || !import || !acquire || !release ||
          query(platform, d3d11Device, native.Get(), preferredDevice, 1, &selected, nullptr) != CL_SUCCESS ||
          !selected || !advertises(selected, info, api.extension)) continue;
      storage->import = import;
      storage->acquire = acquire;
      storage->release = release;
      properties = {CL_CONTEXT_PLATFORM, reinterpret_cast<cl_context_properties>(platform),
                    contextD3d11Device, reinterpret_cast<cl_context_properties>(native.Get()), 0};
      device = selected;
      return true;
    }
    return false;
  }

  bool OpenClDx12Bridge::publish(cl_context context, cl_command_queue queue, cl_mem packed,
                                std::size_t width, std::size_t height, const MondrianOpenFxOpenClOutput& loan,
                                decltype(&clEnqueueCopyBufferToImage) copy,
                                decltype(&clReleaseMemObject) release,
                                decltype(&clFinish) finish,
                                const MondrianOpenFxInvocationControl* control) noexcept {
    if (!context || !queue || !packed || !copy || !release || !finish ||
        loan.identity.dx12_adapter_luid != storage->luid || !storage->import ||
        !width || !height || width > UINT_MAX || height > UINT_MAX ||
        !loan.memory || !loan.semaphore || loan.memory == loan.semaphore || loan.dedicated) return false;
    const auto canceled = [control] {
      return control && control->abort && control->abort(control->context);
    };
    if (canceled()) return false;
    ComPtr<ID3D11Texture2D> target;
    ComPtr<ID3D11Fence> returned;
    if (FAILED(storage->device->OpenSharedResource1(reinterpret_cast<HANDLE>(loan.memory),
                                                    IID_PPV_ARGS(&target))) ||
        FAILED(storage->device->OpenSharedFence(reinterpret_cast<HANDLE>(loan.semaphore),
                                               IID_PPV_ARGS(&returned))) ||
        returned->GetCompletedValue() != 0) return false;
    D3D11_TEXTURE2D_DESC desc{};
    target->GetDesc(&desc);
    if (desc.Width != width || desc.Height != height || desc.ArraySize != 1 || desc.MipLevels != 1 ||
        desc.Format != DXGI_FORMAT_R32G32B32A32_FLOAT || desc.SampleDesc.Count != 1 ||
        desc.SampleDesc.Quality != 0 || desc.Usage != D3D11_USAGE_DEFAULT) return false;

    // D3D11 sharing flags cannot be used on the OpenCL image. Keep the OFX
    // packed output unchanged and perform both transfers entirely on this GPU.
    desc.MiscFlags = 0;
    ComPtr<ID3D11Texture2D> privateTexture;
    if (FAILED(storage->device->CreateTexture2D(&desc, nullptr, &privateTexture))) return false;
    cl_int status = CL_SUCCESS;
    const cl_mem image = storage->import(context, CL_MEM_WRITE_ONLY, privateTexture.Get(), 0, &status);
    if (!image || status != CL_SUCCESS) {
      if (image) release(image);
      return false;
    }
    if (storage->acquire(queue, 1, &image, 0, nullptr, nullptr) != CL_SUCCESS) {
      release(image);
      return false;
    }
    const size_t origin[]{0, 0, 0};
    const size_t size[]{width, height, 1};
    const bool copied = copy(queue, packed, image, 0, origin, size, 0, nullptr, nullptr) == CL_SUCCESS;
    const bool released = storage->release(queue, 1, &image, 0, nullptr, nullptr) == CL_SUCCESS;
    const bool complete = finish(queue) == CL_SUCCESS;
    // An unsettled import keeps its native retain until worker retirement.
    if (!released || !complete) return false;
    if (release(image) != CL_SUCCESS || !copied || canceled()) return false;

    EventOwner completeCopy;
    if (!completeCopy.value) return false;
    // The fence has a single writer. Only this queue signals it, after its copy.
    storage->context->CopyResource(target.Get(), privateTexture.Get());
    const auto signal = storage->context->Signal(returned.Get(), 1);
    storage->context->Flush();
    const bool armed = SUCCEEDED(signal) && SUCCEEDED(returned->SetEventOnCompletion(1, completeCopy.value));
    if (armed) {
      const auto end = std::chrono::steady_clock::now() + std::chrono::seconds(10);
      for (;;) {
        const auto waited = WaitForSingleObject(completeCopy.value, 1);
        if (waited == WAIT_OBJECT_0 && returned->GetCompletedValue() == 1) return true;
        if (waited != WAIT_TIMEOUT || canceled() || std::chrono::steady_clock::now() >= end) break;
      }
    }
    // No proof that CopyResource retired. Keep the device resources and any
    // event still armed on the fence in the worker until process retirement.
    if (armed) completeCopy.value = nullptr;
    (void)target.Detach();
    (void)privateTexture.Detach();
    (void)returned.Detach();
    return false;
  }
}
#endif
