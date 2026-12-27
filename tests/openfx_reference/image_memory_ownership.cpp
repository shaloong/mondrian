// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Test-only global allocation replacement around the actual HostSupport suite.
#include "ofxhPluginCache.h"
#include "ofxhImageEffectAPI.h"
#include "ofxhClip.h"
#include "host_descriptor.h"
#include "ofxMemory.h"
#include "frame_state.h"
#include "effect_instance.h"
#include "image_clip.h"
#include <algorithm>
#include <array>
#include <atomic>
#include <cstddef>
#include <cstdio>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <new>
#include <limits>
#include <stdexcept>
#include <thread>

namespace {
struct AllocationProbe {
  bool armed = false, fail_array = false, unexpected = false, fail_image_owner = false, fail_next_scalar = false;
  bool expect_registration = false, fail_registration = false, observe_retirement = false;
  void* owner = nullptr;
  void* payload = nullptr;
  void* registration = nullptr;
  unsigned scalar_allocations = 0, scalar_deletions = 0, array_calls = 0, array_failures = 0;
  unsigned scalar_failures = 0, array_deletions = 0, registration_deletions = 0;
  int live_owners = 0;
} probe;

void* allocateBytes(std::size_t bytes) {
  if (void* storage = std::malloc(bytes ? bytes : 1)) { return storage; }
  throw std::bad_alloc();
}
void releaseBytes(void* storage) noexcept {
  if (storage && (probe.armed || probe.observe_retirement)) {
    if (storage == probe.owner) {
      probe.owner = nullptr;
      ++probe.scalar_deletions;
      --probe.live_owners;
    } else if (storage == probe.payload) {
      probe.payload = nullptr;
      ++probe.array_deletions;
    } else if (storage == probe.registration) {
      probe.registration = nullptr;
      ++probe.registration_deletions;
    }
  }
  std::free(storage);
}
}

// Initialization, plugin Load/Describe/Create and all printing occur unarmed.
// The armed call is synchronous and has no plugin/DSP/thread callback; any
// allocation outside the Memory::Instance, its 257-byte array and the expected
// pool node fails the oracle. The separate image-fetch window fails only the
// first real FrameImage allocation, before a wrapper or property handle exists.
void* operator new(std::size_t bytes) {
  if (probe.armed && probe.fail_next_scalar) {
    probe.fail_next_scalar = false;
    ++probe.scalar_failures;
    throw std::bad_alloc();
  }
  if (probe.armed && probe.fail_image_owner) {
    probe.fail_image_owner = false;
    ++probe.scalar_failures;
    if (bytes != sizeof(MondrianOpenFx::FrameImage)) { probe.unexpected = true; }
    throw std::bad_alloc();
  }
  const bool registration = probe.armed && probe.expect_registration &&
      probe.scalar_allocations == 1 && probe.array_calls == 1;
  if (registration && probe.fail_registration) {
    ++probe.scalar_failures;
    throw std::bad_alloc();
  }
  void* storage = allocateBytes(bytes);
  if (probe.armed) {
    ++probe.scalar_allocations;
    if (registration) {
      probe.registration = storage;
    } else if (bytes == sizeof(OFX::Host::Memory::Instance) && probe.scalar_allocations == 1) {
      probe.owner = storage;
      ++probe.live_owners;
    } else {
      probe.unexpected = true;
    }
  }
  return storage;
}
void* operator new[](std::size_t bytes) {
  if (probe.armed) {
    ++probe.array_calls;
    if (bytes != 257) { probe.unexpected = true; }
    if (probe.fail_array) {
      probe.fail_array = false;
      ++probe.array_failures;
      throw std::bad_alloc();
    }
  }
  void* storage = allocateBytes(bytes);
  if (probe.armed) { probe.payload = storage; }
  return storage;
}
void operator delete(void* storage) noexcept { releaseBytes(storage); }
void operator delete(void* storage, std::size_t) noexcept { releaseBytes(storage); }
void operator delete[](void* storage) noexcept { releaseBytes(storage); }
void operator delete[](void* storage, std::size_t) noexcept { releaseBytes(storage); }

namespace {
bool failureCase(const OfxImageEffectSuiteV1& suite, OfxImageEffectHandle instance, const char* path) {
  // A real output variable may contain any previous value; never pass this
  // sentinel as an input handle or free it after a refused allocation.
  OfxImageMemoryHandle memory = reinterpret_cast<OfxImageMemoryHandle>(&probe);
  probe = {};
  probe.armed = true;
  probe.fail_array = true;
  OfxStatus status;
  try {
    status = suite.imageMemoryAlloc(instance, 257, &memory);
  } catch (...) {
    probe.armed = false;
    std::fprintf(stderr, "imageMemoryAlloc exception escaped for %s\n", path);
    return false;
  }
  probe.armed = false;
  const bool passed = status == kOfxStatErrMemory && !memory && !probe.unexpected &&
      probe.scalar_allocations == 1 && probe.scalar_deletions == 1 &&
      probe.array_calls == 1 && probe.array_failures == 1 && probe.live_owners == 0;
  std::printf("{\"path\":\"%s\",\"status\":%d,\"out_null\":%s,"
              "\"scalar_allocations\":%u,\"scalar_deletions\":%u,\"array_calls\":%u,"
              "\"array_failures\":%u,\"live_owners\":%d,\"unexpected\":%s,\"passed\":%s}\n",
              path, status, memory ? "false" : "true", probe.scalar_allocations,
              probe.scalar_deletions, probe.array_calls, probe.array_failures,
              probe.live_owners, probe.unexpected ? "true" : "false", passed ? "true" : "false");
  return passed;
}

bool descriptorRefusal(const OfxImageEffectSuiteV1& suite,
                       const OFX::Host::ImageEffect::Descriptor& descriptor, const char* path) {
  // This is a live Base from the actual Basic plugin, not a forged pointer.
  // Descriptor and instance handles share the Base type but not its contract.
  OfxImageMemoryHandle memory = reinterpret_cast<OfxImageMemoryHandle>(&probe);
  probe = {};
  probe.armed = true;
  OfxStatus status;
  try {
    status = suite.imageMemoryAlloc(descriptor.getHandle(), 257, &memory);
  } catch (...) {
    probe.armed = false;
    std::fprintf(stderr, "imageMemoryAlloc exception escaped for %s\n", path);
    return false;
  }
  probe.armed = false;
  const bool passed = status == kOfxStatErrBadHandle && !memory && !probe.unexpected &&
      probe.scalar_allocations == 0 && probe.scalar_deletions == 0 &&
      probe.array_calls == 0 && probe.array_failures == 0 && probe.live_owners == 0;
  std::printf("{\"path\":\"%s\",\"status\":%d,\"out_null\":%s,"
              "\"scalar_allocations\":%u,\"scalar_deletions\":%u,\"array_calls\":%u,"
              "\"array_failures\":%u,\"live_owners\":%d,\"unexpected\":%s,\"passed\":%s}\n",
              path, status, memory ? "false" : "true", probe.scalar_allocations,
              probe.scalar_deletions, probe.array_calls, probe.array_failures,
              probe.live_owners, probe.unexpected ? "true" : "false", passed ? "true" : "false");
  return passed;
}

bool memoryAllocationRecovery(const OfxImageEffectSuiteV1& suite,
                              OfxImageEffectHandle instance, const char* path) {
  OfxImageMemoryHandle memory = nullptr;
  probe = {};
  probe.armed = probe.expect_registration = true;
  OfxStatus status = kOfxStatFailed, freeStatus = kOfxStatFailed;
  bool aligned = false, nestedPreserved = false, relockPreserved = false, unmatchedUnlock = false;
  try {
    status = suite.imageMemoryAlloc(instance, 257, &memory);
    if (status == kOfxStatOK && memory) {
      unsigned char expected[257];
      for (size_t index = 0; index < sizeof(expected); ++index) {
        expected[index] = static_cast<unsigned char>(index);
      }
      void *first = nullptr, *second = nullptr, *third = nullptr;
      if (suite.imageMemoryLock(memory, &first) == kOfxStatOK && first) {
        aligned = reinterpret_cast<std::uintptr_t>(first) % 16 == 0;
        std::memcpy(first, expected, sizeof(expected));
        const bool nested = suite.imageMemoryLock(memory, &second) == kOfxStatOK && second == first;
        const bool unlockedNested = suite.imageMemoryUnlock(memory) == kOfxStatOK;
        nestedPreserved = nested && unlockedNested && std::memcmp(first, expected, sizeof(expected)) == 0;
        const bool unlocked = suite.imageMemoryUnlock(memory) == kOfxStatOK;
        unmatchedUnlock = unlocked && suite.imageMemoryUnlock(memory) == kOfxStatOK;
        if (suite.imageMemoryLock(memory, &third) == kOfxStatOK && third) {
          relockPreserved = std::memcmp(third, expected, sizeof(expected)) == 0 &&
              suite.imageMemoryUnlock(memory) == kOfxStatOK;
        }
      }
      freeStatus = suite.imageMemoryFree(memory);
    }
  } catch (...) {
    probe.armed = false;
    std::fprintf(stderr, "image memory recovery exception escaped for %s\n", path);
    return false;
  }
  probe.armed = false;
  const bool passed = status == kOfxStatOK && memory && freeStatus == kOfxStatOK &&
      aligned && nestedPreserved && relockPreserved && unmatchedUnlock && !probe.unexpected &&
      probe.scalar_allocations == 2 && probe.scalar_deletions == 1 &&
      probe.array_calls == 1 && probe.array_failures == 0 && probe.live_owners == 0 &&
      probe.array_deletions == 1 && probe.registration_deletions == 1;
  std::printf("{\"path\":\"%s\",\"status\":%d,\"out_nonnull\":%s,\"free_status\":%d,"
              "\"aligned\":%s,\"nested_preserved\":%s,\"relock_preserved\":%s,\"unmatched_unlock\":%s,"
              "\"scalar_allocations\":%u,\"scalar_deletions\":%u,\"array_calls\":%u,"
              "\"array_failures\":%u,\"live_owners\":%d,\"unexpected\":%s,\"passed\":%s}\n",
              path, status, memory ? "true" : "false", freeStatus,
              aligned ? "true" : "false", nestedPreserved ? "true" : "false",
              relockPreserved ? "true" : "false", unmatchedUnlock ? "true" : "false",
              probe.scalar_allocations, probe.scalar_deletions, probe.array_calls,
              probe.array_failures, probe.live_owners, probe.unexpected ? "true" : "false", passed ? "true" : "false");
  return passed;
}

bool imageMemoryRegistrationFailure(const OfxImageEffectSuiteV1& suite, OfxImageEffectHandle instance) {
  OfxImageMemoryHandle memory = nullptr;
  probe = {};
  probe.armed = probe.expect_registration = probe.fail_registration = true;
  const auto status = suite.imageMemoryAlloc(instance, 257, &memory);
  probe.armed = false;
  const bool passed = status == kOfxStatErrMemory && !memory && !probe.unexpected &&
      probe.scalar_allocations == 1 && probe.scalar_failures == 1 && probe.scalar_deletions == 1 &&
      probe.array_calls == 1 && probe.array_deletions == 1 && probe.live_owners == 0;
  std::printf("{\"path\":\"image-memory-registration-failure\",\"passed\":%s}\n",
      passed ? "true" : "false");
  if (memory) { suite.imageMemoryFree(memory); }
  return passed;
}

bool retainImageMemoryUntilHostRetires(const OfxImageEffectSuiteV1& suite, OfxImageEffectHandle instance) {
  OfxImageMemoryHandle memory = nullptr;
  probe = {};
  probe.armed = probe.expect_registration = true;
  const auto status = suite.imageMemoryAlloc(instance, 257, &memory);
  probe.armed = false;
  probe.observe_retirement = true;
  return status == kOfxStatOK && memory && !probe.unexpected &&
      probe.scalar_allocations == 2 && probe.array_calls == 1 && probe.live_owners == 1;
}

bool concurrentImageMemoryPins(MondrianOpenFx::Host& host, const OfxImageEffectSuiteV1& suite) {
  struct ObservedMemory : OFX::Host::Memory::Instance {
    unsigned pins() const { return _locked; }
  };
  static constexpr auto workers = MondrianOpenFx::ThreadSuite::maxWorkers;
  static constexpr unsigned pinsPerWorker = 8192;
  auto charge = host.imageMemoryPool().reserve(257);
  auto storage = std::make_unique<ObservedMemory>();
  auto* memory = storage.get();
  if (!memory->alloc(257)) { return false; }
  const auto handle = host.imageMemoryPool().adopt(std::move(charge), std::move(storage));
  if (!handle) { return false; }
  void* original = nullptr;
  if (suite.imageMemoryLock(handle, &original) != kOfxStatOK || !original) { return false; }
  auto& marker = *static_cast<unsigned char*>(original);
  marker = 0xa5;
  struct Batch {
    const OfxImageEffectSuiteV1& suite;
    OfxImageMemoryHandle handle;
    const void* original;
    bool acquire;
    std::atomic<unsigned> ready{0};
    std::array<bool, workers> passed{};
  } batch{suite, handle, original, true};
  auto run = [](unsigned index, unsigned width, void* argument) {
    auto& call = *static_cast<Batch*>(argument);
    call.ready.fetch_add(1);
    while (call.ready.load() != width) { std::this_thread::yield(); }
    bool passed = width == workers;
    for (unsigned i = 0; i < pinsPerWorker; ++i) {
      if (call.acquire) {
        void* actual = nullptr;
        if (call.suite.imageMemoryLock(call.handle, &actual) != kOfxStatOK ||
            actual != call.original || *static_cast<unsigned char*>(actual) != 0xa5) {
          passed = false;
        }
      } else if (call.suite.imageMemoryUnlock(call.handle) != kOfxStatOK) {
        passed = false;
      }
    }
    call.passed[index] = passed;
  };
  MondrianOpenFx::ThreadSuite pool(workers);
  const auto execute = [&] {
    batch.ready = 0;
    batch.passed.fill(false);
    return pool.run(run, workers, &batch) == kOfxStatOK &&
        std::all_of(batch.passed.begin(), batch.passed.end(), [](bool passed) { return passed; });
  };
  const bool acquired = execute() && memory->pins() == 1 + workers * pinsPerWorker;
  batch.acquire = false;
  const bool released = execute() && memory->pins() == 1;
  const bool balanced = acquired && released && marker == 0xa5 &&
      suite.imageMemoryUnlock(handle) == kOfxStatOK &&
      suite.imageMemoryUnlock(handle) == kOfxStatOK && memory->pins() == 0;
  const bool passed = suite.imageMemoryFree(handle) == kOfxStatOK && balanced;
  std::printf("{\"path\":\"concurrent-image-memory-pins\",\"passed\":%s}\n", passed ? "true" : "false");
  return passed;
}

bool imageFetchFailureAndRecovery(const OfxImageEffectSuiteV1& suite,
                                  MondrianOpenFx::FilterClipInstance& clip,
                                  MondrianOpenFx::FrameState& frame, const char* path) {
  unsigned char sourceBefore[sizeof(OfxRGBAColourF)], outputBefore[sizeof(OfxRGBAColourF)];
  std::memcpy(sourceBefore, frame.input, sizeof(sourceBefore));
  std::memcpy(outputBefore, frame.output, sizeof(outputBefore));
  // A sentinel is an output value only; it is never submitted as a handle.
  OfxPropertySetHandle image = reinterpret_cast<OfxPropertySetHandle>(&probe);
  OfxStatus status;
  struct FailureWindow {
    FailureWindow() { probe = {}; probe.armed = probe.fail_image_owner = true; }
    ~FailureWindow() { probe.armed = false; }
  };
  try {
    const FailureWindow armed;
    status = suite.clipGetImage(clip.getHandle(), frame.info.frame, nullptr, &image);
  } catch (...) {
    std::fprintf(stderr, "clipGetImage exception escaped for %s\n", path);
    return false;
  }
  const bool outNull = image == nullptr;
  const size_t handlesAfterFailure = frame.imageHandles.load();
  const bool pixelsUnchanged = std::memcmp(sourceBefore, frame.input, sizeof(sourceBefore)) == 0 &&
      std::memcmp(outputBefore, frame.output, sizeof(outputBefore)) == 0;
  const bool refused = status == kOfxStatErrMemory && outNull && !probe.unexpected &&
      probe.scalar_failures == 1 && probe.scalar_allocations == 0 &&
      probe.array_calls == 0 && probe.live_owners == 0 && handlesAfterFailure == 0 &&
      !clip.outputFetched() && pixelsUnchanged;

  // The same actual clip and raster remain usable after the failed allocation.
  // This succeeds even on the old wrong-status implementation, independently
  // of the ErrMemory assertion above; no retry of the injected failure occurs.
  image = nullptr;
  const OfxStatus fetchStatus = suite.clipGetImage(clip.getHandle(), frame.info.frame, nullptr, &image);
  const bool fetched = fetchStatus == kOfxStatOK && image && frame.imageHandles.load() == 1;
  const OfxStatus releaseStatus = image ? suite.clipReleaseImage(image) : kOfxStatFailed;
  const OfxRGBAColourF transparent{0, 0, 0, 0};
  const bool sourceUnchanged = std::memcmp(sourceBefore, frame.input, sizeof(sourceBefore)) == 0;
  const bool outputCorrect = clip.isOutput() ?
      std::memcmp(&transparent, frame.output, sizeof(transparent)) == 0 :
      std::memcmp(outputBefore, frame.output, sizeof(outputBefore)) == 0;
  const bool recovered = fetched && releaseStatus == kOfxStatOK && frame.imageHandles.load() == 0 &&
      sourceUnchanged && outputCorrect && !frame.invalidImageLifetime;
  const bool passed = refused && recovered;
  std::printf("{\"path\":\"%s\",\"status\":%d,\"out_null\":%s,"
              "\"scalar_failures\":%u,\"scalar_allocations\":%u,\"image_handles_after_failure\":%zu,"
              "\"pixels_unchanged\":%s,\"recovered\":%s,\"passed\":%s}\n",
              path, status, outNull ? "true" : "false", probe.scalar_failures,
              probe.scalar_allocations, handlesAfterFailure, pixelsUnchanged ? "true" : "false",
              recovered ? "true" : "false", passed ? "true" : "false");
  return passed;
}

bool clipDescriptorRefusal(const OfxImageEffectSuiteV1& suite,
                           const OFX::Host::ImageEffect::ClipDescriptor& descriptor,
                           const MondrianOpenFx::FilterClipInstance& clip,
                           MondrianOpenFx::FrameState& frame, bool imageQuery, const char* path) {
  unsigned char sourceBefore[sizeof(OfxRGBAColourF)], outputBefore[sizeof(OfxRGBAColourF)];
  std::memcpy(sourceBefore, frame.input, sizeof(sourceBefore));
  std::memcpy(outputBefore, frame.output, sizeof(outputBefore));
  const size_t handlesBefore = frame.imageHandles.load();
  const bool fetchedBefore = clip.outputFetched();
  const bool invalidBefore = frame.invalidImageLifetime;
  // These are real Basic ClipBase objects of the wrong kind. Only the image
  // output starts with a sentinel; it is never submitted as an input handle.
  OfxPropertySetHandle image = reinterpret_cast<OfxPropertySetHandle>(&probe);
  OfxRectD bounds{11, 13, 17, 19};
  probe = {};
  probe.armed = true;
  OfxStatus status;
  try {
    status = imageQuery ?
        suite.clipGetImage(descriptor.getHandle(), frame.info.frame, nullptr, &image) :
        suite.clipGetRegionOfDefinition(descriptor.getHandle(), frame.info.frame, &bounds);
  } catch (...) {
    probe.armed = false;
    std::fprintf(stderr, "clip descriptor query exception escaped for %s\n", path);
    return false;
  }
  probe.armed = false;
  const bool outNull = image == nullptr;
  const bool boundsZero = bounds.x1 == 0 && bounds.y1 == 0 && bounds.x2 == 0 && bounds.y2 == 0;
  const size_t handlesAfter = frame.imageHandles.load();
  const bool pixelsUnchanged = std::memcmp(sourceBefore, frame.input, sizeof(sourceBefore)) == 0 &&
      std::memcmp(outputBefore, frame.output, sizeof(outputBefore)) == 0;
  const bool fetchedUnchanged = clip.outputFetched() == fetchedBefore;
  const bool lifetimeUnchanged = frame.invalidImageLifetime == invalidBefore;
  const bool passed = status == kOfxStatErrBadHandle && (imageQuery ? outNull : boundsZero) &&
      !probe.unexpected && probe.scalar_allocations == 0 && probe.scalar_deletions == 0 &&
      probe.array_calls == 0 && probe.array_failures == 0 && probe.scalar_failures == 0 &&
      probe.live_owners == 0 && handlesBefore == 0 && handlesAfter == 0 && pixelsUnchanged &&
      fetchedUnchanged && !invalidBefore && lifetimeUnchanged;
  std::printf("{\"path\":\"%s\",\"status\":%d,\"out_null\":%s,\"bounds_zero\":%s,"
              "\"scalar_allocations\":%u,\"scalar_deletions\":%u,\"array_calls\":%u,"
              "\"array_failures\":%u,\"scalar_failures\":%u,\"live_owners\":%d,\"unexpected\":%s,"
              "\"image_handles_before\":%zu,\"image_handles_after\":%zu,\"pixels_unchanged\":%s,"
              "\"output_fetched_unchanged\":%s,\"invalid_lifetime_unchanged\":%s,\"passed\":%s}\n",
              path, status, outNull ? "true" : "false", boundsZero ? "true" : "false",
              probe.scalar_allocations, probe.scalar_deletions, probe.array_calls,
              probe.array_failures, probe.scalar_failures, probe.live_owners,
              probe.unexpected ? "true" : "false", handlesBefore, handlesAfter,
              pixelsUnchanged ? "true" : "false", fetchedUnchanged ? "true" : "false",
              lifetimeUnchanged ? "true" : "false", passed ? "true" : "false");
  std::fflush(stdout);
  return passed;
}

bool clipHandleDescriptorRefusal(const OfxImageEffectSuiteV1& suite,
                                 const OFX::Host::ImageEffect::Descriptor& descriptor,
                                 const MondrianOpenFx::FilterClipInstance& output,
                                 const MondrianOpenFx::FrameState& frame,
                                 const char* name, const char* path) {
  unsigned char sourceBefore[sizeof(OfxRGBAColourF)], outputBefore[sizeof(OfxRGBAColourF)];
  std::memcpy(sourceBefore, frame.input, sizeof(sourceBefore));
  std::memcpy(outputBefore, frame.output, sizeof(outputBefore));
  const size_t handlesBefore = frame.imageHandles.load();
  const bool fetchedBefore = output.outputFetched();
  const bool invalidBefore = frame.invalidImageLifetime;
  // The input is a live effect Descriptor, never an arbitrary pointer. Only
  // the two output variables contain sentinels; no sentinel is used as input.
  OfxImageClipHandle clip = reinterpret_cast<OfxImageClipHandle>(&probe);
  OfxPropertySetHandle properties = reinterpret_cast<OfxPropertySetHandle>(&probe);
  probe = {};
  probe.armed = true;
  OfxStatus status;
  try {
    status = suite.clipGetHandle(descriptor.getHandle(), name, &clip, &properties);
  } catch (...) {
    probe.armed = false;
    std::fprintf(stderr, "clipGetHandle exception escaped for %s\n", path);
    return false;
  }
  probe.armed = false;
  const size_t handlesAfter = frame.imageHandles.load();
  const bool pixelsUnchanged = std::memcmp(sourceBefore, frame.input, sizeof(sourceBefore)) == 0 &&
      std::memcmp(outputBefore, frame.output, sizeof(outputBefore)) == 0;
  const bool fetchedUnchanged = output.outputFetched() == fetchedBefore;
  const bool lifetimeUnchanged = frame.invalidImageLifetime == invalidBefore;
  const bool passed = status == kOfxStatErrBadHandle && !clip && !properties &&
      !probe.unexpected && probe.scalar_allocations == 0 && probe.scalar_deletions == 0 &&
      probe.array_calls == 0 && probe.array_failures == 0 && probe.scalar_failures == 0 &&
      probe.live_owners == 0 && handlesBefore == 0 && handlesAfter == 0 && pixelsUnchanged &&
      fetchedUnchanged && !invalidBefore && lifetimeUnchanged;
  std::printf("{\"path\":\"%s\",\"status\":%d,\"clip_null\":%s,\"properties_null\":%s,"
              "\"scalar_allocations\":%u,\"scalar_deletions\":%u,\"array_calls\":%u,"
              "\"array_failures\":%u,\"scalar_failures\":%u,\"live_owners\":%d,\"unexpected\":%s,"
              "\"image_handles_before\":%zu,\"image_handles_after\":%zu,\"pixels_unchanged\":%s,"
              "\"output_fetched_unchanged\":%s,\"invalid_lifetime_unchanged\":%s,\"passed\":%s}\n",
              path, status, clip ? "false" : "true", properties ? "false" : "true",
              probe.scalar_allocations, probe.scalar_deletions, probe.array_calls,
              probe.array_failures, probe.scalar_failures, probe.live_owners,
              probe.unexpected ? "true" : "false", handlesBefore, handlesAfter,
              pixelsUnchanged ? "true" : "false", fetchedUnchanged ? "true" : "false",
              lifetimeUnchanged ? "true" : "false", passed ? "true" : "false");
  std::fflush(stdout);
  return passed;
}
bool clipInstanceRecovery(const OfxImageEffectSuiteV1& suite, OfxImageEffectHandle instance,
                          const OFX::Host::ImageEffect::ClipDescriptor& descriptor,
                          MondrianOpenFx::FilterClipInstance& clip,
                          MondrianOpenFx::FrameState& frame, const char* name, const char* path) {
  // The normal image fetch is deliberately unarmed: constructing its real
  // FrameImage and property set is expected to allocate, unlike a refusal.
  unsigned char sourceBefore[sizeof(OfxRGBAColourF)], outputBefore[sizeof(OfxRGBAColourF)];
  std::memcpy(sourceBefore, frame.input, sizeof(sourceBefore));
  std::memcpy(outputBefore, frame.output, sizeof(outputBefore));
  OfxImageClipHandle handle = nullptr;
  OfxPropertySetHandle properties = nullptr, image = nullptr;
  const auto handleStatus = suite.clipGetHandle(instance, name, &handle, &properties);
  const bool exactHandle = handleStatus == kOfxStatOK && handle == clip.getHandle() &&
      handle != descriptor.getHandle() && properties == clip.getPropHandle();
  OfxRectD bounds{11, 13, 17, 19};
  const auto rodStatus = suite.clipGetRegionOfDefinition(handle, frame.info.frame, &bounds);
  const bool exactBounds = bounds.x1 == 0 && bounds.y1 == 0 && bounds.x2 == 1 && bounds.y2 == 1;
  const auto fetchStatus = suite.clipGetImage(handle, frame.info.frame, nullptr, &image);
  const size_t handlesFetched = frame.imageHandles.load();
  const auto releaseStatus = image ? suite.clipReleaseImage(image) : kOfxStatFailed;
  const size_t handlesAfter = frame.imageHandles.load();
  const OfxRGBAColourF transparent{0, 0, 0, 0};
  const bool pixelsCorrect = std::memcmp(sourceBefore, frame.input, sizeof(sourceBefore)) == 0 &&
      (clip.isOutput() ? std::memcmp(&transparent, frame.output, sizeof(transparent)) == 0 :
                        std::memcmp(outputBefore, frame.output, sizeof(outputBefore)) == 0);
  const bool passed = !probe.armed && exactHandle && rodStatus == kOfxStatOK && exactBounds &&
      fetchStatus == kOfxStatOK && image && handlesFetched == 1 && releaseStatus == kOfxStatOK &&
      handlesAfter == 0 && pixelsCorrect && !frame.invalidImageLifetime;
  std::printf("{\"path\":\"%s\",\"handle_status\":%d,\"exact_handle\":%s,"
              "\"rod_status\":%d,\"exact_bounds\":%s,\"fetch_status\":%d,\"out_nonnull\":%s,"
              "\"image_handles_fetched\":%zu,\"release_status\":%d,\"image_handles_after\":%zu,"
              "\"pixels_correct\":%s,\"passed\":%s}\n",
              path, handleStatus, exactHandle ? "true" : "false", rodStatus,
              exactBounds ? "true" : "false", fetchStatus, image ? "true" : "false",
              handlesFetched, releaseStatus, handlesAfter, pixelsCorrect ? "true" : "false",
              passed ? "true" : "false");
  return passed;
}

bool sourceRodAbsenceAndFailure(const OfxImageEffectSuiteV1& suite,
                                MondrianOpenFx::FilterClipInstance& source,
                                MondrianOpenFx::FrameState& frame) {
  struct GeometryProbe {
    OfxStatus status = kOfxStatOK;
    double par;
    mutable unsigned geometryCalls = 0;
    mutable unsigned pixelCalls = 0;
  } probe{ kOfxStatOK, frame.info.pixel_aspect_ratio };
  const MondrianOpenFxSourceProvider provider{&probe,
      [](const void* context, double, int, int, MondrianOpenFxSourceFrame*, size_t*) noexcept {
        ++static_cast<const GeometryProbe*>(context)->pixelCalls;
        return kOfxStatFailed;
      }, [](const void* context, double time, MondrianOpenFxSourceGeometry* geometry) noexcept {
        const auto& state = *static_cast<const GeometryProbe*>(context);
        ++state.geometryCalls;
        if (state.status == kOfxStatOK) {
          *geometry = {time, 0, 0, 0, 0, state.par, {0, 0, 0, 0}};
        }
        return state.status;
      }, nullptr};
  const auto* previous = frame.sourceProvider;
  frame.sourceProvider = &provider;
  bool passed = true;
  for (const double time : {frame.info.first_frame - .25, frame.info.last_frame + .25}) {
    probe.geometryCalls = 0;
    OfxRectD rod{11, 13, 17, 19};
    const auto status = suite.clipGetRegionOfDefinition(source.getHandle(), time, &rod);
    OfxPropertySetHandle image = nullptr;
    const auto imageStatus = suite.clipGetImage(source.getHandle(), time, nullptr, &image);
    passed &= status == kOfxStatOK && rod.x1 == 0 && rod.y1 == 0 && rod.x2 == 0 && rod.y2 == 0 &&
        imageStatus == kOfxStatFailed && !image && probe.geometryCalls == 1;
  }
  // The original provider can refuse either side of a nominal FrameRange.
  for (const auto status : {kOfxStatFailed, kOfxStatErrMemory}) {
    probe.status = status;
    for (const double time : {frame.info.last_frame + .25,
         (frame.info.first_frame + frame.info.last_frame) / 2}) {
      probe.geometryCalls = 0;
      OfxRectD rod{11, 13, 17, 19};
      passed &= suite.clipGetRegionOfDefinition(source.getHandle(), time, &rod) == status;
      passed &= probe.geometryCalls == 1 && rod.x1 == 0 && rod.y1 == 0 && rod.x2 == 0 && rod.y2 == 0;
    }
  }
  probe.geometryCalls = 0;
  OfxRectD rod{11, 13, 17, 19};
  passed &= suite.clipGetRegionOfDefinition(source.getHandle(),
      std::numeric_limits<double>::infinity(), &rod) == kOfxStatFailed;
  passed &= probe.geometryCalls == 0 && probe.pixelCalls == 0 &&
      rod.x1 == 0 && rod.y1 == 0 && rod.x2 == 0 && rod.y2 == 0;
  frame.sourceProvider = previous;
  passed &= frame.imageHandles == 0 && !frame.invalidImageLifetime;
  std::printf("{\"path\":\"source-rod-absence-and-failure\",\"passed\":%s}\n", passed ? "true" : "false");
  return passed;
}

bool generalMemoryOwnership(MondrianOpenFx::Host& host, OfxImageEffectHandle instance,
                            OfxImageEffectHandle descriptor) {
  const auto* abi = host.getHandle();
  const auto* suite = static_cast<const OfxMemorySuiteV1*>(
      abi->fetchSuite(abi->host, kOfxMemorySuite, 1));
  if (!suite || abi->fetchSuite(abi->host, kOfxMemorySuite, 2)) {
    return false;
  }
  const auto nullStatus = suite->memoryFree(nullptr);
  bool passed = nullStatus == kOfxStatErrBadHandle;
  for (auto* owner : {static_cast<void*>(nullptr), static_cast<void*>(instance)}) {
    constexpr std::size_t size = 257;
    void* memory = nullptr;
    const auto status = suite->memoryAlloc(owner, size, &memory);
    if (status != kOfxStatOK || !memory) {
      return false;
    }
    passed &= reinterpret_cast<std::uintptr_t>(memory) % alignof(std::max_align_t) == 0;
    std::memset(memory, 0x5a, size);
    passed &= suite->memoryFree(memory) == kOfxStatOK;
  }
  int untouched = 0;
  void* refused = &untouched;
  const auto descriptorStatus = suite->memoryAlloc(descriptor, 257, &refused);
  passed &= descriptorStatus == kOfxStatErrBadHandle && !refused;
  if (descriptorStatus == kOfxStatOK) {
    suite->memoryFree(refused);
  }

  refused = &untouched;
  probe = {};
  probe.fail_next_scalar = probe.armed = true;
  const auto refusedStatus = suite->memoryAlloc(instance, 257, &refused);
  probe.armed = false;
  passed &= refusedStatus == kOfxStatErrMemory && !refused && probe.scalar_failures == 1 &&
      probe.scalar_allocations == 0 && !probe.unexpected;

  // Allocation and release may run on different SDK callback threads.
  void* zero = nullptr;
  const auto zeroStatus = suite->memoryAlloc(nullptr, 0, &zero);
  if (zeroStatus == kOfxStatOK && zero) {
    struct Release {
      const OfxMemorySuiteV1* suite;
      void* address;
      OfxStatus status;
    } release{suite, zero, kOfxStatFailed};
    const auto threadStatus = host.multiThread(
        [](unsigned, unsigned, void* arg) {
          auto& release = *static_cast<Release*>(arg);
          release.status = release.suite->memoryFree(release.address);
        }, 1, &release);
    passed &= threadStatus == kOfxStatOK && release.status == kOfxStatOK;
  } else {
    passed = false;
  }
  // The actual Host outlives this function and the plugin. Sanitizer runs
  // verify that it reclaims the intentionally outstanding valid block.
  void* retained = nullptr;
  passed &= suite->memoryAlloc(instance, 257, &retained) == kOfxStatOK && retained;
  std::printf("{\"path\":\"general-memory\",\"empty_release\":%d,\"passed\":%s}\n",
      nullStatus, passed ? "true" : "false");
  return passed;
}

bool sharedSuiteBudget(MondrianOpenFx::Host& host, const OfxImageEffectSuiteV1& image,
                       OfxImageEffectHandle instance) {
  const auto* general = static_cast<const OfxMemorySuiteV1*>(host.fetchSuite(kOfxMemorySuite, 1));
  if (!general) { return false; }
  auto& budget = host.suiteMemoryBudget();
  const auto before = budget.used();
  constexpr size_t payload = 257;
  void* buffer = nullptr;
  OfxImageMemoryHandle imageHandle = nullptr;

  const bool generalAllocated =
      general->memoryAlloc(instance, payload, &buffer) == kOfxStatOK && buffer;
  const auto generalBytes = budget.used() - before;
  const bool generalFreed = buffer && general->memoryFree(buffer) == kOfxStatOK;
  buffer = nullptr;
  const bool generalBalanced = budget.used() == before;
  const bool imageAllocated =
      image.imageMemoryAlloc(instance, payload, &imageHandle) == kOfxStatOK && imageHandle;
  const auto imageBytes = budget.used() - before;
  const bool imageFreed = imageHandle && image.imageMemoryFree(imageHandle) == kOfxStatOK;
  imageHandle = nullptr;
  if (!generalAllocated || !generalFreed || !imageAllocated || !imageFreed ||
      !generalBalanced || budget.used() != before || generalBytes <= payload ||
      imageBytes <= payload + sizeof(OFX::Host::Memory::Instance)) {
    return false;
  }

  // Meter the STL node size on the current platform. Both allocations fit
  // individually. Their combined requirement exceeds the common limit by one.
  if (!budget.setLimit(before + generalBytes + imageBytes - 1)) { return false; }
  const bool admittedGeneral = general->memoryAlloc(instance, payload, &buffer) == kOfxStatOK;
  const bool refusedImage = image.imageMemoryAlloc(instance, payload, &imageHandle) == kOfxStatErrMemory;
  bool passed = admittedGeneral && buffer && refusedImage && !imageHandle &&
      budget.used() == before + generalBytes;
  if (imageHandle) { image.imageMemoryFree(imageHandle); }
  if (buffer) { passed &= general->memoryFree(buffer) == kOfxStatOK; }
  imageHandle = nullptr;
  buffer = nullptr;
  passed &= budget.used() == before;

  const bool admittedImage = image.imageMemoryAlloc(instance, payload, &imageHandle) == kOfxStatOK;
  const bool refusedGeneral = general->memoryAlloc(instance, payload, &buffer) == kOfxStatErrMemory;
  passed &= admittedImage && imageHandle && refusedGeneral && !buffer &&
      budget.used() == before + imageBytes;
  passed &= !budget.setLimit(before);
  if (buffer) { general->memoryFree(buffer); }
  if (imageHandle) { passed &= image.imageMemoryFree(imageHandle) == kOfxStatOK; }
  passed &= budget.used() == before;

  // A grant is an exact high-water mark shared by both suites. Rejected
  // growth must not leave a charge or invalidate the first allocation.
  struct Grant {
    size_t ceiling;
    mutable size_t approved = 0;
    mutable size_t refused = 0;
    static bool acquire(const void* context, size_t total) noexcept {
      const auto& grant = *static_cast<const Grant*>(context);
      if (total > grant.ceiling) {
        grant.refused = total;
        return false;
      }
      grant.approved = total;
      return true;
    }
  } grant{before + generalBytes + imageBytes - 1};
  buffer = nullptr;
  imageHandle = nullptr;
  const auto combined = before + generalBytes + imageBytes;
  {
    OFX::Host::Memory::SuiteBudget::GrantScope scope(budget, &grant, Grant::acquire);
    passed &= general->memoryAlloc(instance, payload, &buffer) == kOfxStatOK && buffer;
    passed &= grant.approved == before + generalBytes;
    passed &= image.imageMemoryAlloc(instance, payload, &imageHandle) == kOfxStatErrMemory;
    passed &= !imageHandle && grant.refused == combined && budget.used() == before + generalBytes;
    // A successful retry can use existing credit, including the charge from
    // the refused transaction that was rolled back before this call.
    grant.ceiling = combined;
    passed &= image.imageMemoryAlloc(instance, payload, &imageHandle) == kOfxStatOK && imageHandle;
    passed &= grant.approved == combined && budget.used() == combined;
    if (imageHandle) { passed &= image.imageMemoryFree(imageHandle) == kOfxStatOK; }
  }
  imageHandle = nullptr;
  grant.approved = 0;
  passed &= image.imageMemoryAlloc(instance, payload, &imageHandle) == kOfxStatErrMemory;
  passed &= !imageHandle && grant.approved == 0 && budget.used() == before + generalBytes;
  if (imageHandle) { image.imageMemoryFree(imageHandle); }
  if (buffer) { passed &= general->memoryFree(buffer) == kOfxStatOK; }
  passed &= budget.used() == before;

  // An idle action can spend a pre-authorized ceiling. Its completion must
  // return the effective ceiling and remove the credit it did not spend.
  buffer = nullptr;
  imageHandle = nullptr;
  size_t settled = 0;
  passed &= budget.setLimit(combined);
  passed &= general->memoryAlloc(instance, payload, &buffer) == kOfxStatOK && buffer;
  passed &= budget.settleLimit(settled) && settled == before + generalBytes;
  passed &= image.imageMemoryAlloc(instance, payload, &imageHandle) == kOfxStatErrMemory &&
      !imageHandle;
  if (imageHandle) { image.imageMemoryFree(imageHandle); }
  if (buffer) { passed &= general->memoryFree(buffer) == kOfxStatOK; }
  passed &= budget.settleLimit(settled) && settled == before;
  passed &= budget.setLimit(std::numeric_limits<size_t>::max());
  std::printf("{\"path\":\"shared-suite-budget\",\"passed\":%s}\n",
      passed ? "true" : "false");
  return passed;
}

bool effectDispatchOwnership(const OfxImageEffectSuiteV1& suite,
                             OFX::Host::ImageEffect::ImageEffectPlugin& plugin,
                             const OFX::Host::ImageEffect::Descriptor& context,
                             const OFX::Host::ImageEffect::Instance& instance) {
  // A live SDK descriptor constructed outside Host::makeDescriptor has
  // a well-formed Base address but was never issued by this host.
  OFX::Host::ImageEffect::Descriptor unregistered(context, &plugin);
  auto* handle = unregistered.getHandle();
  OfxPropertySetHandle properties = nullptr;
  OfxParamSetHandle parameters = nullptr;
  bool passed = true;
  for (auto* owned : {plugin.getDescriptor().getHandle(), context.getHandle(), instance.getHandle()}) {
    passed &= suite.getPropertySet(owned, &properties) == kOfxStatOK && properties;
    passed &= suite.getParamSet(owned, &parameters) == kOfxStatOK && parameters;
  }
  passed &= suite.getPropertySet(handle, &properties) == kOfxStatErrBadHandle && !properties;
  passed &= suite.getParamSet(handle, &parameters) == kOfxStatErrBadHandle && !parameters;
  passed &= suite.clipDefine(handle, "Unregistered", &properties) == kOfxStatErrBadHandle &&
      !properties && unregistered.getClips().empty();
  std::printf("{\"path\":\"effect-dispatch-ownership\",\"passed\":%s}\n",
      passed ? "true" : "false");
  return passed;
}

int exercise(MondrianOpenFx::Host& host, const char* binaryPath, const char* bundlePath) {
  OFX::Host::ImageEffect::PluginCache images(host);
  OFX::Host::PluginCache plugins;
  images.registerInCache(plugins);
  OFX::Host::PluginBinary binary(binaryPath, bundlePath, &plugins);
  if (binary.isInvalid() || binary.getNPlugins() != 1) {
    throw std::runtime_error("expected the single pinned official Basic plugin");
  }
  auto* plugin = dynamic_cast<OFX::Host::ImageEffect::ImageEffectPlugin*>(&binary.getPlugin(0));
  if (!plugin || plugin->getIdentifier() != "uk.co.thefoundry.BasicGainPlugin") {
    throw std::runtime_error("unexpected plugin class");
  }
  MondrianOpenFx::FrameState frame;
  frame.info.render_scale[0] = frame.info.render_scale[1] = 1;
  frame.info.width = frame.info.height = 1;
  frame.info.frame_rate = 24.0;
  frame.info.last_frame = frame.info.pixel_aspect_ratio = 1.0;
  std::unique_ptr<OFX::Host::ImageEffect::Instance> instance(
      plugin->createInstance(kOfxImageEffectContextFilter, &frame));
  if (!instance || instance->createInstanceAction() != kOfxStatOK) {
    throw std::runtime_error("actual Basic instance creation failed");
  }
  const auto* suite = static_cast<const OfxImageEffectSuiteV1*>(host.fetchSuite(kOfxImageEffectSuite, 1));
  if (!suite) { throw std::runtime_error("image suite unavailable"); }
  const bool hostPassed = failureCase(*suite, nullptr, "host");
  const bool instancePassed = failureCase(*suite, instance->getHandle(), "instance");
  if (!instance->getClipPreferences()) { throw std::runtime_error("actual Basic clip preferences failed"); }
  auto* source = dynamic_cast<MondrianOpenFx::FilterClipInstance*>(instance->getClip("Source"));
  auto* output = dynamic_cast<MondrianOpenFx::FilterClipInstance*>(instance->getClip("Output"));
  if (!source || !output) { throw std::runtime_error("actual Basic Source/Output clips missing"); }
  const OfxRGBAColourF inputPixel{-0.25f, 2.5f, 0.125f, 0.5f};
  OfxRGBAColourF outputPixel{3.0f, -1.0f, 0.75f, 0.25f};
  frame.input = &inputPixel;
  frame.pixelCount = 1;
  if (!frame.bindOutputTarget(&outputPixel, sizeof(outputPixel))) {
    throw std::runtime_error("ownership fixture could not bind Output storage");
  }
  // This test manually binds the complete 1x1 Render image instead of entering
  // render.cpp, so provide the same resolved Output-domain facts explicitly.
  frame.outputCanonicalRod = {0,0,1,1};
  frame.outputPixelRod = {0,0,1,1};
  frame.outputRenderWindow = frame.outputPixelRod;
  frame.outputPixelCount = 1;
  frame.outputRodReady = true;
  const MondrianOpenFx::FrameBorrow borrowed(frame);
  const MondrianOpenFx::ImageAccess imagesAvailable(frame, true, true);
  const bool sourcePassed = imageFetchFailureAndRecovery(*suite, *source, frame, "source-image");
  const bool outputPassed = imageFetchFailureAndRecovery(*suite, *output, frame, "output-image");
  auto* context = plugin->getContext(kOfxImageEffectContextFilter);
  if (!context || context == &plugin->getDescriptor()) {
    throw std::runtime_error("actual Basic root/context descriptors are missing or aliased");
  }
  std::fflush(stdout); // Preserve the original four controls if the old invalid cast crashes.
  const bool rootRefused = descriptorRefusal(*suite, plugin->getDescriptor(), "root-descriptor");
  const bool contextRefused = descriptorRefusal(*suite, *context, "filter-descriptor");
  const bool hostRecovered = memoryAllocationRecovery(*suite, nullptr, "host-recovery");
  const bool instanceRecovered = memoryAllocationRecovery(*suite, instance->getHandle(), "instance-recovery");
  const bool concurrentPins = concurrentImageMemoryPins(host, *suite);
  const bool registrationFailure = imageMemoryRegistrationFailure(*suite, instance->getHandle());
  // The original eight controls and their output remain intact before any
  // wrong-kind Clip query reaches the old unchecked virtual dispatch.
  std::fflush(stdout);
  const auto& clips = context->getClips();
  const auto* sourceDescriptor = clips.at("Source");
  const auto* outputDescriptor = clips.at("Output");
  if (!sourceDescriptor || !outputDescriptor || sourceDescriptor == outputDescriptor ||
      sourceDescriptor->getHandle() == source->getHandle() ||
      outputDescriptor->getHandle() == output->getHandle()) {
    throw std::runtime_error("actual Basic Clip descriptors are missing or aliased");
  }
  const bool sourceImageRefused = clipDescriptorRefusal(*suite, *sourceDescriptor, *source, frame,
      true, "source-clip-descriptor-image");
  const bool outputImageRefused = clipDescriptorRefusal(*suite, *outputDescriptor, *output, frame,
      true, "output-clip-descriptor-image");
  const bool sourceRodRefused = clipDescriptorRefusal(*suite, *sourceDescriptor, *source, frame,
      false, "source-clip-descriptor-rod");
  const bool outputRodRefused = clipDescriptorRefusal(*suite, *outputDescriptor, *output, frame,
      false, "output-clip-descriptor-rod");
  const bool sourceClipRecovered = clipInstanceRecovery(*suite, instance->getHandle(),
      *sourceDescriptor, *source, frame, "Source", "source-clip-recovery");
  const bool outputClipRecovered = clipInstanceRecovery(*suite, instance->getHandle(),
      *outputDescriptor, *output, frame, "Output", "output-clip-recovery");
  // Keep every original control before the still-unchecked effect-Descriptor
  // lookup. A pre-fix failure must not erase the original fourteen results.
  std::fflush(stdout);
  const bool rootSourceHandleRefused = clipHandleDescriptorRefusal(*suite, plugin->getDescriptor(),
      *output, frame, "Source", "root-descriptor-source-handle");
  const bool rootOutputHandleRefused = clipHandleDescriptorRefusal(*suite, plugin->getDescriptor(),
      *output, frame, "Output", "root-descriptor-output-handle");
  const bool contextSourceHandleRefused = clipHandleDescriptorRefusal(*suite, *context,
      *output, frame, "Source", "filter-descriptor-source-handle");
  const bool contextOutputHandleRefused = clipHandleDescriptorRefusal(*suite, *context,
      *output, frame, "Output", "filter-descriptor-output-handle");
  // The same instance must still fetch its real clips and images normally.
  // This is an ordinary unarmed Output fetch, which may allocate and clear.
  outputPixel = OfxRGBAColourF{3.0f, -1.0f, 0.75f, 0.25f};
  output->resetOutputInitialization();
  const bool sourceHandleRecovered = clipInstanceRecovery(*suite, instance->getHandle(),
      *sourceDescriptor, *source, frame, "Source", "source-handle-recovery");
  const bool outputHandleRecovered = clipInstanceRecovery(*suite, instance->getHandle(),
      *outputDescriptor, *output, frame, "Output", "output-handle-recovery");
  // Fail only the first real RoD action-argument allocation, before any plugin
  // action. The valid Output handle must not be mislabeled as BadHandle.
  const auto sourceBefore = inputPixel, outputBefore = outputPixel;
  const bool rodReady = frame.outputRodReady;
  frame.outputRodReady = false;
  OfxRectD refusedBounds{11, 13, 17, 19};
  probe = {};
  probe.fail_next_scalar = probe.armed = true;
  const auto rodStatus = suite->clipGetRegionOfDefinition(output->getHandle(), frame.info.frame, &refusedBounds);
  probe.armed = false;
  const bool cleared = refusedBounds.x1 == 0 && refusedBounds.y1 == 0 && refusedBounds.x2 == 0 && refusedBounds.y2 == 0;
  OfxRectD recoveredBounds{};
  const auto recoveredRod = suite->clipGetRegionOfDefinition(output->getHandle(), frame.info.frame, &recoveredBounds);
  frame.outputRodReady = rodReady;
  const bool rodMemoryPassed = rodStatus == kOfxStatErrMemory && cleared && probe.scalar_failures == 1 &&
      probe.scalar_allocations == 0 && !probe.unexpected && frame.imageHandles == 0 &&
      !frame.queryingOutputRod && recoveredRod == kOfxStatOK &&
      recoveredBounds.x1 == 0 && recoveredBounds.y1 == 0 && recoveredBounds.x2 == 1 && recoveredBounds.y2 == 1 &&
      !std::memcmp(&sourceBefore, &inputPixel, sizeof(inputPixel)) && !std::memcmp(&outputBefore, &outputPixel, sizeof(outputPixel));
  std::printf("{\"path\":\"output-rod-memory\",\"status\":%d,\"allocation_failures\":%u,\"bounds_zero\":%s,\"recovered\":%s,\"passed\":%s}\n",
      rodStatus, probe.scalar_failures, cleared ? "true" : "false", recoveredRod == kOfxStatOK ? "true" : "false", rodMemoryPassed ? "true" : "false");
  const bool sourceRodBoundaryPassed = sourceRodAbsenceAndFailure(*suite, *source, frame);
  const bool suiteBudget = sharedSuiteBudget(host, *suite, instance->getHandle());
  const bool generalPassed = generalMemoryOwnership(
      host, instance->getHandle(), plugin->getDescriptor().getHandle());
  const bool effectOwnership = effectDispatchOwnership(*suite, *plugin, *context, *instance);
  const bool retained = retainImageMemoryUntilHostRetires(*suite, instance->getHandle());
  return suiteBudget && effectOwnership && retained && registrationFailure && generalPassed && hostPassed && instancePassed &&
      sourcePassed && outputPassed &&
      rootRefused && contextRefused && hostRecovered && instanceRecovered && concurrentPins && sourceImageRefused &&
      outputImageRefused && sourceRodRefused && outputRodRefused && sourceClipRecovered &&
      outputClipRecovered && rootSourceHandleRefused && rootOutputHandleRefused &&
      contextSourceHandleRefused && contextOutputHandleRefused && sourceHandleRecovered &&
      outputHandleRecovered && rodMemoryPassed && sourceRodBoundaryPassed ? 0 : 1;
}
}

int main(int argc, char** argv) {
  if (argc != 3) {
    std::fprintf(stderr, "usage: ImageMemoryOwnership <official Basic binary> <Basic bundle>\n");
    return 2;
  }
  try {
    int result;
    {
      MondrianOpenFx::Host host;
      try { result = exercise(host, argv[1], argv[2]); }
      catch (...) {
        // The instance and module unwind before retiring the callback binding.
        OFX::Host::ImageEffect::gImageEffectHost = nullptr;
        throw;
      }
      OFX::Host::ImageEffect::gImageEffectHost = nullptr;
    }
    probe.observe_retirement = false;
    const bool reclaimed = probe.live_owners == 0 && probe.scalar_deletions == 1 &&
        probe.array_deletions == 1 && probe.registration_deletions == 1;
    std::printf("{\"path\":\"image-memory-host-retirement\",\"passed\":%s}\n",
        reclaimed ? "true" : "false");
    return result || !reclaimed ? 1 : 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr, "ImageMemoryOwnership setup failed: %s\n", error.what());
    return 2;
  }
}
