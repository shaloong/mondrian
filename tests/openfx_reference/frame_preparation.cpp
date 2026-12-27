// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Supervise this executable like every native lab child. It links the actual
// product host/C ABI and loads real OFX binaries, not a replacement host.
#include "render.h"
#include "source_support.h"
#include "ofxPixels.h"
#include "ofxImageEffect.h"
#include "device_frame_layout.h"
#include "opencl_buffers.h"
#ifdef MONDRIAN_OPENFX_METAL
#include "metal_buffers.h"
#include <CoreFoundation/CoreFoundation.h>
#include <CoreVideo/CVPixelBuffer.h>
#include <IOSurface/IOSurface.h>
#endif
#include <array>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <fstream>
#include <filesystem>
#include <limits>
#include <stdexcept>
#include <string>
#include <type_traits>
#include <utility>
#include <vector>

namespace {
void require(bool value, const char* message) {
  if (!value) { throw std::runtime_error(message); }
}
#ifdef MONDRIAN_OPENFX_METAL
using Surface = std::unique_ptr<std::remove_pointer_t<IOSurfaceRef>, decltype(&CFRelease)>;
Surface makeSurface(int width, int height) {
  constexpr int pixelBytes = sizeof(OfxRGBAColourF);
  const int stride = int(IOSurfaceAlignProperty(kIOSurfaceBytesPerRow, size_t(width) * pixelBytes));
  const int format = kCVPixelFormatType_128RGBAFloat;
  std::array<const void*, 5> keys{kIOSurfaceWidth, kIOSurfaceHeight,
      kIOSurfaceBytesPerElement, kIOSurfaceBytesPerRow, kIOSurfacePixelFormat};
  const std::array<int, 5> values{width, height, pixelBytes, stride, format};
  std::array<const void*, 5> numbers{};
  for (size_t i = 0; i < values.size(); ++i) {
    numbers[i] = CFNumberCreate(kCFAllocatorDefault, kCFNumberIntType, &values[i]);
  }
  auto descriptor = CFDictionaryCreate(kCFAllocatorDefault, keys.data(), numbers.data(),
      keys.size(), &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
  auto surface = IOSurfaceCreate(descriptor);
  CFRelease(descriptor);
  for (const auto* number : numbers) { CFRelease(number); }
  require(surface != nullptr, "create scoped test IOSurface");
  return Surface{surface, CFRelease};
}
#endif

struct Session {
  MondrianOpenFxSession* value = nullptr;
  ~Session() { if (value) { mondrian_openfx_session_destroy(value); } }
};
struct Memory {
  bool grant = true;
  size_t last = 0;
  unsigned calls = 0;
};
struct Completion {
  int completion, output_alpha;
  size_t required_transient_bytes;
};
int acquire(const void* context, size_t, size_t bytes) {
  auto& memory = *static_cast<Memory*>(const_cast<void*>(context));
  ++memory.calls;
  memory.last = bytes;
  return memory.grant ? 1 : 0;
}
uint32_t dspMask() {
  return (1u << MONDRIAN_OPENFX_BEGIN_SEQUENCE) |
         (1u << MONDRIAN_OPENFX_PLUGIN_RENDER) |
         (1u << MONDRIAN_OPENFX_END_SEQUENCE);
}
std::array<unsigned, 3> generatorActions() {
  const char* path = std::getenv("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG");
  require(path && *path, "GeneratorProbe action log is required");
  std::ifstream file(std::filesystem::u8path(path));
  require(file.good(), "read actual plugin action log");
  std::array<unsigned, 3> counts{};
  std::string action;
  while (std::getline(file, action)) {
    if (action == kOfxImageEffectActionBeginSequenceRender) { ++counts[0]; }
    if (action == kOfxImageEffectActionRender) { ++counts[1]; }
    if (action == kOfxImageEffectActionEndSequenceRender) { ++counts[2]; }
  }
  return counts;
}
}

static void runNamedDeviceGain(const char* binary, const char* bundle, const char* identifier,
                               int backend, size_t stagingBuffers) {
  struct Source {
    MondrianOpenFxSourceFrame frame{};
    unsigned requests = 0;
    static int fetch(const void* context, double time, int components, int,
                     MondrianOpenFxSourceFrame* result, size_t* index) {
      auto& self = *static_cast<Source*>(const_cast<void*>(context));
      if (time != self.frame.time || components != MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA) {
        return kOfxStatFailed;
      }
      ++self.requests;
      *result = self.frame;
      *index = 1;
      return kOfxStatOK;
    }
  } source;
  struct Target {
    std::array<OfxRGBAColourF, 6> pixels{};
    Source& source;
    unsigned calls = 0;
    unsigned expectedSourceRequests = 0;
    size_t deviceBytes = 0;
    size_t reusableDeviceBytes = 0;
    size_t bytes = 0;
    bool grant = false;
    bool aliasSource = false;
    bool retainDevice = false;
    void* surface = nullptr;
    static void* metalSurface(const void* context) {
      return static_cast<const Target*>(context)->surface;
    }
    static int acquire(const void* context, const MondrianOpenFxOutputImageSpec* spec,
                       void** data, size_t reusable, size_t* capacity) {
      auto& self = *static_cast<Target*>(const_cast<void*>(context));
      ++self.calls;
      self.deviceBytes = spec->backend_bytes;
      self.reusableDeviceBytes = reusable;
      self.bytes = spec->bytes;
      if (self.source.requests != self.expectedSourceRequests || self.bytes > sizeof(self.pixels)) {
        return -1;
      }
      if (!self.grant) { return 0; }
      if (self.surface) { return 1; }
      *data = self.aliasSource ? const_cast<void*>(self.source.frame.pixels) : self.pixels.data();
      *capacity = sizeof(self.pixels);
      return self.retainDevice ? 2 : 1;
    }
  } target{{}, source};
  std::array<OfxRGBAColourF, 6> input{};
  for (size_t i = 0; i < input.size(); ++i) {
    input[i] = {-3.f + float(i) * 0.125f, float(i) * 0.5f, 4.f + float(i), float(i + 1) * 0.125f};
  }
  const auto original = input;
  MondrianOpenFxFrameInfo info{};
  info.width = info.project_width = 3;
  info.height = info.project_height = 2;
  info.frame_rate = 24;
  info.first_frame = -1;
  info.last_frame = 20;
  info.project_pixel_aspect_ratio = info.pixel_aspect_ratio = 1;
  info.render_scale[0] = info.render_scale[1] = 1;
  const MondrianOpenFxSourceProvider provider{&source, Source::fetch, nullptr, nullptr};
  MondrianOpenFxNamedInput named{"Source", 6, -1., 20., nullptr, 0, &provider,
                               0, {}, MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA};
  auto bind = [&](double time) {
    info.frame = time;
    source.frame = rasterSource({time, input.data(), sizeof(input),
                                 0, 0, info.width, info.height, 0, 1.,
                                 {0, 0, info.width, info.height}});
    named.current = sourceGeometry(source.frame);
  };
  bind(-0.25);
  const std::array<uint8_t, 16> identity{1, 2, 3, 4};
  MondrianOpenFxParameter scale{};
  scale.name = "scale";
  scale.kind = 1;
  scale.value[0] = 0.5;
  const MondrianOpenFxSessionOptions mode{0, 0, 0, 0, backend, 1};
  Memory memory;
  MondrianOpenFxInvocationControl control{};
  control.context = &memory;
  control.acquire_memory = acquire;
  Session session;
  auto create = [&] {
    require(mondrian_openfx_session_create_named(binary, bundle, identifier, 1, 0, 0,
        identity.data(), sizeof(input), &info, &named, 1, &scale, 1, &control, &mode, &session.value) == 0,
        "create named device Filter");
    return session.value;
  };
  auto* owner = create();
  auto replaceOwner = [&] {
    mondrian_openfx_session_destroy(std::exchange(session.value, nullptr));
    owner = create();
  };
  const auto report = std::make_unique<MondrianOpenFxRenderReport>();
  MondrianOpenFxNativeDiagnostic diagnostic{};
  MondrianOpenFxOutputImageSpec output{};
  const int region[4]{1, 0, 3, 2};
  auto sourceIndex = [&](size_t targetIndex, bool regional) {
    const size_t width = regional ? 2 : 3;
    const size_t row = size_t(info.height - 1) - targetIndex / width;
    const size_t column = targetIndex % width + (regional ? 1 : 0);
    return row * size_t(info.width) + column;
  };
  auto render = [&](const int* coverage, int expectedStatus = 0) {
    const MondrianOpenFxOutputTargetProvider allocation{
        &target, Target::acquire, coverage, nullptr, Target::metalSurface};
    target.expectedSourceRequests = source.requests + 1;
    diagnostic = {};
    output = {};
    const int status = mondrian_openfx_session_render_image(session.value, nullptr, sizeof(input), &info, &scale, 1,
        report.get(), &control, &diagnostic, nullptr, 0, nullptr, &named, 1, &allocation, &output);
    if (status != expectedStatus) {
      std::fprintf(stderr, "named device dispatch status=%d expected=%d phases=%u\n",
                   status, expectedStatus, diagnostic.present_mask);
    }
    require(status == expectedStatus && session.value == owner,
            "render named device through original image target");
    const bool borrowed = !coverage && backend == MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS;
    const size_t buffers = stagingBuffers - (borrowed ? 1 : 0);
    require(target.deviceBytes == buffers * sizeof(input) && memory.calls == 0,
            "existing target grant includes all device buffers without a second grant");
  };
  render(region);
  require(report->completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED && output.bytes == 0 &&
      !(diagnostic.present_mask & dspMask()), "combined target refusal precedes device DSP");

  target.grant = true;
  target.retainDevice = backend == MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS;
  for (int pass = 0; pass < 40; ++pass) {
    const bool regional = (pass / 2) % 2 != 0;
    bind(regional ? 3.25 : -0.25);
    scale.value[0] = regional ? 0.75 : 0.5;
    const OfxRGBAColourF unwritten{-1.0f, -2.0f, -3.0f, -4.0f};
    target.pixels.fill(unwritten);
    render(regional ? region : nullptr);
    const size_t retained = target.retainDevice ? target.deviceBytes : 0;
    const bool warm = pass % 2 != 0;
    require(target.reusableDeviceBytes == (warm ? retained : 0) &&
        report->retained_device_bytes == retained,
        "render reconciles the exact device charge, including a warm loan");
    const size_t count = regional ? 4 : input.size();
    require(report->completion == MONDRIAN_OPENFX_RENDER_IMAGE && output.bytes == count * sizeof(input[0]) &&
        output.backend_bytes == target.deviceBytes && (diagnostic.present_mask & dspMask()) == dspMask(),
        "publish selected device image and full device footprint");
    for (size_t i = 0; i < count; ++i) {
      const auto& a = input[sourceIndex(i, regional)];
      const auto& b = target.pixels[i];
      const float gain = float(scale.value[0]);
      require(b.r == a.r * gain && b.g == a.g * gain && b.b == a.b * gain && b.a == a.a,
              "output coverage receives exact device pixels");
    }
    for (size_t i = count; i < target.pixels.size(); ++i) {
      const auto& pixel = target.pixels[i];
      require(pixel.r == unwritten.r && pixel.g == unwritten.g &&
          pixel.b == unwritten.b && pixel.a == unwritten.a,
          "regional device publication does not modify the rest of the target");
    }
  }
  require(source.requests == 41 && target.calls == 41 && !std::memcmp(input.data(), original.data(), sizeof(input)),
          "one upstream borrow and one publication request per invocation; Source is immutable");
  const int outside[4]{4, 0, 5, 1};
  const MondrianOpenFxOutputTargetProvider empty{&target, Target::acquire, outside};
  diagnostic = {};
  require(mondrian_openfx_session_render_image(session.value, nullptr, sizeof(input), &info, &scale, 1,
        report.get(), &control, &diagnostic, nullptr, 0, nullptr, &named, 1, &empty, &output) == 0 &&
      report->completion == MONDRIAN_OPENFX_RENDER_IMAGE && output.bytes == 0 && output.backend_bytes == 0 &&
      target.calls == 41 && source.requests == 41 && !(diagnostic.present_mask & dspMask()),
      "empty coverage consumes no output backing or Source pixels");

  if (target.retainDevice) {
    target.grant = false;
    render(region);
    require(report->completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED &&
        target.reusableDeviceBytes == target.deviceBytes &&
        report->retained_device_bytes == target.deviceBytes && !(diagnostic.present_mask & dspMask()),
        "a refused warm render leaves the settled device capacity charged");
    require(mondrian_openfx_session_release_idle_device_backing(session.value) == target.deviceBytes &&
        mondrian_openfx_session_release_idle_device_backing(session.value) == 0,
        "native idle release returns only the backing actually dropped");
    target.grant = true;
  }

  target.aliasSource = true;
  target.expectedSourceRequests = source.requests + 1;
  const MondrianOpenFxOutputTargetProvider aliased{&target, Target::acquire, nullptr};
  diagnostic = {};
  require(mondrian_openfx_session_render_image(session.value, nullptr, sizeof(input), &info, &scale, 1,
        report.get(), &control, &diagnostic, nullptr, 0, nullptr, &named, 1, &aliased, &output) == 2 &&
      !(diagnostic.present_mask & dspMask()) && !std::memcmp(input.data(), original.data(), sizeof(input)),
      "output target cannot alias a deferred Source resolved before its acquisition");

  // This finite input overflows on the GPU, outside the requested region.
  // Admission alone must not expose even the otherwise valid crop.
  input.front().r = std::numeric_limits<float>::max();
  bind(-0.25);
  scale.value[0] = 2.0;
  target.aliasSource = false;
  replaceOwner();
  const OfxRGBAColourF untouched{-1.0f, -2.0f, -3.0f, -4.0f};
  target.pixels.fill(untouched);
  render(region, 5);
  require(target.reusableDeviceBytes == 0 && report->retained_device_bytes == 0,
          "rejected device frame leaves no resident backing");
  require(report->completion == MONDRIAN_OPENFX_RENDER_UNSET && output.bytes == 0 &&
      (diagnostic.present_mask & dspMask()) == dspMask(),
      "nonfinite device output refuses publication after the native render bracket");
  for (const auto& pixel : target.pixels) {
    require(pixel.r == untouched.r && pixel.g == untouched.g &&
        pixel.b == untouched.b && pixel.a == untouched.a,
        "nonfinite output outside the requested region leaves the target untouched");
  }

  scale.value[0] = 0.5;
  const auto acquired = target.calls;
  const auto fetched = source.requests;
  const MondrianOpenFxOutputTargetProvider retry{&target, Target::acquire, region};
  diagnostic = {};
  require(mondrian_openfx_session_render_image(session.value, nullptr, sizeof(input), &info,
        &scale, 1, report.get(), &control, &diagnostic, nullptr, 0, nullptr, &named, 1,
        &retry, &output) == 2 &&
      output.bytes == 0 && target.calls == acquired && source.requests == fetched &&
      !(diagnostic.present_mask & dspMask()),
      "a faulted device instance refuses another frame before acquiring backing");
  replaceOwner();
  render(region);
  require(report->completion == MONDRIAN_OPENFX_RENDER_IMAGE &&
      output.bytes == 4 * sizeof(input[0]) && (diagnostic.present_mask & dspMask()) == dspMask(),
      "a fresh native session publishes a finite render after the refusal");
  for (size_t i = 0; i < 4; ++i) {
    const auto& a = input[sourceIndex(i, true)];
    const auto& b = target.pixels[i];
    require(b.r == a.r * 0.5f && b.g == a.g * 0.5f && b.b == a.b * 0.5f && b.a == a.a,
        "recovered region contains exact device pixels");
  }

#ifdef MONDRIAN_OPENFX_METAL
  if (backend == MONDRIAN_OPENFX_RENDER_METAL_BUFFERS) {
    input = original;
    bind(1.5);
    auto surface = makeSurface(info.width, info.height);
    target.surface = surface.get();
    render(nullptr);
    require(output.metal_device_registry_id != 0 &&
        report->completion == MONDRIAN_OPENFX_RENDER_IMAGE &&
        (diagnostic.present_mask & dspMask()) == dspMask() &&
        !(diagnostic.present_mask & (1u << MONDRIAN_OPENFX_OUTPUT_VALIDATION)),
        "same action settles the surface and leaves pixel validation to the consumer");
    require(IOSurfaceLock(surface.get(), kIOSurfaceLockReadOnly, nullptr) == kIOReturnSuccess,
            "lock settled surface for test oracle");
    const auto* base = static_cast<const unsigned char*>(IOSurfaceGetBaseAddress(surface.get()));
    const auto stride = IOSurfaceGetBytesPerRow(surface.get());
    bool matches = base && stride >= size_t(info.width) * sizeof(input[0]);
    if (matches) {
      for (int y = 0; y < info.height; ++y) {
        const auto* row = reinterpret_cast<const OfxRGBAColourF*>(base + y * stride);
        for (int x = 0; x < info.width; ++x) {
          const auto& a = input[sourceIndex(size_t(y * info.width + x), false)];
          const OfxRGBAColourF expected{a.r * 0.5f, a.g * 0.5f, a.b * 0.5f, a.a};
          matches &= std::memcmp(row + x, &expected, sizeof(expected)) == 0;
        }
      }
    }
    require(IOSurfaceUnlock(surface.get(), kIOSurfaceLockReadOnly, nullptr) == kIOReturnSuccess,
            "unlock test oracle");
    require(matches, "settled IOSurface contains exact bottom-up pixels");

    render(region, 2);
    require(output.bytes == 0 && !(diagnostic.present_mask & dspMask()),
            "a cropped target cannot obtain a complete Metal surface");

    replaceOwner();
    auto wrongShape = makeSurface(info.width + 1, info.height);
    target.surface = wrongShape.get();
    render(nullptr, MONDRIAN_OPENFX_METAL_STAGING_FAILED);
    require(output.bytes == 0 && !(diagnostic.present_mask & dspMask()),
            "surface dimensions are checked before entering the plugin");
    std::puts("FramePreparation PASS Metal IOSurface pixels and pre-DSP refusals");
  }
#endif
  std::printf("FramePreparation PASS named device backend=%d retries=40 nonfinite_recovery=1\n", backend);
}

int main(int argc, char** argv) {
  try {
    require(argc == 4 || argc == 5, "usage: FramePreparation <mode> <binary> <bundle> [gain identifier]");
    const std::string mode(argv[1]);
    const bool metalGain = mode == "metal-gain";
    const bool openclGain = mode == "opencl-gain";
    const bool deviceGain = metalGain || openclGain;
    const bool metalNamed = mode == "metal-gain-named";
    const bool openclNamed = mode == "opencl-gain-named";
    require(argc == 4 || ((deviceGain || metalNamed || openclNamed) && argv[4][0] != '\0'),
            "a nonempty Gain identifier is allowed only in device Gain modes");
    const char* gainIdentifier = argc == 5 ? argv[4] : "com.OpenFXSample.Gain";
    if (metalNamed || openclNamed) {
      runNamedDeviceGain(argv[2], argv[3], gainIdentifier,
          metalNamed ? MONDRIAN_OPENFX_RENDER_METAL_BUFFERS : MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS,
          metalNamed ? MONDRIAN_OPENFX_METAL_STAGING_BUFFERS : MONDRIAN_OPENFX_OPENCL_STAGING_BUFFERS);
      return 0;
    }
    const bool rounding = mode == "rounding";
    const bool gpuRequired = mode == "gpu-required" || mode == "gpu-instance-required";
    const bool gpuChange = mode == "gpu-change";
    const bool metalUnavailable = mode == "metal-unavailable";
    const bool filter = mode == "filter" || gpuRequired || gpuChange || deviceGain;
    const bool generator = mode == "generator" || rounding;
    require(generator || filter || (mode == "misc" || metalUnavailable), "unknown case");
    const char* identifier = generator ? "org.mondrian.fixture.ofx-generator" :
        (mode == "misc" || metalUnavailable) ? "net.sf.openfx.Invert" :
        deviceGain ? gainIdentifier : "uk.co.thefoundry.BasicGainPlugin";
    const uint32_t major = (mode == "misc" || metalUnavailable) ? 2 : 1;
    if (gpuRequired) {
      std::array<char, 256> label{};
      size_t length = 0;
      unsigned publishedParameters = 0;
      auto notices = std::make_unique<MondrianOpenFxDescribeNotices>();
      const int status = mondrian_openfx_describe(argv[2], argv[3], identifier, major, 0, 0,
          label.data(), label.size(), &length,
          [](void* context, const MondrianOpenFxParameterInfo*) {
            ++*static_cast<unsigned*>(context);
            return 0;
          }, &publishedParameters, notices.get());
      require(mode == "gpu-required"
                  ? status == MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED && publishedParameters == 0
                  : status == 0 && publishedParameters > 0,
              "description reports a requirement declared before instance creation");
    }
    const std::array<uint8_t, 16> identity{1, 2, 3, 4};
    std::array<OfxRGBAColourF, 6> input{};
    std::array<OfxRGBAColourF, 6> output{};
    for (size_t i = 0; i < input.size(); ++i) {
      input[i] = {float(i + 1) / 16, float(i + 2) / 16, float(i + 3) / 16, float(i + 1) / 8};
    }
    if (deviceGain) {
      input[0].r = -0.5f;
      input.back().b = 4.0f;
    }
    MondrianOpenFxFrameInfo info{};
    info.source_alpha = 0; info.width = 3; info.height = 2;
    info.project_width = 3; info.project_height = 2;
    info.project_pixel_aspect_ratio = generator ? 2.0 : 1.0;
    info.frame = 0; info.frame_rate = 24; info.first_frame = deviceGain ? -1 : 0; info.last_frame = 20;
    info.pixel_aspect_ratio = generator ? 2.0 : 1.0;
    info.render_scale[0] = rounding ? 6.0 : 1.0; info.render_scale[1] = 1.0;
    MondrianOpenFxParameter scale{};
    scale.name = "scale"; scale.kind = 1; scale.value[0] = 0.5;
    MondrianOpenFxParameter alpha{};
    alpha.name = "NatronOfxParamProcessA"; alpha.kind = 2; alpha.value[0] = 0;
    const auto* parameters = generator ? nullptr : filter ? &scale : &alpha;
    const int parameterCount = generator ? 0 : 1;
    Session session;
    const MondrianOpenFxSessionOptions deviceOptions{0, 0, 0, 0, openclGain ?
        MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS : MONDRIAN_OPENFX_RENDER_METAL_BUFFERS, 1};
    const int created = mondrian_openfx_session_create(argv[2], argv[3], identifier, major, 0,
        generator ? 1 : 0, identity.data(), generator ? nullptr : input.data(), sizeof(input),
        &info, parameters, parameterCount, (deviceGain || metalUnavailable) ? &deviceOptions : nullptr, &session.value);
    if (metalUnavailable) {
      require(created == MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED && !session.value,
              "explicit Metal selection does not run a CPU-only effect or use a missing backend");
      return 0;
    }
    if (gpuRequired) {
      require(created == MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED && !session.value,
              "mandatory GPU capability refuses a CPU session");
      return 0;
    }
    require(created == 0 && session.value, "create real native owner");
    if (gpuChange) {
      for (auto& pixel : output) { pixel = {123, 123, 123, 123}; }
      scale.value[0] = 0.75;
      auto report = std::make_unique<MondrianOpenFxRenderReport>();
      MondrianOpenFxNativeDiagnostic diagnostic{};
      require(mondrian_openfx_session_render(session.value, input.data(), output.data(),
          sizeof(output), &info, parameters, parameterCount, report.get(), nullptr, &diagnostic)
          == MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED && !(diagnostic.present_mask & dspMask()),
          "instance GPU requirement refuses before CPU DSP");
      for (const auto& pixel : output) {
        require(pixel.r == 123 && pixel.g == 123 && pixel.b == 123 && pixel.a == 123,
                "refusal preserves staging");
      }
      return 0;
    }
    const auto owner = session.value;
    // Invalid owner geometry is refused before native actions and does not
    // poison the accepted instance used by all subsequent successful frames.
    auto wrong = info;
    ++wrong.project_width;
    auto rejected = std::make_unique<MondrianOpenFxRenderReport>();
    MondrianOpenFxNativeDiagnostic rejectedDiagnostic{};
    for (auto& pixel : output) { pixel = {123, 123, 123, 123}; }
    require(mondrian_openfx_session_render(session.value, generator ? nullptr : input.data(),
        output.data(), sizeof(output), &wrong, parameters, parameterCount, rejected.get(),
        nullptr, &rejectedDiagnostic) == 2 && rejected->completion == MONDRIAN_OPENFX_RENDER_UNSET &&
        rejectedDiagnostic.present_mask == (1u << MONDRIAN_OPENFX_AUXILIARY_REPORT),
        "owner mismatch allows only host feedback reporting, no preflight/native phases");
    for (const auto& pixel : output) { require(pixel.r == 123 && pixel.a == 123, "owner mismatch preserves staging"); }
    if (!generator) {
      auto invalid = input;
      invalid[0].r = std::numeric_limits<float>::quiet_NaN();
      MondrianOpenFxSession* refused = nullptr;
      require(mondrian_openfx_session_create(argv[2], argv[3], identifier, major, 0, 0,
          identity.data(), invalid.data(), sizeof(invalid), &info, parameters, parameterCount,
          nullptr, &refused) == 2 && !refused, "invalid pixels refuse before acquiring another native owner");
    }
    Memory memory;
    MondrianOpenFxInvocationControl control{};
    control.context = &memory; control.acquire_memory = acquire;
    auto render = [&](double time) {
      info.frame = time;
      // The actual ABI report contains a large bounded notice array. Keep its
      // owner on the heap; returning only checked scalar observations avoids
      // multiplying that storage across the native main-thread stack.
      auto report = std::make_unique<MondrianOpenFxRenderReport>();
      MondrianOpenFxNativeDiagnostic diagnostic{};
      for (auto& pixel : output) { pixel = {123, 123, 123, 123}; }
      const int status = mondrian_openfx_session_render(session.value,
          generator ? nullptr : input.data(), output.data(), sizeof(output), &info,
          parameters, parameterCount,
          report.get(), &control, &diagnostic);
      if (status != 0 || diagnostic.counter_overflowed != 0) {
        std::fprintf(stderr, "native frame time=%g first=%g last=%g status=%d granted_bytes=%zu phases=%u\n",
                     time, info.first_frame, info.last_frame, status, memory.last, diagnostic.present_mask);
      }
      require(session.value == owner, "same owner throughout preflight and processing");
      require(status == 0 && diagnostic.counter_overflowed == 0, "native frame must succeed");
      return std::make_pair(Completion{report->completion, report->output_alpha,
                                     report->required_transient_bytes}, diagnostic);
    };
    if (deviceGain) {
      if (openclGain) {
        MondrianOpenFx::OpenClQueue queue;
        require(queue.handle(), "OpenCL sentinel test queue");
        constexpr size_t wide = 3 * sizeof(input[0]);
        require(queue.admitsFrame({wide, wide, 2}), "device admits the sample's two planes");
        // Metadata only. Neither the driver nor the host allocates these planes.
        const size_t oversized = (std::numeric_limits<size_t>::max() / 4) & ~size_t(3);
        require(!queue.admitsFrame({oversized, wide, 1}) &&
                !queue.admitsFrame({wide, oversized, 1}), "device bounds Source and Output separately");
        {
          MondrianOpenFx::OpenClFrame abandoned(queue, input.data(), {wide, wide, 2}, true);
          require(!std::move(abandoned).retain(), "unsettled OpenCL backing cannot become idle");
        }
        require(queue.idleFrameBytes() == 0, "abandoned OpenCL backing is released");
        {
          constexpr size_t stride = 1920 * sizeof(OfxRGBAColourF);
          const MondrianOpenFx::DeviceFrameLayout layout{stride, stride, 113};
          std::vector<unsigned char> source(layout.sourceBytes(), 0);
          std::vector<unsigned char> staging(layout.outputBytes(), 0x7e);
          MondrianOpenFx::OpenClFrame unwritten(queue, source.data(), layout, false, staging.data());
          const auto* sentinel = unwritten.finish();
          require(sentinel == staging.data(), "large unwritten Output returns its borrowed backing");
          for (size_t i = 0; i < layout.outputBytes(); ++i) {
            require(sentinel[i] == 0xff, "OpenCL initialization must cover the complete large Output");
          }
        }
        for (const auto& layout : {MondrianOpenFx::DeviceFrameLayout{wide / 2, wide, 2},
                                   MondrianOpenFx::DeviceFrameLayout{wide, wide / 2, 2}}) {
          require(layout.openClBytes() == 5 * wide, "mixed OpenCL staging footprint");
          MondrianOpenFx::OpenClFrame unwritten(queue, input.data(), layout, true);
          const auto* sentinel = unwritten.finish();
          require(sentinel != nullptr, "read an unwritten OpenCL output");
          for (size_t i = 0; i < layout.outputBytes(); ++i) {
            require(sentinel[i] == 0xff, "OpenCL initialization must cover the Output plane");
          }
          const auto source = unwritten.source();
          const auto outputBuffer = unwritten.output();
          require(std::move(unwritten).retain() && queue.idleFrameBytes() == layout.openClBytes(),
                  "settled OpenCL frame transfers its exact backing to the queue");
          MondrianOpenFx::OpenClFrame reused(queue, input.data(), layout, true);
          require(reused.source() == source && reused.output() == outputBuffer,
                  "matching independent Source and Output capacities reuse both buffers");
          require(queue.idleFrameBytes() == 0 && reused.finish() && std::move(reused).retain(),
                  "OpenCL backing is idle only after the borrowed frame is settled and returned");
        }
        {
          MondrianOpenFx::OpenClFrame transient(queue, input.data(), {wide, wide, 2});
          require(transient.finish() && !std::move(transient).retain() && queue.idleFrameBytes() == 0,
                  "transient OpenCL frame cannot retain backing without a grant");
        }
        {
          const MondrianOpenFx::DeviceFrameLayout layout{wide, wide, 2};
          MondrianOpenFx::OpenClFrame settled(queue, input.data(), layout, true);
          require(settled.finish() && std::move(settled).retain(), "authorized retention after a transient");
          queue.releaseIdleFrame();
          require(queue.idleFrameBytes() == 0, "idle release clears the OpenCL charge");
        }
      }
#ifdef MONDRIAN_OPENFX_METAL
      if (metalGain) {
        MondrianOpenFx::MetalQueue queue;
        require(queue.handle(), "Metal sentinel test queue");
        const std::array<float, 8> source{};
        // An abandoned frame must retire its initialization before storage can
        // leave the admitted lifetime. A subsequent frame owns fresh buffers.
        {
          MondrianOpenFx::MetalFrame abandoned(queue, source.data(), {4 * sizeof(float), 4 * sizeof(float), 2});
        }
        MondrianOpenFx::MetalFrame unwritten(queue, source.data(), {4 * sizeof(float), 4 * sizeof(float), 2});
        const auto* sentinel = static_cast<const unsigned char*>(unwritten.finish());
        require(sentinel != nullptr, "read an unwritten Metal output");
        for (size_t i = 0; i < sizeof(source); ++i) {
          require(sentinel[i] == 0xff, "Metal initialization must precede readback");
        }
      }
#endif
      memory.grant = false;
      const auto [refused, refusalPhases] = render(-0.25);
      const size_t expectedBytes = (openclGain ? MONDRIAN_OPENFX_OPENCL_STAGING_BUFFERS :
          MONDRIAN_OPENFX_METAL_STAGING_BUFFERS) * sizeof(input);
      require(refused.completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED &&
          refused.required_transient_bytes == expectedBytes && memory.last == expectedBytes &&
          !(refusalPhases.present_mask & dspMask()), "all device buffers are admitted before DSP");
      for (const auto& pixel : output) {
        require(pixel.r == 123 && pixel.g == 123 && pixel.b == 123 && pixel.a == 123,
                "device memory refusal leaves staging untouched");
      }
      memory.grant = true;
      for (int pass = 0; pass < 40; ++pass) {
        scale.value[0] = pass % 2 ? 0.75 : 0.5;
        const auto [report, diagnostic] = render(pass % 2 ? 3.25 : -0.25);
        require(report.completion == MONDRIAN_OPENFX_RENDER_FRAME && report.output_alpha == 0 &&
            (diagnostic.present_mask & dspMask()) == dspMask(), "complete device Begin/Render/End");
        for (size_t i = 0; i < input.size(); ++i) {
          const auto& a = input[i];
          const auto& b = output[i];
          const float gain = float(scale.value[0]);
          require(b.r == a.r * gain && b.g == a.g * gain && b.b == a.b * gain && b.a == a.a,
                  "device gain preserves straight alpha and signed HDR across both rows");
        }
      }
      require(memory.calls == 41, "every nonidentity device frame requires one transient grant");
      if (argc == 4) {
        // Blackmagic Gain declares the current Source as identity at unit gain.
        scale.value[0] = 1.0;
        memory.grant = false;
        const auto [identity, diagnostic] = render(3.25);
        require(identity.completion == MONDRIAN_OPENFX_RENDER_FRAME && identity.output_alpha == 0 &&
                memory.calls == 41 && !(diagnostic.present_mask & dspMask()),
                "device identity publishes without GPU memory or a render bracket");
        require(std::memcmp(output.data(), input.data(), sizeof(input)) == 0,
                "device identity preserves every current Source bit");
      }
    } else if (rounding) {
      const int domains[][4] = {{0,0,2,1}, {0,0,1,2}, {-2,0,2,1}, {0,-2,1,2}, {1,0,3,2}};
      for (int frame : {0, 1, 2, 3, 4, 0}) {
        info.render_scale[0] = frame == 4 ? .75 : ((frame == 0 || frame == 2) ? 6 : 1);
        info.render_scale[1] = frame == 4 ? .5 : ((frame == 1 || frame == 3) ? 3 : 1);
        const auto result = render(frame);
        const auto& domain = domains[frame];
        require(memory.last == size_t(domain[2]-domain[0]) * (domain[3]-domain[1]) * sizeof(OfxRGBAColourF),
                "rounded output admits only the exact enclosing pixel allocation");
        require(result.first.completion == MONDRIAN_OPENFX_RENDER_FRAME &&
                (result.second.present_mask & dspMask()) == dspMask(), "rounded output actual DSP bracket");
        for (int y = 0; y < info.height; ++y) {
          for (int x = 0; x < info.width; ++x) {
            const bool inside = x >= domain[0] && x < domain[2] && y >= domain[1] && y < domain[3];
            const OfxRGBAColourF expected = inside ? OfxRGBAColourF{float(x+4)/16, float(y+3)/8, float(frame)/16, 1} : OfxRGBAColourF{};
            require(!std::memcmp(&output[size_t(info.height-1-y)*info.width+x], &expected, sizeof(expected)),
                    "rounded native domain publishes all RGBA and preserves viewport transparency");
          }
        }
      }
    } else if (!generator) {
      for (int pass = 0; pass < 4; ++pass) {
        // Same-time value changes require UserEdited notifications with legal
        // current Source image access; the existing SessionProbe checks both
        // independent image handles and releases inside that native action.
        scale.value[0] = pass % 2 ? 0.75 : 0.5;
        const auto [report, diagnostic] = render(0);
        require(report.completion == MONDRIAN_OPENFX_RENDER_FRAME && report.output_alpha == 0,
            "complete straight native frame");
        require((diagnostic.present_mask & dspMask()) == dspMask(), "real Begin/Render/End");
        for (size_t i = 0; i < input.size(); ++i) {
          const auto& a = input[i]; const auto& b = output[i];
          const float gain = float(scale.value[0]);
          require(b.r == (mode == "filter" ? a.r * gain : 1 - a.r) &&
              b.g == (mode == "filter" ? a.g * gain : 1 - a.g) &&
              b.b == (mode == "filter" ? a.b * gain : 1 - a.b) &&
              b.a == (mode == "filter" ? a.a * gain : a.a), "independent complete RGBA");
        }
      }
      require(memory.calls == 0, "full viewport needs no transient domain allocation");
      if (mode == "filter") {
        // Inclusive image-frame labels include the last image's full period.
        // Keep actual fractional/native query time and every output component.
        scale.value[0] = 0.5;
        const std::array<int, 2> windows[]{{0, 0}, {-4, -1}};
        for (const auto& bounds : windows) {
          info.first_frame = bounds[0]; info.last_frame = bounds[1];
          for (double time : {info.first_frame, info.first_frame + 0.5,
                              info.last_frame, info.last_frame + 0.5}) {
            const auto result = render(time);
            if (result.first.completion != MONDRIAN_OPENFX_RENDER_FRAME || (result.second.present_mask & dspMask()) != dspMask()) {
              std::fprintf(stderr, "image-period time=%g first=%g last=%g completion=%d phases=%u\n", time, info.first_frame, info.last_frame, result.first.completion, result.second.present_mask);
            }
            require(result.first.completion == MONDRIAN_OPENFX_RENDER_FRAME &&
                (result.second.present_mask & dspMask()) == dspMask(),
                "native SDK processes exact last-period and negative subframes");
            for (size_t i = 0; i < input.size(); ++i) {
              require(output[i].r == input[i].r * 0.5f && output[i].g == input[i].g * 0.5f &&
                  output[i].b == input[i].b * 0.5f && output[i].a == input[i].a * 0.5f,
                  "fractional frame keeps complete independently expected RGBA");
            }
          }
        }
        // Invalid transport timing retires the session. Exercise refusal after
        // all valid samples, rather than reusing a deliberately faulted owner.
        info.frame = info.last_frame + 1.0;
        for (auto& pixel : output) { pixel = {123, 123, 123, 123}; }
        auto rejected = std::make_unique<MondrianOpenFxRenderReport>();
        MondrianOpenFxNativeDiagnostic diagnostic{};
        require(mondrian_openfx_session_render(session.value, input.data(), output.data(),
            sizeof(output), &info, parameters, parameterCount, rejected.get(), &control,
            &diagnostic) == 2 && (diagnostic.present_mask & dspMask()) == 0,
            "next image period refuses before SDK DSP");
        for (const auto& pixel : output) {
          require(pixel.r == 123 && pixel.g == 123 && pixel.b == 123 && pixel.a == 123,
              "outside period preserves every staging component");
        }
      }
    } else {
      const auto first = render(0);
      require(first.first.completion == MONDRIAN_OPENFX_RENDER_FRAME && memory.last == 64,
          "partial native domain admitted exactly");
      const auto actions = generatorActions();
      require(actions == std::array<unsigned, 3>{1, 1, 1}, "actual first render bracket");
      memory.grant = false;
      const auto denied = render(1);
      require(denied.first.completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED &&
          denied.first.required_transient_bytes == 320 && memory.last == 320,
          "preflight refusal from original callback");
      require((denied.second.present_mask & dspMask()) == 0,
          "no Begin/Render/End after domain refusal");
      require(generatorActions() == actions, "plugin confirms denial ran no DSP action");
      for (const auto& pixel : output) { require(pixel.r == 123 && pixel.a == 123, "denial leaves staging unchanged"); }
      memory.grant = true;
      const auto expanded = render(1);
      require(expanded.first.completion == MONDRIAN_OPENFX_RENDER_FRAME &&
          expanded.first.output_alpha == MONDRIAN_OPENFX_ALPHA_OPAQUE &&
          (expanded.second.present_mask & dspMask()) == dspMask(), "same valid owner retries admitted frame");
      require(generatorActions() == std::array<unsigned, 3>{2, 2, 2}, "one actual admitted retry bracket");
      for (int y = 0; y < 2; ++y) {
        for (int x = 0; x < 3; ++x) {
          const auto& pixel = output[size_t(1 - y) * 3 + x];
          require(pixel.r == float(x + 4) / 16 && pixel.g == float(y + 3) / 8 &&
              pixel.b == 1.0f / 16 && pixel.a == 1, "expanded domain complete RGBA");
        }
      }
      const auto empty = render(2);
      require(empty.first.completion == MONDRIAN_OPENFX_RENDER_FRAME &&
          (empty.second.present_mask & dspMask()) == 0, "empty domain has no render bracket");
      require(generatorActions() == std::array<unsigned, 3>{2, 2, 2} && memory.calls == 3,
          "plugin confirms empty output needs no DSP or further allocation");
      for (const auto& pixel : output) { require(pixel.r == 0 && pixel.g == 0 && pixel.b == 0 && pixel.a == 0, "empty domain is transparent"); }
    }
    std::printf("FramePreparation PASS mode=%s same_owner=1\n", mode.c_str());
    return 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr, "FramePreparation FAILED: %s\n", error.what());
    return 1;
  }
}
