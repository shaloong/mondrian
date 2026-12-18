#ifndef MONDRIAN_OPENFX_OPENCL_DX12_BRIDGE_H
#define MONDRIAN_OPENFX_OPENCL_DX12_BRIDGE_H

#ifdef _WIN32
#include <array>
#include <cstdint>
#include <memory>

#ifndef CL_TARGET_OPENCL_VERSION
#define CL_TARGET_OPENCL_VERSION 120
#endif
#include <CL/cl.h>

struct MondrianOpenFxOpenClOutput;
struct MondrianOpenFxInvocationControl;

namespace MondrianOpenFx {
  // Owns the D3D11 producer on the same DXGI adapter as the DX12 consumer.
  // The session's OpenCL context and queue must close before this owner.
  class OpenClDx12Bridge {
    struct Storage;
    std::unique_ptr<Storage> storage;

  public:
    explicit OpenClDx12Bridge(std::uint64_t adapterLuid);
    ~OpenClDx12Bridge();

    bool bind(cl_platform_id platform, decltype(&clGetExtensionFunctionAddressForPlatform) resolve,
              decltype(&clGetDeviceInfo) info, cl_device_id& device,
              std::array<cl_context_properties, 5>& properties) noexcept;

    // The OFX effect renders to its ordinary packed cl_mem output. Publish it
    // through a private CL image and a D3D11 copy into the one borrowed texture.
    bool publish(cl_context context, cl_command_queue queue, cl_mem packed,
                 std::size_t width, std::size_t height, const MondrianOpenFxOpenClOutput& loan,
                 decltype(&clEnqueueCopyBufferToImage) copy,
                 decltype(&clReleaseMemObject) release,
                 decltype(&clFinish) finish,
                 const MondrianOpenFxInvocationControl* control) noexcept;
  };
}
#endif
#endif
