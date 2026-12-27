// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "ofxCore.h"
#include "render.h"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <string_view>

namespace {
constexpr uint32_t width = 64;
constexpr uint32_t height = 48;
using Raster = std::array<uint8_t, width * height * 4>;
using Projection = std::array<double, 6>;
constexpr Projection direct{2.0 / width, 0, -1, 0, 2.0 / height, -1};

void require(bool success, const char* reason) {
  if (success) return;
  std::fprintf(stderr, "%s\n", reason);
  std::exit(1);
}

void checkCrosshair(const Raster& rgba, int x, int glY, bool selected) {
  const int y = int(height) - glY - 1;
  const std::array<uint8_t, 4> foreground{255, uint8_t(selected ? 255 : 0),
                                       uint8_t(selected ? 255 : 0), 255};
  const std::array<uint8_t, 4> transparent{};
  unsigned horizontal = 0, vertical = 0, visible = 0;
  for (int row = 0; row < int(height); ++row) {
    for (int col = 0; col < int(width); ++col) {
      const auto* pixel = rgba.data() + (row * width + col) * 4;
      if (std::equal(transparent.begin(), transparent.end(), pixel)) continue;
      require(std::equal(foreground.begin(), foreground.end(), pixel), "uncolored or translucent crosshair pixel");
      const auto dx = std::abs(col - x), dy = std::abs(row - y);
      if ((dx > 1 && dy > 1) || dx > 12 || dy > 12) {
        std::fprintf(stderr, "crosshair pixel (%d, %d) outside expected centre (%d, %d)\n",
            col, row, x, y);
        require(false, "crosshair left the projected viewport location");
      }
      horizontal += dx > 3;
      vertical += dy > 3;
      ++visible;
    }
  }
  require(horizontal > 8 && vertical > 8 && visible < rgba.size() / 8, "two clipped crosshair arms and transparent backing");
}

struct Edit {
  size_t count = 0;
  double x = 0, y = 0;
  static int emit(void* opaque, const char* name, size_t nameBytes, int kind,
                  const double*, const void* text, size_t bytes, const double* keyTime) {
    auto& edit = *static_cast<Edit*>(opaque);
    require(std::string_view(name, nameBytes) == "point" &&
            kind == MONDRIAN_OPENFX_PARAMETER_CUSTOM && text && bytes < 128 && !keyTime,
            "the official effect authors only its static Custom point");
    std::array<char, 128> value{};
    std::copy_n(static_cast<const char*>(text), bytes, value.data());
    require(std::sscanf(value.data(), "%lf %lf", &edit.x, &edit.y) == 2, "custom coordinate value");
    ++edit.count;
    return 1;
  }
};
}

int main(int argc, char** argv) {
  require(argc == 3, "usage: LegacyViewerOverlay <Custom binary> <bundle>");
  MondrianOpenFxFrameInfo frame{};
  frame.width = frame.project_width = width;
  frame.height = frame.project_height = height;
  frame.frame = 1;
  frame.frame_rate = 24;
  frame.last_frame = 2;
  frame.pixel_aspect_ratio = frame.project_pixel_aspect_ratio = 1;
  frame.render_scale[0] = frame.render_scale[1] = 1;
  frame.callback_workers = 1;
  std::array<float, width * height * 4> source{}, output{};
  for (size_t i = 3; i < source.size(); i += 4) source[i] = 1;
  const uint8_t nameSpace[16]{1};
  MondrianOpenFxSessionOptions options{};
  options.callback_workers = 1;
  options.overlay = MONDRIAN_OPENFX_OVERLAY_DRAW_V2;
  constexpr char initial[] = "0.25 0.5";
  MondrianOpenFxParameter authored{};
  authored.name = "point";
  authored.kind = MONDRIAN_OPENFX_PARAMETER_CUSTOM;
  authored.payload = initial;
  authored.payload_length = sizeof(initial) - 1;
  MondrianOpenFxSession* session = nullptr;
  require(mondrian_openfx_session_create(argv[1], argv[2], "uk.co.thefoundry.CustomParamPlugin",
          2, 0, 0, nameSpace, source.data(), sizeof(source), &frame, &authored, 1, &options, &session) == 0 &&
          session, "official SDK effect creates");
  require(mondrian_openfx_session_overlay_content(session) == MONDRIAN_OPENFX_OVERLAY_LEGACY_RASTER,
          "SDK Custom selects its actual V1 overlay entry");
  auto report = std::make_unique<MondrianOpenFxRenderReport>();
  require(mondrian_openfx_session_render_resolved(session, source.data(), output.data(), sizeof(output), &frame,
          &authored, 1, report.get(), nullptr, nullptr, nullptr, 0, nullptr) == 0 &&
          report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "owner renders before receiving Viewer actions");
  const MondrianOpenFxOverlayGeometry geometry{{1, 1}, {width, height}, {}};
  auto feedback = std::make_unique<MondrianOpenFxFeedback>();
  Raster rgba{};
  int reported = 0, redraw = 0;
  const auto draw = [&](const Projection& projection) {
    return mondrian_openfx_session_draw_legacy_overlay(session, &geometry, projection.data(),
        width, height, rgba.data(), rgba.size(), &redraw, feedback.get(), &reported);
  };
  require(draw(direct) == kOfxStatOK && reported, "actual compatibility GL Draw with feedback");
  checkCrosshair(rgba, 16, 24, false);
  const Projection rotated{0, -2.0 / width, 132.0 / width - 1, 2.0 / height, 0, -8.0 / height - 1};
  require(draw(rotated) == kOfxStatOK && reported, "same legacy instance at a rotated and translated projection");
  checkCrosshair(rgba, 42, 12, false);

  rgba.fill(0x9a);
  const Projection singular{0, 0, 0, 0, 1, 0};
  require(draw(singular) != kOfxStatOK &&
      std::all_of(rgba.begin(), rgba.end(), [](auto b) { return b == 0x9a; }),
      "refused projection cannot expose an output");
  require(draw(direct) == kOfxStatOK, "the same native interact draws after refusal");

  Edit edit;
  const auto input = [&](int kind, double x, double y, bool author) {
    const uint64_t gesture = kind >= MONDRIAN_OPENFX_OVERLAY_PEN_DOWN ? 1 : 0;
    MondrianOpenFxOverlayInput event{{x, y}, {int(x), int(y)}, 1, kind, int(author), gesture, 0, nullptr, 0};
    int keyEditGroup = MONDRIAN_OPENFX_KEY_EDIT_NONE;
    const auto status = mondrian_openfx_session_input_overlay(session, &geometry, &event,
        &edit, Edit::emit, nullptr, nullptr, 0, &redraw, &keyEditGroup, feedback.get(), &reported);
    require(keyEditGroup == MONDRIAN_OPENFX_KEY_EDIT_NONE, "legacy pen cannot return keyboard edit authority");
    return status;
  };
  const auto focus = input(MONDRIAN_OPENFX_OVERLAY_GAIN_FOCUS, 0, 0, false);
  require(focus == kOfxStatOK || focus == kOfxStatReplyDefault, "standard GainFocus path");
  require(input(MONDRIAN_OPENFX_OVERLAY_PEN_DOWN, 16, 24, true) == kOfxStatOK &&
          input(MONDRIAN_OPENFX_OVERLAY_PEN_MOTION, 32, 36, false) == kOfxStatOK && edit.count == 0,
          "the Viewer stages the edit until PenUp");
  require(mondrian_openfx_session_render_resolved(session, source.data(), output.data(), sizeof(output), &frame,
          &authored, 1, report.get(), nullptr, nullptr, nullptr, 0, nullptr) == 0 &&
          report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "Preview can replace pixels at the gesture's exact time");
  require(draw(direct) == kOfxStatOK, "Draw reads the same active edit draft");
  checkCrosshair(rgba, 32, 36, true);
  require(input(MONDRIAN_OPENFX_OVERLAY_PEN_UP, 32, 36, false) == kOfxStatOK &&
          edit.count == 1 && edit.x == 0.5 && edit.y == 0.75, "one typed edit at the actual normalized pointer coordinates");
  const auto close = mondrian_openfx_session_close_overlay(session, feedback.get(), &reported);
  require((close == kOfxStatOK || close == kOfxStatReplyDefault) && reported,
          "legacy interact closes through the ordinary Viewer");
  require(input(MONDRIAN_OPENFX_OVERLAY_PEN_MOTION, 32, 36, false) == kOfxStatReplyDefault &&
          edit.count == 1, "closed interact no longer accepts input");
  require(draw(direct) == kOfxStatOK, "same effect can create a fresh interact after closing");
  checkCrosshair(rgba, 16, 24, false);
  mondrian_openfx_session_destroy(session);
  std::puts("Official Custom V1 draws, stages one typed Viewer edit, and closes on the actual native owner");
}
