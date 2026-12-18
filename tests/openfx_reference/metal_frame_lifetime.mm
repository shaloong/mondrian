#include "metal_buffers.h"
#include "device_frame_layout.h"

#import <Metal/Metal.h>
#include <dispatch/dispatch.h>
#include <array>
#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <utility>
#include <vector>

using MondrianOpenFx::MetalFrame;

// Exercise the same unlinked, page-rounded backing used by the parent worker.
// Closing the descriptor leaves Metal's independent mapping alive through finish.
static bool checkPublicationBacking(const MondrianOpenFx::MetalQueue& nativeQueue,
                                    id<MTLCommandQueue> queue) {
  if (!queue.device.hasUnifiedMemory) { return true; }
  const size_t page = size_t(getpagesize());
  const size_t stride = page - 4;
  constexpr size_t rows = 3;
  const size_t logical = stride * rows;
  const size_t physical = page * rows;
  char name[32];
  std::snprintf(name, sizeof(name), "/mdr-metal-%d", getpid());
  const int fd = shm_open(name, O_CREAT | O_EXCL | O_RDWR, 0600);
  if (fd < 0) { return false; }
  if (shm_unlink(name) != 0 || ftruncate(fd, physical) != 0) { close(fd); return false; }
  auto* published = static_cast<unsigned char*>(
      mmap(nullptr, physical, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0));
  if (published == MAP_FAILED) { close(fd); return false; }
  std::memset(published, 0xa7, physical);
  std::vector<unsigned char> source(logical);
  for (size_t i = 0; i < logical; ++i) { source[i] = static_cast<unsigned char>(i % 251); }
  {
    MetalFrame mismatched(nativeQueue, source.data(), {stride, stride, 1}, fd);
    if (mismatched.usesPublicationBacking()) { close(fd); munmap(published, physical); return false; }
  }
  bool ok = false;
  {
    MetalFrame frame(nativeQueue, source.data(), {stride, stride, rows}, fd);
    close(fd);
    auto input = (__bridge id<MTLBuffer>)frame.source();
    auto output = (__bridge id<MTLBuffer>)frame.output();
    auto command = [queue commandBuffer];
    auto encoder = [command blitCommandEncoder];
    [encoder copyFromBuffer:input sourceOffset:0 toBuffer:output destinationOffset:0 size:logical];
    [encoder endEncoding];
    [command commit];
    const auto* readback = frame.finish();
    ok = frame.usesPublicationBacking() && readback && command.status == MTLCommandBufferStatusCompleted;
    for (size_t row = 0; ok && row < rows; ++row) {
      ok = std::memcmp(published + row * stride, source.data() + (rows - 1 - row) * stride, stride) == 0;
    }
    for (size_t i = logical; ok && i < physical; ++i) { ok = published[i] == 0xa7; }
  }
  munmap(published, physical);
  return ok;
}

// Hold the original Objective-C objects independently so a fresh
// allocation cannot pass the reuse test by recycling an address.
static bool checkRetainedBacking(const MondrianOpenFx::MetalQueue& nativeQueue,
                                 id<MTLCommandQueue> queue) {
  const std::array<unsigned char, 24> first{1, 2, 3, 4, 5, 6, 7, 8};
  auto next = first;
  next[0] = 0x39;
  const MondrianOpenFx::DeviceFrameLayout layout{12, 12, 2};
  const MondrianOpenFx::DeviceFrameLayout incompatible{16, 12, 1};
  __strong id<MTLBuffer> originalSource = nil;
  __strong id<MTLBuffer> originalOutput = nil;
  for (const auto* source : {first.data(), static_cast<const unsigned char*>(next.data())}) {
    MetalFrame frame(nativeQueue, source, layout, -1, true);
    auto input = (__bridge id<MTLBuffer>)frame.source();
    auto output = (__bridge id<MTLBuffer>)frame.output();
    if (nativeQueue.idleFrameBytes() || std::move(frame).retain()) { return false; }
    if (source == first.data()) {
      originalSource = input;
      originalOutput = output;
    } else if (input != originalSource || output != originalOutput) {
      return false;
    }
    auto command = [queue commandBuffer];
    auto copy = [command blitCommandEncoder];
    [copy copyFromBuffer:input sourceOffset:0 toBuffer:output destinationOffset:0 size:layout.outputBytes()];
    [copy endEncoding];
    [command commit];
    const auto* pixels = frame.finish();
    if (!pixels || std::memcmp(pixels, source + 12, 12) != 0 ||
        std::memcmp(pixels + 12, source, 12) != 0 ||
        !std::move(frame).retain() ||
        nativeQueue.idleFrameBytesFor(layout) != layout.metalBytes() ||
        nativeQueue.idleFrameBytesFor(incompatible)) { return false; }
  }
  {
    // A later action may use the already paid loan without keeping it again.
    MetalFrame transient(nativeQueue, next.data(), layout);
    if (transient.source() != (__bridge void*)originalSource ||
        !transient.finish() || std::move(transient).retain()) { return false; }
  }
  return nativeQueue.idleFrameBytes() == 0;
}

int main() {
  @autoreleasepool {
    MondrianOpenFx::MetalQueue nativeQueue;
    id<MTLCommandQueue> queue = (__bridge id<MTLCommandQueue>)nativeQueue.handle();
    if (!checkPublicationBacking(nativeQueue, queue)) {
      std::fputs("Metal publication backing failed ownership or extent checks\n", stderr);
      return 1;
    }
    if (!checkRetainedBacking(nativeQueue, queue)) {
      std::fputs("Metal device backing reuse or retirement failed\n", stderr);
      return 1;
    }
    id<MTLSharedEvent> gate = [queue.device newSharedEvent];
    if (!gate) {
      std::fputs("Metal device with shared events required\n", stderr);
      return 1;
    }
    constexpr std::array<float, 8> input{1, 2, 3, 4, 5, 6, 7, 8};
    constexpr size_t rowBytes = 4 * sizeof(float);
    // Metadata only. Each MTLBuffer has its own limit, including the shared
    // transfer buffer which must fit the larger of Source and Output.
    const size_t largestRow = queue.device.maxBufferLength & ~size_t(3);
    if (!nativeQueue.admitsFrame({largestRow, largestRow, 1}) ||
        nativeQueue.admitsFrame({largestRow + 4, rowBytes, 1}) ||
        nativeQueue.admitsFrame({rowBytes, largestRow + 4, 1})) {
      std::fputs("Metal frame admission disagrees with the selected device\n", stderr);
      return 1;
    }
    id<MTLCommandBuffer> render;
    {
      MetalFrame frame(nativeQueue, input.data(), {rowBytes, rowBytes, 2});
      // Finish the host initialization first so it cannot accidentally wait
      // for the gated render that follows.
      id<MTLCommandBuffer> initialized = [queue commandBuffer];
      [initialized commit];
      [initialized waitUntilCompleted];
      render = [queue commandBuffer];
      [render encodeWaitForEvent:gate value:1];
      id<MTLBlitCommandEncoder> encoder = [render blitCommandEncoder];
      [encoder copyFromBuffer:(__bridge id<MTLBuffer>)frame.source()
                 sourceOffset:0 toBuffer:(__bridge id<MTLBuffer>)frame.output()
            destinationOffset:0 size:sizeof(input)];
      [encoder endEncoding];
      [render commit];
      dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 250 * NSEC_PER_MSEC),
                     dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
        gate.signaledValue = 1;
      });
      // Model unwinding after native submission, before the normal readback.
    }
    const bool retired = render.status == MTLCommandBufferStatusCompleted;
    [render waitUntilCompleted];
    if (!retired) {
      std::fputs("Metal frame destruction preceded native queue retirement\n", stderr);
      return 1;
    }
    // Independent plugin submissions can write disjoint regions. Publication
    // must wait for a delayed tail even when the first bytes are already ready.
    constexpr size_t splitBytes = 64 * 1024;
    const std::array<unsigned char, splitBytes> splitInput{};
    MetalFrame split(nativeQueue, splitInput.data(), {splitBytes, splitBytes, 1});
    id<MTLBuffer> splitOutput = (__bridge id<MTLBuffer>)split.output();
    id<MTLCommandBuffer> head = [queue commandBuffer];
    id<MTLBlitCommandEncoder> headWrite = [head blitCommandEncoder];
    [headWrite fillBuffer:splitOutput range:NSMakeRange(0, 4) value:0x31];
    [headWrite endEncoding];
    [head commit];
    [head waitUntilCompleted];
    if (head.status != MTLCommandBufferStatusCompleted) { return 1; }

    id<MTLCommandBuffer> tail = [queue commandBuffer];
    [tail encodeWaitForEvent:gate value:2];
    id<MTLBlitCommandEncoder> tailWrite = [tail blitCommandEncoder];
    [tailWrite fillBuffer:splitOutput range:NSMakeRange(splitBytes - 4, 4) value:0x42];
    [tailWrite endEncoding];
    [tail commit];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 50 * NSEC_PER_MSEC),
                   dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
      gate.signaledValue = 2;
    });
    const auto* splitPixels = split.finish();
    if (!splitPixels || splitPixels[0] != 0x31 || splitPixels[splitBytes / 2] != 0xff ||
        splitPixels[splitBytes - 1] != 0x42) {
      std::fputs("Metal published before both plugin regions were visible\n", stderr);
      return 1;
    }
    // Copy the narrower part of each row on the actual device. The Source
    // pattern distinguishes both reversal points and unwritten Output bytes.
    constexpr std::array<unsigned char, 32> source{
      1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
      21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36
    };
    for (const size_t sourceStride : {size_t{8}, size_t{16}}) {
      const size_t outputStride = 24 - sourceStride;
      const MondrianOpenFx::DeviceFrameLayout layout{sourceStride, outputStride, 2};
      MetalFrame frame(nativeQueue, source.data(), layout);
      id<MTLBuffer> sourceBuffer = (__bridge id<MTLBuffer>)frame.source();
      id<MTLBuffer> outputBuffer = (__bridge id<MTLBuffer>)frame.output();
      if (sourceBuffer.length + outputBuffer.length != layout.metalBytes() ||
          outputBuffer.length != 2 * outputStride) {
        std::fputs("Metal mixed-depth allocation does not match the layout\n", stderr);
        return 1;
      }
      id<MTLCommandBuffer> command = [queue commandBuffer];
      id<MTLBlitCommandEncoder> blit = [command blitCommandEncoder];
      for (size_t row = 0; row < 2; ++row) {
        [blit copyFromBuffer:sourceBuffer sourceOffset:row * sourceStride
                   toBuffer:outputBuffer destinationOffset:row * outputStride size:8];
      }
      [blit endEncoding];
      [command commit];
      const auto* pixels = frame.finish();
      if (!pixels || command.status != MTLCommandBufferStatusCompleted) { return 1; }
      for (size_t row = 0; row < 2; ++row) {
        const auto* output = pixels + row * outputStride;
        if (std::memcmp(output, source.data() + (1 - row) * sourceStride, 8) != 0) {
          std::fputs("Metal mixed-depth readback used the wrong row layout\n", stderr);
          return 1;
        }
        for (size_t i = 8; i < outputStride; ++i) {
          if (output[i] != 0xff) { return 1; }
        }
      }
    }
    return 0;
  }
}
