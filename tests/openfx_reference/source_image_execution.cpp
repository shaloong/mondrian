// SPDX-License-Identifier: BSD-3-Clause
// Complete current Source via the original native Clip table. This is a C ABI
// prerequisite, not Product/Program/NLE integration or broad vendor qualification.
#include "render.h"
#include "source_support.h"
#include "ofxPixels.h"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <memory>
#include <random>
#include <stdexcept>
#include <vector>

namespace {
void require(bool value, const char* reason) { if (!value) { throw std::runtime_error(reason); } }
struct Session {
  MondrianOpenFxSession* value = nullptr;
  Session() = default;
  Session(const Session&) = delete;
  Session& operator=(const Session&) = delete;
  ~Session() { mondrian_openfx_session_destroy(value); }
};
struct Control {
  bool stopped = false, allowed = true;
  static int abort(const void* raw) { return static_cast<const Control*>(raw)->stopped; }
  static int grant(const void* raw, size_t, size_t) { return static_cast<const Control*>(raw)->allowed; }
  MondrianOpenFxInvocationControl abi() const {
    MondrianOpenFxInvocationControl result{};
    result.context = this; result.abort = abort; result.acquire_memory = grant; return result;
  }
};
struct Target {
  Control& control;
  std::vector<OfxRGBAColourF> pixels;
  unsigned calls = 0;
  static int acquire(const void* raw, const MondrianOpenFxOutputImageSpec* spec, void** data, size_t, size_t* bytes) noexcept {
    auto& self = *const_cast<Target*>(static_cast<const Target*>(raw));
    try {
      ++self.calls;
      if (!self.control.allowed) { return 0; }
      self.pixels.assign(spec->bytes / sizeof(OfxRGBAColourF), OfxRGBAColourF{99, 98, 97, 96});
      *data = self.pixels.data(); *bytes = self.pixels.size() * sizeof(OfxRGBAColourF); return 1;
    } catch (...) { return -1; }
  }
  MondrianOpenFxOutputTargetProvider abi() const { return {this, acquire}; }
};
OfxRGBAColourF sample(int x, int y, double time) {
  return {-2.f + x * .125f, -3.f + y * .25f, 4.f + float(time) * .5f, 1.25f + (x + y) * .0625f};
}
struct Source {
  Source() = default;
  Source(const Source&) = delete;
  Source& operator=(const Source&) = delete;
  std::array<std::vector<OfxRGBAColourF>, 2> pixels;
  std::array<MondrianOpenFxSourceFrame, 2> frames{};
  MondrianOpenFxSourceGeometry current{};
  MondrianOpenFxSourceProvider provider{this, fetch, geometry, nullptr};
  MondrianOpenFxNamedInput input{};
  static int fetch(const void* raw, double time, int, int, MondrianOpenFxSourceFrame* output, size_t* ordinal) {
    const auto& self = *static_cast<const Source*>(raw);
    if (!std::isfinite(time) || !self.current.width || !self.current.height) { return kOfxStatFailed; }
    for (size_t index = 0; index < self.frames.size(); ++index) {
      if (self.frames[index].time == time) {
        *output = self.frames[index]; *ordinal = 3 + index; return kOfxStatOK;
      }
    }
    return kOfxStatFailed;
  }
  static int geometry(const void* raw, double time, MondrianOpenFxSourceGeometry* output) {
    const auto& self = *static_cast<const Source*>(raw);
    if (!std::isfinite(time)) { return kOfxStatFailed; }
    *output = self.current; output->time = time; return kOfxStatOK;
  }
  void bind(int shape, int alpha, double par, OfxPointD scale) {
    // Allocation padding is intentionally outside the exact continuous support.
    const int x = shape == 1 ? 4 : -3, y = shape == 1 ? -4 : -2;
    const int width = shape == 1 ? 5 : 8, height = shape == 1 ? 6 : 5;
    const OfxRectI support = shape == 1 ? OfxRectI{5, -3, 8, 1} : OfxRectI{-2, -1, 4, 2};
    for (size_t frame = 0; frame < frames.size(); ++frame) {
      auto& values = pixels[frame]; values.resize(size_t(width) * height);
      const double time = 2. + double(frame);
      for (int row = 0; row < height; ++row) for (int column = 0; column < width; ++column) {
        values[size_t(row) * width + column] = sample(x + column, y + height - 1 - row, time);
        if (alpha == MONDRIAN_OPENFX_ALPHA_OPAQUE) { values[size_t(row) * width + column].a = 1.f; }
      }
      frames[frame] = rasterSource(MondrianOpenFxSourceFrame{time, values.data(), values.size() * sizeof(OfxRGBAColourF),
          x, y, width, height, alpha, par, {support.x1, support.y1, support.x2, support.y2}}, scale.x, scale.y);
      auto& canonical = frames[frame].canonical_rod;
      const double inset = shape == 3 ? .25 : .125;
      canonical[0] += inset * par / scale.x; canonical[1] += inset / scale.y;
      canonical[2] -= inset * par / scale.x; canonical[3] -= inset / scale.y;
    }
    current = sourceGeometry(frames[0]);
    input = {"Source", 6, -10, 10, frames.data(), frames.size(), &provider, alpha, current, MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA};
    if (shape == 2) {
      // Connected empty support, with its real nonzero canonical origin. No
      // frame or dummy transparent pixels are supplied to the plugin.
      current = {2., 7, -5, 0, 2, par, {7 * par / scale.x, -5 / scale.y, 7 * par / scale.x, -3 / scale.y}};
      input.current = current; input.frames = nullptr; input.frame_count = 0;
    }
  }
};
void run(const char* binary, const char* bundle, bool basic, int context, int alpha, double par, OfxPointD scale) {
  Source source; source.bind(0, alpha, par, scale);
  MondrianOpenFxFrameInfo info{};
  info.width = 4; info.height = 3; info.project_width = 11; info.project_height = 7;
  info.project_pixel_aspect_ratio = 1.; info.pixel_aspect_ratio = par;
  info.source_alpha = alpha;
  info.frame = 2.; info.frame_rate = 24.; info.first_frame = 0.; info.last_frame = 8.;
  info.render_scale[0] = scale.x; info.render_scale[1] = scale.y;
  const size_t viewportBytes = size_t(info.width) * info.height * sizeof(OfxRGBAColourF);
  std::array<MondrianOpenFxParameter, 2> parameters{};
  parameters[0].name = basic ? "scale" : "SourceTime";
  parameters[0].kind = 1; parameters[0].value[0] = basic ? 2. : 2.25;
  parameters[1].name = basic ? "scaleComponents" : "UserGain";
  parameters[1].kind = basic ? 2 : 1; parameters[1].value[0] = basic ? 0. : 1.;
  const char* identifier = basic ? "uk.co.thefoundry.BasicGainPlugin" : "org.mondrian.fixture.retimer";
  Control control; const auto owner = control.abi(); Session session;
  const auto create = [&](const MondrianOpenFxNamedInput* inputs, size_t count, int selected, Session& output) {
    std::array<uint8_t, 16> imageNamespace{}; std::random_device random;
    for (auto& byte : imageNamespace) { byte = static_cast<uint8_t>(random()); }
    imageNamespace[0] |= 1;
    return mondrian_openfx_session_create_named(binary, bundle, identifier, 1, 0, selected,
        imageNamespace.data(), viewportBytes, &info, inputs, count, parameters.data(), parameters.size(), &owner, nullptr, &output.value);
  };
  {
    Session rejected;
    require(create(nullptr, 0, context, rejected) == 2 && !rejected.value, "single-image context requires Source");
    auto wrong = source.input; wrong.clip_name = "Peer"; wrong.clip_name_length = 4;
    require(create(&wrong, 1, context, rejected) == 2 && !rejected.value, "single-image context cannot acquire another role");
    wrong = source.input; wrong.alpha = (alpha + 1) % 3;
    require(create(&wrong, 1, context, rejected) == 2 && !rejected.value, "Source representation must match its frame contract");
    require(create(&source.input, 1, 1, rejected) == 2 && !rejected.value, "Generator cannot acquire a Source binding");
    control.stopped = true;
    require(create(&source.input, 1, context, rejected) == 6 && !rejected.value, "original stop precedes native creation");
    control.stopped = false;
  }
  require(create(&source.input, 1, context, session) == 0 && session.value, "complete current Source native owner");
  const auto retained = session.value;
  auto report = std::make_unique<MondrianOpenFxRenderReport>();
  Target target{control}; const auto output = target.abi();
  for (int step = 0; step < 7; ++step) {
    const int shape = step < 5 ? std::array<int, 5>{0, 3, 1, 2, 0}[step] : 0;
    info.pixel_aspect_ratio = step == 5 ? par * 2. : par;
    info.render_scale[0] = step == 5 ? scale.x * .5 : scale.x;
    info.render_scale[1] = step == 5 ? scale.y * .5 : scale.y;
    source.bind(shape, alpha, info.pixel_aspect_ratio, {info.render_scale[0], info.render_scale[1]});
    const auto saved = source.pixels;
    MondrianOpenFxOutputDomain queried{};
    const int queriedStatus = mondrian_openfx_session_query_output_domain(session.value, nullptr, viewportBytes, &info,
        parameters.data(), parameters.size(), report.get(), &owner, nullptr, nullptr, 0, nullptr,
        &source.input, 1, &queried);
    if (queriedStatus != 0 || report->completion != MONDRIAN_OPENFX_OUTPUT_DOMAIN) {
      std::fprintf(stderr, "Source query basic=%d context=%d alpha=%d shape=%d par=%g scale=%g,%g status=%d completion=%d\n",
          int(basic), context, alpha, shape, par, scale.x, scale.y, queriedStatus, report->completion);
    }
    require(queriedStatus == 0 && report->completion == MONDRIAN_OPENFX_OUTPUT_DOMAIN,
        "complete Source metadata on the same owner without a viewport image");
    MondrianOpenFxOutputImageSpec spec{};
    const auto render = [&] {
      return mondrian_openfx_session_render_image(session.value, nullptr, viewportBytes, &info,
          parameters.data(), parameters.size(), report.get(), &owner, nullptr, nullptr, 0, nullptr,
          &source.input, 1, &output, &spec);
    };
    if (shape != 2) {
      control.allowed = false;
      require(render() == 0 && report->completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED && spec.bytes == 0,
          "original output grant refuses complete image before publication");
      control.allowed = true;
    }
    target.pixels.clear(); const auto before = target.calls;
    require(render() == 0 && report->completion == MONDRIAN_OPENFX_RENDER_IMAGE && session.value == retained,
        "full image processing with the original complete Source owner");
    require(std::equal(std::begin(queried.canonical_rod), std::end(queried.canonical_rod), spec.domain.canonical_rod) &&
        std::equal(std::begin(queried.pixel_rod), std::end(queried.pixel_rod), spec.domain.pixel_rod),
        "metadata and actual complete output support agree");
    require(std::equal(std::begin(source.current.canonical_rod), std::end(source.current.canonical_rod), spec.domain.canonical_rod),
        "exact continuous Source support, including its empty plane, reaches Output");
    if (shape == 2) {
      require(spec.bytes == 0 && spec.row_bytes == 0 && target.calls == before && target.pixels.empty(),
          "connected empty Source never fabricates pixels or acquires an output allocation");
    } else {
      const auto& bounds = spec.bounds;
      require(spec.alpha == alpha && bounds[0] == source.current.x && bounds[1] == source.current.y &&
          bounds[2] == source.current.x + source.current.width && bounds[3] == source.current.y + source.current.height,
          "complete Source output keeps the signed support, not allocation padding or viewport");
      require(spec.row_bytes == size_t(source.current.width) * sizeof(OfxRGBAColourF) &&
          spec.bytes == target.pixels.size() * sizeof(OfxRGBAColourF) && target.calls == before + 1,
          "one correctly sized caller-owned complete output");
      for (int y = bounds[1]; y < bounds[3]; ++y) for (int x = bounds[0]; x < bounds[2]; ++x) {
        const auto actual = target.pixels[size_t(bounds[3] - 1 - y) * source.current.width + size_t(x - bounds[0])];
        auto a = sample(x, y, 2.), b = sample(x, y, 3.);
        if (alpha == MONDRIAN_OPENFX_ALPHA_OPAQUE) { a.a = b.a = 1.f; }
        const std::array<float, 4> av{a.r, a.g, a.b, a.a}, bv{b.r, b.g, b.b, b.a};
        const std::array<float, 4> value{actual.r, actual.g, actual.b, actual.a};
        for (size_t lane = 0; lane < value.size(); ++lane) {
          require(value[lane] == (basic ? av[lane] * 2.f : .75f * av[lane] + .25f * bv[lane]),
              "independent full Source coordinate/HDR/Float-alpha pixel oracle");
        }
      }
    }
    for (size_t index = 0; index < saved.size(); ++index) {
      require(saved[index].size() == source.pixels[index].size() &&
          !std::memcmp(saved[index].data(), source.pixels[index].data(), saved[index].size() * sizeof(OfxRGBAColourF)),
          "borrowed current and historical input backing remains immutable");
    }
  }
}
}
int main(int argc, char** argv) {
  try {
    require(argc == 5, "RetimerProbe module/bundle and official Basic module/bundle required");
    for (bool scaled : {false, true}) {
      const double par = scaled ? 1.5 : 1.; const OfxPointD scale = scaled ? OfxPointD{.5, 2./3.} : OfxPointD{1, 1};
      for (int alpha : {MONDRIAN_OPENFX_ALPHA_STRAIGHT, MONDRIAN_OPENFX_ALPHA_PREMULTIPLIED, MONDRIAN_OPENFX_ALPHA_OPAQUE}) {
        run(argv[1], argv[2], false, 0, alpha, par, scale);
        run(argv[1], argv[2], false, 2, alpha, par, scale);
        if (alpha != MONDRIAN_OPENFX_ALPHA_OPAQUE) { run(argv[3], argv[4], true, 0, alpha, par, scale); }
      }
    }
    std::puts("SourceImageExecution PASS: complete current Source table, real Basic/owned Filter and Retimer, signed/fractional domains, padded input, empty support, PAR/scale, original owner/grants and independent HDR RGBA pixels; C ABI only");
    return 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr, "SourceImageExecution FAILED: %s\n", error.what()); return 1;
  }
}
