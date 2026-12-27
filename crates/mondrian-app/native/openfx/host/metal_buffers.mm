#include "metal_buffers.h"
#include "device_frame_layout.h"

#import <Metal/Metal.h>
#import <IOSurface/IOSurface.h>
#import <CoreVideo/CVPixelBuffer.h>

#include <stdexcept>
#include <utility>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

namespace MondrianOpenFx {
  int withMetalAutoreleasePool(int (*invoke)(void*), void* context) {
    @autoreleasepool { return invoke(context); }
  }

  struct MetalFrameBacking {
    id<MTLBuffer> uploadReadback = nil;
    id<MTLBuffer> output = nil;
  };

  struct MetalQueue::Storage {
    id<MTLCommandQueue> queue;
    NSUInteger maxBufferBytes = 0;
    MetalFrameBacking idle;
  };

  MetalQueue::MetalQueue() : storage(std::make_unique<Storage>()) {
    @autoreleasepool {
      storage->queue = [MTLCreateSystemDefaultDevice() newCommandQueue];
      storage->maxBufferBytes = storage->queue.device.maxBufferLength;
    }
  }
  MetalQueue::~MetalQueue() = default;
  void* MetalQueue::handle() const noexcept { return (__bridge void*)storage->queue; }
  uint64_t MetalQueue::deviceRegistryId() const noexcept { return storage->queue.device.registryID; }

  bool MetalQueue::admitsFrame(const DeviceFrameLayout& layout) const noexcept {
    // The shared transfer buffer must accommodate either plane.
    return layout.stagingBytes() <= storage->maxBufferBytes;
  }

  size_t MetalQueue::idleFrameBytes() const noexcept {
    return storage->idle.uploadReadback.length + storage->idle.output.length;
  }

  size_t MetalQueue::idleFrameBytesFor(const DeviceFrameLayout& layout) const noexcept {
    return storage->idle.uploadReadback.length == layout.stagingBytes() &&
        storage->idle.output.length == layout.outputBytes() ? idleFrameBytes() : 0;
  }

  void MetalQueue::releaseIdleFrame() noexcept { storage->idle = {}; }

  // The readback encoder alone sees this view. The parent has already charged
  // its pages and reads them only after native settlement. Metal may retain a
  // command beyond that point, so its buffer owns a separate virtual mapping.
  static id<MTLBuffer> publicationBuffer(id<MTLDevice> device, int fd, size_t bytes) {
    if (fd < 0 || !device.hasUnifiedMemory) { return nil; }
    const size_t page = size_t(getpagesize());
    if (!bytes || bytes > SIZE_MAX - (page - 1)) { return nil; }
    const size_t extent = (bytes + page - 1) / page * page;
    struct stat file{};
    if (extent > device.maxBufferLength || fstat(fd, &file) != 0 ||
        file.st_size < 0 || uint64_t(file.st_size) != extent) { return nil; }
    void* address = mmap(nullptr, extent, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (address == MAP_FAILED) { return nil; }
    // A failed buffer creation and deferred framework release share one unmap.
    __block std::shared_ptr<void> mapping(address, [extent](void* view) { munmap(view, extent); });
    return [device newBufferWithBytesNoCopy:address length:extent
        options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeTracked
        deallocator:^(void*, NSUInteger) { mapping.reset(); }];
  }

  static id<MTLTexture> publicationTexture(id<MTLDevice> device, void* opaque,
                                           const DeviceFrameLayout& layout) {
    auto surface = static_cast<IOSurfaceRef>(opaque);
    constexpr size_t pixelBytes = 4 * sizeof(float);
    const size_t row = layout.outputRowBytes();
    const size_t width = row / pixelBytes;
    const size_t height = layout.rows();
    const size_t stride = IOSurfaceGetBytesPerRow(surface);
    if (row % pixelBytes || IOSurfaceGetPlaneCount(surface) != 0 ||
        IOSurfaceGetWidth(surface) != width || IOSurfaceGetHeight(surface) != height ||
        IOSurfaceGetPixelFormat(surface) != kCVPixelFormatType_128RGBAFloat ||
        IOSurfaceGetBytesPerElement(surface) != pixelBytes || stride < row ||
        IOSurfaceGetAllocSize(surface) / stride < height) {
      return nil;
    }
    auto* descriptor = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA32Float
        width:width height:height mipmapped:NO];
    descriptor.storageMode = MTLStorageModeShared;
    descriptor.usage = MTLTextureUsageShaderRead;
    return [device newTextureWithDescriptor:descriptor iosurface:surface plane:0];
  }

  struct MetalFrame::Storage {
    id<MTLCommandBuffer> initialization;
    id<MTLCommandBuffer> readback;
    id<MTLBuffer> publication;
    id<MTLTexture> publicationSurface;
    MetalFrameBacking backing;
    MetalQueue::Storage* owner = nullptr;
    bool settled = false;

    bool retire() noexcept {
      id<MTLCommandBuffer> command = readback;
      if (!command) { return false; }
      readback = nil;
      [command commit];
      [command waitUntilCompleted];
      // Also settle initialization if the queue rejected the readback.
      [initialization waitUntilCompleted];
      settled = command.status == MTLCommandBufferStatusCompleted &&
          initialization.status == MTLCommandBufferStatusCompleted;
      return settled;
    }
  };

  MetalFrame::MetalFrame(const MetalQueue& queue, const void* input, const DeviceFrameLayout& layout,
                         int publicationFd, bool backingAdmitted, void* publicationSurface)
      : storage(std::make_unique<Storage>()), backingAdmitted(backingAdmitted) {
    @autoreleasepool {
      id<MTLCommandQueue> commandQueue = (__bridge id<MTLCommandQueue>)queue.handle();
      id<MTLDevice> device = commandQueue.device;
      if (!commandQueue || !input) {
        throw std::invalid_argument("invalid OpenFX Metal frame storage");
      }
      if (!queue.admitsFrame(layout)) {
        throw MetalStagingFailure("OpenFX Metal frame exceeds device buffer limits");
      }
      if (publicationSurface) {
        storage->publicationSurface = publicationTexture(device, publicationSurface, layout);
        if (!storage->publicationSurface) {
          throw MetalStagingFailure("OpenFX Metal surface does not match the admitted Output");
        }
      }
      const size_t bytes = layout.outputBytes();
      auto& idle = queue.storage->idle;
      storage->owner = queue.storage.get();
      if (queue.idleFrameBytesFor(layout)) {
        storage->backing = std::exchange(idle, {});
      } else {
        idle = {};
        storage->backing.uploadReadback = [device newBufferWithLength:layout.stagingBytes()
            options:MTLResourceStorageModeShared | MTLResourceHazardTrackingModeTracked];
        storage->backing.output = [device newBufferWithLength:bytes
            options:MTLResourceStorageModePrivate | MTLResourceHazardTrackingModeTracked];
      }
      if (!storage->backing.uploadReadback.contents || !storage->backing.output) {
        throw MetalStagingFailure("OpenFX Metal buffer allocation failed");
      }
      layout.stageSource(storage->backing.uploadReadback.contents, input);

      // Use the plugin's queue for both blits. Unwritten floating-point pixels must
      // still fail the host's existing finite-output check.
      id<MTLCommandBuffer> command = [commandQueue commandBuffer];
      id<MTLBlitCommandEncoder> blit = [command blitCommandEncoder];
      if (!blit) { throw MetalStagingFailure("cannot initialize OpenFX Metal output"); }
      [blit fillBuffer:storage->backing.output range:NSMakeRange(0, bytes) value:0xff];
      [blit endEncoding];
      // Reserve the readback before handing out the frame buffers. Commit
      // enqueues it in order, after any commands submitted by the plug-in.
      id<MTLCommandBuffer> readback = [commandQueue commandBuffer];
      id<MTLBlitCommandEncoder> copy = [readback blitCommandEncoder];
      if (!copy) { throw MetalStagingFailure("cannot prepare OpenFX Metal output readback"); }
      if (id<MTLTexture> destination = storage->publicationSurface) {
        [copy copyFromBuffer:storage->backing.output sourceOffset:0
            sourceBytesPerRow:layout.outputRowBytes() sourceBytesPerImage:bytes
            sourceSize:MTLSizeMake(destination.width, destination.height, 1)
            toTexture:destination destinationSlice:0 destinationLevel:0
            destinationOrigin:MTLOriginMake(0, 0, 0)];
      } else {
        storage->publication = publicationBuffer(device, publicationFd, bytes);
        id<MTLBuffer> buffer = storage->publication ?: storage->backing.uploadReadback;
        [copy copyFromBuffer:storage->backing.output sourceOffset:0 toBuffer:buffer
            destinationOffset:0 size:bytes];
      }
      [copy endEncoding];

      // The tracked writes on this queue order initialization before Render.
      // Retain the command so finish can validate it without a staging wait.
      storage->initialization = command;
      storage->readback = readback;
      [command commit];
    }
  }

  MetalFrame::~MetalFrame() {
    // Settle the same queue boundary even if Begin or Render exited early.
    @autoreleasepool { storage->retire(); }
  }
  void* MetalFrame::source() const noexcept { return (__bridge void*)storage->backing.uploadReadback; }
  void* MetalFrame::output() const noexcept { return (__bridge void*)storage->backing.output; }

  bool MetalFrame::retain() && noexcept {
    if (!backingAdmitted || !storage->settled || !storage->backing.output ||
        storage->owner->idle.output) { return false; }
    storage->owner->idle = std::exchange(storage->backing, {});
    return true;
  }

  bool MetalFrame::usesPublicationBacking() const noexcept { return storage->publication != nil; }

  const unsigned char* MetalFrame::finish() const {
    @autoreleasepool {
      if (storage->publicationSurface || !storage->retire()) { return nullptr; }
      id<MTLBuffer> destination = storage->publication ?: storage->backing.uploadReadback;
      return static_cast<const unsigned char*>(destination.contents);
    }
  }

  bool MetalFrame::finishSurface() const {
    @autoreleasepool { return storage->publicationSurface && storage->retire(); }
  }
}

extern "C" bool mondrian_ofx_metal_surface_layout(uint32_t width, uint32_t height,
                                                size_t* rowBytes, size_t* allocationBytes) {
  constexpr size_t pixelBytes = 4 * sizeof(float);
  static_assert(sizeof(size_t) >= sizeof(uint64_t));
  if (!width || !height || !rowBytes || !allocationBytes) {
    return false;
  }
  const size_t packed = size_t(width) * pixelBytes;
  const size_t stride = IOSurfaceAlignProperty(kIOSurfaceBytesPerRow, packed);
  if (stride < packed || height > SIZE_MAX / stride) { return false; }
  const size_t minimum = stride * height;
  const size_t allocation = IOSurfaceAlignProperty(kIOSurfaceAllocSize, minimum);
  if (allocation < minimum) { return false; }
  *rowBytes = stride;
  *allocationBytes = allocation;
  return true;
}

extern "C" void* mondrian_ofx_metal_surface_create(uint32_t width, uint32_t height,
                                                 size_t rowBytes, size_t allocationBytes) {
  size_t expectedRow = 0, expectedAllocation = 0;
  if (!mondrian_ofx_metal_surface_layout(width, height, &expectedRow, &expectedAllocation) ||
      rowBytes != expectedRow || allocationBytes != expectedAllocation) {
    return nullptr;
  }
  @autoreleasepool {
    auto* properties = @{
        (__bridge NSString*)kIOSurfaceWidth: @(width),
        (__bridge NSString*)kIOSurfaceHeight: @(height),
        (__bridge NSString*)kIOSurfaceBytesPerElement: @(4 * sizeof(float)),
        (__bridge NSString*)kIOSurfaceBytesPerRow: @(rowBytes),
        (__bridge NSString*)kIOSurfaceAllocSize: @(allocationBytes),
        (__bridge NSString*)kIOSurfacePixelFormat: @(kCVPixelFormatType_128RGBAFloat),
    };
    auto surface = IOSurfaceCreate((__bridge CFDictionaryRef)properties);
    if (!surface) { return nullptr; }
    if (IOSurfaceGetAllocSize(surface) != allocationBytes ||
        IOSurfaceGetBytesPerRow(surface) != rowBytes) {
      CFRelease(surface);
      return nullptr;
    }
    return surface;
  }
}

extern "C" void mondrian_ofx_metal_surface_release(void* surface) {
  CFRelease(static_cast<IOSurfaceRef>(surface));
}
