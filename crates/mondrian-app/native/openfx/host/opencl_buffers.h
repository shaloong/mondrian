#ifndef MONDRIAN_OPENFX_OPENCL_BUFFERS_H
#define MONDRIAN_OPENFX_OPENCL_BUFFERS_H

#include <cstddef>
#include <cstdint>
#include <memory>
#include <stdexcept>

struct MondrianOpenFxOpenClBufferInterop;
struct MondrianOpenFxOpenClOutput;
struct MondrianOpenFxVulkanDevice;
struct MondrianOpenFxInvocationControl;

namespace MondrianOpenFx {
  class DeviceFrameLayout;
  // Owns the driver, context and in-order queue until the native instance and
  // its frames have been destroyed. An unavailable driver gives a null handle.
  class OpenClQueue {
    struct Storage;
    std::unique_ptr<Storage> storage;
    friend class OpenClFrame;

  public:
    explicit OpenClQueue(const MondrianOpenFxVulkanDevice* glDevice = nullptr,
                         std::uint64_t dx12AdapterLuid = 0);
    ~OpenClQueue();
    void* handle() const noexcept;
    MondrianOpenFxOpenClBufferInterop bufferInterop() const noexcept;
    bool admitsFrame(const DeviceFrameLayout& layout) const noexcept;
    // Idle backing remains charged to this queue's owner until released.
    size_t idleFrameBytes() const noexcept;
    size_t idleFrameBytesFor(const DeviceFrameLayout& layout, bool borrowedStaging = false) const noexcept;
    void releaseIdleFrame() noexcept;
  };

  struct OpenClStagingFailure final : std::runtime_error {
    using std::runtime_error::runtime_error;
  };

  // The queue outlives the frame. Plug-ins borrow the cl_mem handles.
  class OpenClFrame {
    struct Storage;
    std::unique_ptr<Storage> storage;
    unsigned char* staging = nullptr;
    bool backingAdmitted;
    friend class OpenClQueue;

  public:
    // Borrowed storage must be disjoint from Source and provide outputBytes()
    // writable bytes through frame destruction, including room for one Source
    // row. It is never part of the idle slot.
    OpenClFrame(const OpenClQueue& queue, const void* input, const DeviceFrameLayout& layout,
                bool backingAdmitted = false, unsigned char* borrowedStaging = nullptr,
                const MondrianOpenFxOpenClOutput* externalOutput = nullptr);
    ~OpenClFrame();
    void* source() const noexcept;
    void* output() const noexcept;
    // Call after the last plug-in action. A null return prevents publication.
    const unsigned char* finish() noexcept;
    // Publish the borrowed GPU output and confirm its return synchronization.
    bool finishExternal(const MondrianOpenFxInvocationControl* control = nullptr) noexcept;
    // Call only after publication checks and under a cross-frame backing grant.
    // Transfers this settled frame to the queue's single idle slot.
    bool retain() && noexcept;
  };
}

#endif
