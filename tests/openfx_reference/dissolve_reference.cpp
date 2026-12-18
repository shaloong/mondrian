// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Independent pixel/lifecycle oracle for the unmodified external Dissolve 1.0.
// Native component qualification only; no Catalog, Timeline or GPU claim.
#include "render.h"
#include "ofxPixels.h"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <limits>
#include <memory>
#include <stdexcept>
#include <string>

namespace {
void require(bool condition, const std::string& message) {
  if (!condition) { throw std::runtime_error(message); }
}
struct Session {
  MondrianOpenFxSession* value = nullptr;
  Session() = default;
  Session(const Session&) = delete;
  Session& operator=(const Session&) = delete;
  ~Session() { mondrian_openfx_session_destroy(value); }
};
struct Control {
  bool stop = false;
  static int abort(const void* value) { return static_cast<const Control*>(value)->stop ? 1 : 0; }
  static int memory(const void*, size_t, size_t) { return 1; }
  MondrianOpenFxInvocationControl abi() const {
    MondrianOpenFxInvocationControl result{};
    result.context = this; result.abort = abort; result.acquire_memory = memory;
    return result;
  }
};
using Pixel = OfxRGBAColourF;
std::array<float,4> lanes(const Pixel& pixel) { return {pixel.r,pixel.g,pixel.b,pixel.a}; }
void expect(const Pixel& actual, const Pixel& from, const Pixel& to, double progress) {
  const auto a = lanes(from), b = lanes(to), value = lanes(actual);
  for (size_t channel = 0; channel < value.size(); ++channel) {
    const double wanted = double(a[channel]) + progress * (double(b[channel]) - a[channel]);
    const double scale = std::max({1.0,std::abs(double(a[channel])),std::abs(double(b[channel])),std::abs(wanted)});
    // The external implementation evaluates a Float32 weighted sum. Account
    // for those few rounding steps; never normalize negative/HDR RGBA.
    const double tolerance = 4 * std::numeric_limits<float>::epsilon() * scale;
    require(std::isfinite(value[channel]) && std::abs(double(value[channel]) - wanted) <= tolerance,
        "Dissolve full RGBA mismatch at channel " + std::to_string(channel) +
        ": actual=" + std::to_string(value[channel]) + " expected=" + std::to_string(wanted));
  }
}
}

int main(int argc, char** argv) {
  try {
    require(argc == 3,"external Dissolve binary and bundle required");
    constexpr int width = 4, height = 3;
    constexpr std::array<std::array<double,2>,9> steps{{
      {0,-2.25},{.25,-1.5},{.5,2.75},{.75,3.5},{1,5.25},
      {.5,2.75},{.25,-1.5},{0,-2.25},{1,5.25}}};
    size_t renders = 0, owners = 0, stops = 0;
    for (unsigned alphaCase = 0; alphaCase < 2; ++alphaCase) {
      for (unsigned cycle = 0; cycle < 3; ++cycle) {
        std::array<Pixel,width * height> a{}, b{}, output{};
        for (size_t i = 0; i < a.size(); ++i) {
          const float index = static_cast<float>(i);
          a[i] = {-1 + index / 8,2 + index / 4,-.5f,alphaCase ? .25f + index / 64 : 1};
          b[i] = {4 + index / 8,-3 - index / 4,.5f + index / 16,alphaCase ? .75f - index / 64 : 1};
        }
        const auto beforeA = a, beforeB = b;
        MondrianOpenFxFrameInfo info{};
        info.width = info.project_width = width; info.height = info.project_height = height;
        info.source_alpha = MONDRIAN_OPENFX_ALPHA_STRAIGHT;
        info.frame = steps.front()[1]; info.frame_rate = 30000.0 / 1001;
        info.first_frame = -8; info.last_frame = 16;
        info.pixel_aspect_ratio = info.project_pixel_aspect_ratio = info.render_scale[0] = info.render_scale[1] = 1;
        MondrianOpenFxSourceFrame from{info.frame,a.data(),sizeof(a),0,0,width,height,0,1,{0,0,width,height},{0,0,double(width),double(height)}};
        MondrianOpenFxSourceFrame to{info.frame,b.data(),sizeof(b),0,0,width,height,0,1,{0,0,width,height},{0,0,double(width),double(height)}};
        std::array<MondrianOpenFxNamedInput,2> inputs{{
          {"SourceFrom",std::strlen("SourceFrom"),-8,16,&from,1,nullptr,0,{info.frame,0,0,width,height,1,{0,0,double(width),double(height)}},MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA},
          {"SourceTo",std::strlen("SourceTo"),-8,16,&to,1,nullptr,0,{info.frame,0,0,width,height,1,{0,0,double(width),double(height)}},MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA}}};
        MondrianOpenFxParameter parameter{};
        parameter.name = "Transition"; parameter.kind = 1;
        std::array<uint8_t,16> imageNamespace{0x5d,static_cast<uint8_t>(alphaCase + 1),static_cast<uint8_t>(cycle + 1)};
        Control control; const auto abi = control.abi(); Session session;
        const int created = mondrian_openfx_session_create_named(argv[1],argv[2],"net.sf.openfx.DissolvePlugin",
            1,0,3,imageNamespace.data(),sizeof(output),&info,inputs.data(),inputs.size(),&parameter,1,&abi,nullptr,&session.value);
        require(created == 0 && session.value,"external Dissolve create status " + std::to_string(created));
        ++owners;
        auto report = std::make_unique<MondrianOpenFxRenderReport>();
        const auto* retained = session.value;
        const auto render = [&](const auto& bindings) {
          return mondrian_openfx_session_render_named(session.value,output.data(),sizeof(output),&info,
              bindings.data(),bindings.size(),&parameter,1,report.get(),&abi,nullptr);
        };
        size_t index = 0;
        for (const auto& step : steps) {
          parameter.value[0] = step[0]; info.frame = from.time = to.time = step[1];
          for (auto& input : inputs) { input.current.time = info.frame; }
          auto bindings = inputs;
          if (++index % 2) { std::swap(bindings[0],bindings[1]); }
          const int status = render(bindings);
          require(status == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME &&
              report->output_alpha == MONDRIAN_OPENFX_ALPHA_STRAIGHT,
              "external Dissolve render status " + std::to_string(status) + " completion " + std::to_string(report->completion));
          require(session.value == retained,"retained native session");
          for (size_t i = 0; i < output.size(); ++i) { expect(output[i],a[i],b[i],step[0]); }
          require(!std::memcmp(a.data(),beforeA.data(),sizeof(a)) && !std::memcmp(b.data(),beforeB.data(),sizeof(b)),
              "external plugin changed immutable caller input");
          ++renders;
        }
        output.fill(Pixel{13,17,19,23}); const auto untouched = output;
        control.stop = true;
        require(render(inputs) == 6 && report->completion == MONDRIAN_OPENFX_RENDER_UNSET &&
            !std::memcmp(output.data(),untouched.data(),sizeof(output)),"stopped invocation preserves complete output");
        ++stops; control.stop = false;
        require(render(inputs) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,"same-session stop recovery");
        for (size_t i = 0; i < output.size(); ++i) { expect(output[i],a[i],b[i],parameter.value[0]); }
        ++renders;
      }
    }
    std::printf("DissolveReference PASS: %zu renders, %zu owners, %zu stopped/recovered invocations; full negative/HDR RGBA, straight alpha, named input order and forward/backward time; native component only\n",renders,owners,stops);
    return 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr,"DissolveReference FAILED: %s\n",error.what()); return 1;
  }
}
