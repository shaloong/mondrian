// SPDX-License-Identifier: BSD-3-Clause
// A real OpenFX Render into Vulkan-owned memory. Only the test maps the readback.
#include "vulkan_output_qualification.h"
#include <algorithm>

namespace {
using namespace MondrianVulkanTest;

struct RasterTarget {
  void* pixels;
  size_t bytes;
  static int acquire(const void* raw, const MondrianOpenFxOutputImageSpec* spec, void** data,
                     size_t, size_t* capacity) {
    const auto& target = *static_cast<const RasterTarget*>(raw);
    if (spec->bytes != target.bytes) { return -1; }
    *data = target.pixels; *capacity = target.bytes;
    return 2; // Retain the private device working set for the next invocation.
  }
};

void render(const char* plugin, const char* bundle, const char* identifier, bool rejectIdentity,
            MondrianOpenFxVulkanDevice glDevice = {}, bool rasterOnly = false) {
  constexpr int width = 17, height = 5;
  std::array<OfxRGBAColourF, width * height> input{};
  for (size_t i = 0; i < input.size(); ++i) {
    input[i] = {-3.f + float(i) / 32.f, 2.f + float(i) / 16.f,
                -0.25f * float(i), 1.f - float(i) / 128.f};
  }
  MondrianOpenFxFrameInfo info{};
  info.width = width; info.height = height; info.project_width = width; info.project_height = height;
  info.pixel_aspect_ratio = 1.; info.project_pixel_aspect_ratio = 1.;
  info.frame = .5; info.frame_rate = 24.; info.first_frame = 0.; info.last_frame = 5.;
  info.render_scale[0] = 1.; info.render_scale[1] = 1.;
  info.source_alpha = MONDRIAN_OPENFX_ALPHA_STRAIGHT;
  const uint8_t imageNamespace[16]{1, 3, 5};
  MondrianOpenFxSessionOptions options{};
  options.backend = MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS;
  options.callback_workers = 1;
  options.parameter_bytes_budget = 1024 * 1024;
  options.vulkan_gl_device = glDevice;
  MondrianOpenFxSession* session = nullptr;
  require(mondrian_openfx_session_create(plugin, bundle, identifier, 1, 0, 0,
      imageNamespace, input.data(), sizeof(input), &info, nullptr, 0, &options, &session) == 0 && session,
      "open native OpenFX OpenCL session");
  Target target;
  struct SessionOwner {
    MondrianOpenFxSession* value;
    ~SessionOwner() { mondrian_openfx_session_destroy(value); }
  } sessionOwner{session};
  target.rejectIdentity = rejectIdentity;
  if (std::any_of(glDevice.device_uuid, glDevice.device_uuid + 16, [](uint8_t b) { return b != 0; })) {
    target.expectedRoute = glOpenclKind;
  }
  MondrianOpenFxOutputTargetProvider provider{};
  provider.context = &target; provider.acquire = Target::acquire; provider.opencl_output = Target::output;
  MondrianOpenFxOutputImageSpec output{};
  MondrianOpenFxRenderReport report{};
  const auto invoke = [&](const MondrianOpenFxOutputTargetProvider& destination) {
    return mondrian_openfx_session_render_image(session, input.data(), sizeof(input), &info,
        nullptr, 0, &report, nullptr, nullptr, nullptr, 0, nullptr, nullptr, 0, &destination, &output);
  };
  if (!rejectIdentity) {
    std::array<OfxRGBAColourF, input.size()> raster{};
    RasterTarget backing{raster.data(), sizeof(raster)};
    MondrianOpenFxOutputTargetProvider privateTarget{};
    privateTarget.context = &backing; privateTarget.acquire = RasterTarget::acquire;
    require(invoke(privateTarget) == 0 && report.completion == MONDRIAN_OPENFX_RENDER_IMAGE,
            "prime retained private OpenCL working set");
    if (rasterOnly) {
      require(output.opencl_buffer_interop.import_handle != glOpenclKind,
              "unknown Vulkan identity falls back to the existing OpenCL raster path");
      return;
    }
  }
  const int status = invoke(provider);
  require(target.acquired == 1 && target.device, "real resident host entered the output adapter");
  if (rejectIdentity) {
    require(status == MONDRIAN_OPENFX_OPENCL_STAGING_FAILED && output.bytes == 0,
            "incompatible OpenCL queue identity refused before rendering");
    return;
  }
  if (status != 0) { std::fprintf(stderr, "OpenFX status %d\n", status); }
  require(target.reusable != 0, "same native instance offered its retained working set");
  require(status == 0 && report.completion == MONDRIAN_OPENFX_RENDER_IMAGE && output.bytes == sizeof(input),
          "OpenFX render returned the external buffer");
  target.submit(target.family, false);
  void* pixels = nullptr;
  check(vkMapMemory(target.device, target.readback.memory, 0, sizeof(input), 0, &pixels), "map test readback");
  bool match = true;
  for (int y = 0; y < height; ++y) {
    const auto* native = static_cast<const OfxRGBAColourF*>(pixels) + (height - 1 - y) * width;
    match = match && std::memcmp(native, input.data() + y * width, width * sizeof(OfxRGBAColourF)) == 0;
  }
  vkUnmapMemory(target.device, target.readback.memory);
  require(match, "Vulkan recovered exact RGBA32F pixel bits from OpenCL");
}
}

void parseUuid(const char* input, uint8_t (&bytes)[16]) {
  require(std::strlen(input) == sizeof(bytes) * 2, "UUID must contain 32 hex digits");
  const auto digit = [](char value) -> unsigned {
    if (value >= '0' && value <= '9') return value - '0';
    if (value >= 'a' && value <= 'f') return value - 'a' + 10;
    throw std::runtime_error("UUID must use lowercase hex");
  };
  for (size_t i = 0; i < sizeof(bytes); ++i) bytes[i] = (digit(input[i * 2]) << 4) | digit(input[i * 2 + 1]);
}

int main(int argc, char** argv) {
  try {
    require(argc == 3 || argc == 5 || argc == 6,
            "pass binary and bundle, optional Vulkan device/driver UUIDs and optional effect identifier");
    const char* identifier = argc == 6 ? argv[5] : "org.mondrian.fixture.device-depth";
    MondrianOpenFxVulkanDevice glDevice{};
    if (argc >= 5) {
      parseUuid(argv[3], glDevice.device_uuid);
      parseUuid(argv[4], glDevice.driver_uuid);
    }
    render(argv[1], argv[2], identifier, true, glDevice);
    render(argv[1], argv[2], identifier, false, glDevice);
    if (argc >= 5) {
      glDevice.driver_uuid[0] ^= 0x80;
      render(argv[1], argv[2], identifier, false, glDevice, true);
    }
    std::puts("Vulkan/OpenFX OpenCL native loan: wrong identity refused, RGBA32F returned bit-for-bit");
    return 0;
  } catch (const std::exception& e) {
    std::fprintf(stderr, "%s\n", e.what());
    return 1;
  }
}
