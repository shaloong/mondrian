#ifndef MONDRIAN_OPENFX_METAL_BUFFERS_H
#define MONDRIAN_OPENFX_METAL_BUFFERS_H

#include <cstddef>
#include <cstdint>
#include <memory>
#include <stdexcept>

namespace MondrianOpenFx {
  class DeviceFrameLayout;
  // Native plugin callbacks can create autoreleased Metal objects on a worker
  // thread, which has no application event loop to drain them.
  int withMetalAutoreleasePool(int (*invoke)(void*), void* context);

  template<class Action>
  int withMetalAutoreleasePool(Action action) {
    return withMetalAutoreleasePool([](void* context) {
      return (*static_cast<Action*>(context))();
    }, &action);
  }

  // A resident native session owns the queue through instance destruction.
  class MetalQueue {
    struct Storage;
    std::unique_ptr<Storage> storage;
    friend class MetalFrame;

  public:
    MetalQueue();
    ~MetalQueue();
    void* handle() const noexcept;
    uint64_t deviceRegistryId() const noexcept;
    bool admitsFrame(const DeviceFrameLayout& layout) const noexcept;
    size_t idleFrameBytes() const noexcept;
    size_t idleFrameBytesFor(const DeviceFrameLayout& layout) const noexcept;
    void releaseIdleFrame() noexcept;
  };

  struct MetalStagingFailure final : std::runtime_error {
    using std::runtime_error::runtime_error;
  };

  // Plugins borrow these buffers only during Render. The host publishes CPU
  // rows through the ordinary staging boundary after the queue has completed.
  class MetalFrame {
    struct Storage;
    std::unique_ptr<Storage> storage;
    bool backingAdmitted;

  public:
    MetalFrame(const MetalQueue& queue, const void* input, const DeviceFrameLayout& layout,
               int publicationFd = -1, bool backingAdmitted = false,
               void* publicationSurface = nullptr);
    ~MetalFrame();
    void* source() const noexcept;
    void* output() const noexcept;
    bool usesPublicationBacking() const noexcept;
    // Synchronized bottom-up Output bytes, valid until frame destruction.
    // A null result denotes failure to retire the initialization or readback.
    const unsigned char* finish() const;
    // Settle the final GPU copy. The caller must then validate the surface pixels.
    bool finishSurface() const;
    // Keep only the device buffers after successful settlement. The per-frame
    // command buffers and any aliased publication mapping stay with the action.
    bool retain() && noexcept;
  };
}

#endif
