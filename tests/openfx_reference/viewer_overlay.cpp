// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "ofxhPluginCache.h"
#include "ofxhImageEffectAPI.h"
#include "host_descriptor.h"
#include "effect_instance.h"
#include "ofxKeySyms.h"
#include <array>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <memory>
#include <stdexcept>
#include <string>
#include <string_view>
#include <vector>

namespace {
using namespace MondrianOpenFx;
using OFX::Host::ImageEffect::ImageEffectPlugin;
using OFX::Host::ImageEffect::Instance;
using OFX::Host::ImageEffect::PluginCache;

void require(bool result, const char* message) {
  if (!result) throw std::runtime_error(message);
}

struct Capture {
  std::size_t count = 0;
  double viewScale;
  bool refuse = false;
};

bool capture(void* opaque, const OverlayCommand& command) noexcept {
  auto& result = *static_cast<Capture*>(opaque);
  if (result.refuse) return false;
  constexpr OfxDrawPrimitive expected[]{kOfxDrawPrimitiveLines, kOfxDrawPrimitiveLineStrip,
      kOfxDrawPrimitiveLineLoop, kOfxDrawPrimitiveRectangle, kOfxDrawPrimitivePolygon,
      kOfxDrawPrimitiveEllipse};
  if (command.colour.r != 0.5f || command.colour.a != 0.25f || command.lineWidth != 0 ||
      command.stipple != kOfxDrawLineStipplePatternDotDash || !command.points ||
      command.points[0].x != result.viewScale || command.points[0].y != 7.25) return false;
  if (result.count < 6) {
    if (command.text || command.primitive != expected[result.count] ||
        command.pointCount != (result.count == 4 ? 3u : 2u)) return false;
  } else if (result.count != 6 || command.pointCount != 1 || !command.text ||
             command.textBytes != 2 || std::memcmp(command.text, "\xce\xb1", 2) != 0 ||
             command.textAlignment != (kOfxDrawTextAlignmentCenterH | kOfxDrawTextAlignmentBaseline)) {
    return false;
  }
  ++result.count;
  return true;
}

void exercise(const char* binaryPath, const char* bundlePath) {
  MondrianOpenFx::Host host(MondrianOpenFx::Host::InputProfile::SingleSource,
                            MondrianOpenFx::Host::OverlaySupport::ViewerV2);
  PluginCache effects(host);
  OFX::Host::PluginCache plugins;
  effects.registerInCache(plugins);
  OFX::Host::PluginBinary binary(binaryPath, bundlePath, &plugins);
  require(!binary.isInvalid() && binary.getNPlugins() == 1, "load the native Overlay fixture");
  auto* plugin = dynamic_cast<ImageEffectPlugin*>(&binary.getPlugin(0));
  require(plugin && plugin->getIdentifier() == "org.mondrian.fixture.viewer-overlay",
      "select the exact Overlay fixture");
  FrameState frame;
  frame.info.width = frame.info.height = 16;
  frame.info.project_width = frame.info.project_height = 16;
  frame.info.frame = 7.25;
  frame.info.first_frame = 0;
  frame.info.last_frame = 12;
  frame.info.frame_rate = 24;
  frame.info.project_pixel_aspect_ratio = frame.info.pixel_aspect_ratio = 1;
  frame.info.render_scale[0] = frame.info.render_scale[1] = 1;
  std::unique_ptr<Instance> instance(plugin->createInstance(kOfxImageEffectContextGenerator, &frame));
  require(instance && instance->createInstanceAction() == kOfxStatOK, "create the actual native effect");
  auto* owner = dynamic_cast<FilterEffectInstance*>(instance.get());
  require(owner, "the actual FilterEffectInstance should own the Overlay");

  // The interact observes a rendered publication. Bind real Output storage
  // for that action, then retire all borrowed image access before Draw.
  require(instance->getClipPreferences(), "negotiate the fixture's Output clip");
  std::array<OfxRGBAColourF, 16 * 16> pixels{};
  const OfxRectI window{0, 0, frame.info.width, frame.info.height};
  const auto time = frame.info.frame;
  const auto scale = frame.renderScale();
  const auto accepted = [](OfxStatus status) {
    return status == kOfxStatOK || status == kOfxStatReplyDefault;
  };
  require(accepted(instance->beginRenderAction(time, time, 1, false, scale, false, false)),
          "begin the overlay's input frame");
  {
    const FrameBorrow borrowed(frame);
    require(frame.bindOutputTarget(pixels.data(), sizeof(pixels)), "bind the fixture's Output storage");
    frame.outputCanonicalRod = {0, 0, 16, 16};
    frame.outputPixelRod = frame.outputRenderWindow = window;
    frame.outputPixelCount = pixels.size();
    frame.outputRodReady = true;
    const ImageAccess imagesAvailable(frame, true, true);
    require(instance->renderAction(time, kOfxImageFieldNone, window, scale, false, false, false) == kOfxStatOK,
            "render the overlay's source frame");
    require(pixels.front().a == 1.0f && pixels.back().a == 1.0f, "plugin wrote Output pixels");
  }
  require(accepted(instance->endRenderAction(time, time, 1, false, scale, false, false)),
          "end the overlay's input frame");

  OverlayView view{7.25, {1, 1}, {2, 3}, {640, 480}, {}};
  view.palette[kOfxStandardColourOverlaySelected] = {0.5f, 0.75f, 0, 0.25f};
  struct Budget { std::size_t commands = 8, points = 16, textBytes = 8; };
  auto render = [&](Budget limit, bool refuse, OfxStatus expected, std::size_t count, bool expectsRedraw) {
    Capture result{0, view.pixelScale.x, refuse};
    const OverlayDrawSink sink{&result, &capture, limit.commands, limit.points, limit.textBytes};
    bool redraw = false;
    require(owner->drawViewerOverlay(view, &sink, redraw) == expected, "unexpected Overlay Draw status");
    require(result.count == count && redraw == expectsRedraw, "unexpected draw commands or redraw receipt");
  };
  view.time = 8;
  render({}, false, kOfxStatErrValue, 0, false);
  view.time = 7.25;
  const bool retriesMemory = std::getenv("MONDRIAN_OPENFX_VIEWER_RETRY_MEMORY") != nullptr;
  if (retriesMemory) {
    render({}, false, kOfxStatErrMemory, 0, false);
    render({}, false, kOfxStatErrMemory, 0, false);
  }
  render({}, false, kOfxStatOK, 7, true);
  view.pixelScale.x = 4;
  view.viewportSize.x = 480;
  render({}, false, kOfxStatOK, 7, false);
  render({2}, false, kOfxStatFailed, 2, false);
  render({8, 2}, false, kOfxStatFailed, 1, false);
  render({8, 16, 1}, false, kOfxStatFailed, 6, false);
  render({}, true, kOfxStatFailed, 0, false);
  struct KeyEdits { int count = 0; std::string label; };
  KeyEdits keyEdits;
  const auto emitKeyEdit = [](void* context, const char* name, size_t length, int kind,
      const double* value, const void*, size_t, const double* keyTime) -> int {
    auto& edits = *static_cast<KeyEdits*>(context);
    ++edits.count;
    return std::string_view(name, length) == "Amount" &&
        kind == MONDRIAN_OPENFX_PARAMETER_DOUBLE && value[0] == 0.625 && !keyTime;
  };
  const auto emitKeyLabel = [](void* context, const char* text, size_t length) -> int {
    static_cast<KeyEdits*>(context)->label.assign(text, length);
    return 1;
  };
  const auto input = [&](int kind, int symbol = 0, std::string_view text = {}, bool repaint = false) {
    MondrianOpenFxOverlayInput event{};
    event.kind = kind;
    event.key_symbol = symbol;
    event.key_text = text.data();
    event.key_text_bytes = text.size();
    event.authoring = kind >= MONDRIAN_OPENFX_OVERLAY_KEY_DOWN;
    bool redraw = false;
    const auto status = owner->inputViewerOverlay(view, event, &keyEdits, emitKeyEdit, nullptr,
        emitKeyLabel, false, redraw);
    require(redraw == repaint, "key action requests the expected Draw");
    return status;
  };
  require(input(MONDRIAN_OPENFX_OVERLAY_KEY_DOWN, kOfxKey_Unknown, "\xce\xb2") == kOfxStatReplyDefault,
      "unfocused key must be ignored");
  require(input(MONDRIAN_OPENFX_OVERLAY_GAIN_FOCUS) == kOfxStatReplyDefault, "focus the interact");
  require(input(MONDRIAN_OPENFX_OVERLAY_KEY_DOWN, kOfxKey_Unknown, "\xc2") == kOfxStatErrValue,
      "reject malformed UTF-8 before dispatch");
  require(input(MONDRIAN_OPENFX_OVERLAY_KEY_DOWN, kOfxKey_Unknown, "\xce\xb2", true) == kOfxStatOK &&
      keyEdits.count == 1 && keyEdits.label == "Adjust by key", "recognized key offers one labelled edit");
  require(input(MONDRIAN_OPENFX_OVERLAY_KEY_REPEAT, kOfxKey_Return) == kOfxStatReplyDefault &&
      keyEdits.count == 1, "declined repeat does not publish its staged write");
  require(input(MONDRIAN_OPENFX_OVERLAY_KEY_UP, kOfxKey_Return) == kOfxStatOK &&
      keyEdits.count == 1, "release dispatches without an edit");
  require(input(MONDRIAN_OPENFX_OVERLAY_LOSE_FOCUS) == kOfxStatOK, "lose focus before retirement");
  require(input(MONDRIAN_OPENFX_OVERLAY_KEY_UP, kOfxKey_Return) == kOfxStatReplyDefault,
      "no delivery after loss of focus");
  require(owner->closeViewerOverlay() == kOfxStatOK, "close before retiring the native effect");
  require(owner->closeViewerOverlay() == kOfxStatReplyDefault, "close is idempotent");
  render({}, false, kOfxStatOK, 7, true);
  instance.reset();

  const auto* path = std::getenv("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG");
  require(path, "the fixture must have a configured action log");
  std::ifstream log(std::filesystem::u8path(path));
  std::vector<std::string> actual;
  std::string action;
  while (std::getline(log, action)) actual.push_back(action);
  std::vector<std::string> expected{"effect-create", "overlay-describe", "overlay-create",
      "overlay-draw", "overlay-draw", "overlay-draw", "overlay-draw", "overlay-draw", "overlay-draw",
      "focus-gain", "key-down", "key-repeat", "key-up", "focus-loss", "overlay-destroy",
      "overlay-create", "overlay-draw", "overlay-destroy", "effect-destroy"};
  if (retriesMemory) {
    expected.insert(expected.begin() + 2, "overlay-create-memory");
    expected.insert(expected.begin() + 1, "overlay-describe-memory");
  }
  require(actual == expected,
      "callback order, V2 selection and concrete lifetime");
}
}

int main(int argc, char** argv) {
  try {
    require(argc == 3, "supply the binary path and bundle path");
    exercise(argv[1], argv[2]);
    std::puts("Native Viewer Overlay V2 draw, owner and budget controls passed");
  } catch (const std::exception& error) {
    std::fprintf(stderr, "%s\n", error.what());
    return 1;
  }
}
