// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "viewer_overlay.h"
#include "render.h"
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <limits>
#include <string>

namespace MondrianOpenFx {
namespace {
bool finite(OfxPointD point) noexcept {
  return std::isfinite(point.x) && std::isfinite(point.y);
}

bool validColour(const OfxRGBAColourF& colour) noexcept {
  return std::isfinite(colour.r) && std::isfinite(colour.g) && std::isfinite(colour.b) &&
      colour.a >= 0 && colour.a <= 1;
}

bool validUtf8(const char* text, std::size_t size) noexcept {
  std::size_t offset = 0;
  while (offset < size) {
    const auto first = static_cast<unsigned char>(text[offset++]);
    if (first < 0x80) continue;
    if (first < 0xc2 || first > 0xf4) return false;
    const int tails = first < 0xe0 ? 1 : first < 0xf0 ? 2 : 3;
    if (static_cast<std::size_t>(tails) > size - offset) return false;
    std::uint32_t point = first & (0x7f >> (tails + 1));
    for (int index = 0; index < tails; ++index) {
      const auto tail = static_cast<unsigned char>(text[offset++]);
      if ((tail & 0xc0) != 0x80) return false;
      point = (point << 6) | (tail & 0x3f);
    }
    constexpr std::uint32_t minimum[]{0, 0x80, 0x800, 0x10000};
    if (point < minimum[tails] || point > 0x10ffff || (point >= 0xd800 && point <= 0xdfff)) return false;
  }
  return true;
}

OfxDrawContextHandle allocateContextHandle() noexcept {
  // The pointer-sized ABI handle is an opaque token. It is never dereferenced
  // and cannot accidentally select the next action if a stack address is reused.
  static std::atomic<std::uintptr_t> next{1};
  auto token = next.load(std::memory_order_relaxed);
  while (token != std::numeric_limits<std::uintptr_t>::max()) {
    if (next.compare_exchange_weak(token, token + 1, std::memory_order_relaxed)) {
      return reinterpret_cast<OfxDrawContextHandle>(token);
    }
  }
  return nullptr;
}

struct DrawScope {
  const OverlayView& view;
  OverlayDrawSink sink;
  OfxRGBAColourF colour;
  OfxDrawContextHandle handle;
  float lineWidth = 1;
  OfxDrawLineStipplePattern stipple = kOfxDrawLineStipplePatternSolid;
  bool failed = false;

  OfxStatus submit(OfxDrawPrimitive primitive, const OfxPointD* points, std::size_t count,
                   const char* text = nullptr, std::size_t bytes = 0, int alignment = 0) noexcept {
    if (failed || sink.commandCapacity == 0 || count > sink.pointCapacity || bytes > sink.textCapacity) {
      failed = true;
      return kOfxStatFailed;
    }
    if (!points || !std::all_of(points, points + count, [](OfxPointD point) { return finite(point); })) {
      return kOfxStatErrValue;
    }
    const OverlayCommand command{colour, lineWidth, stipple, primitive, points, count, text, bytes, alignment};
    if (!sink.emit(sink.context, command)) {
      failed = true;
      return kOfxStatFailed;
    }
    --sink.commandCapacity;
    sink.pointCapacity -= count;
    sink.textCapacity -= bytes;
    return kOfxStatOK;
  }
};

thread_local DrawScope* activeDraw = nullptr;

DrawScope* context(OfxDrawContextHandle handle) noexcept {
  // A callback on another thread or outside the action has no active Draw.
  return activeDraw && activeDraw->handle == handle ? activeDraw : nullptr;
}

OfxStatus getColour(OfxDrawContextHandle handle, OfxStandardColour colour, OfxRGBAColourF* value) {
  const auto* scope = context(handle);
  if (!scope) return kOfxStatFailed;
  if (!value || colour < kOfxStandardColourOverlayBackground || colour > kOfxStandardColourOverlayText) {
    return kOfxStatErrValue;
  }
  *value = scope->view.palette[static_cast<std::size_t>(colour)];
  return kOfxStatOK;
}

OfxStatus setColour(OfxDrawContextHandle handle, const OfxRGBAColourF* colour) {
  auto* scope = context(handle);
  if (!scope) return kOfxStatFailed;
  if (scope->failed) return kOfxStatFailed;
  if (!colour || !validColour(*colour)) return kOfxStatErrValue;
  scope->colour = *colour;
  return kOfxStatOK;
}

OfxStatus setLineWidth(OfxDrawContextHandle handle, float width) {
  auto* scope = context(handle);
  if (!scope) return kOfxStatFailed;
  if (!std::isfinite(width) || width < 0) return kOfxStatErrValue;
  scope->lineWidth = width;
  return kOfxStatOK;
}

OfxStatus setLineStipple(OfxDrawContextHandle handle, OfxDrawLineStipplePattern stipple) {
  auto* scope = context(handle);
  if (!scope) return kOfxStatFailed;
  if (stipple < kOfxDrawLineStipplePatternSolid || stipple > kOfxDrawLineStipplePatternDotDash) {
    return kOfxStatErrValue;
  }
  scope->stipple = stipple;
  return kOfxStatOK;
}

bool validPrimitive(OfxDrawPrimitive primitive, int count) noexcept {
  switch (primitive) {
  case kOfxDrawPrimitiveLines: return count >= 2 && count % 2 == 0;
  case kOfxDrawPrimitiveLineStrip:
  case kOfxDrawPrimitiveLineLoop: return count >= 2;
  case kOfxDrawPrimitiveRectangle:
  case kOfxDrawPrimitiveEllipse: return count == 2;
  case kOfxDrawPrimitivePolygon: return count >= 3;
  default: return false;
  }
}

OfxStatus draw(OfxDrawContextHandle handle, OfxDrawPrimitive primitive, const OfxPointD* points, int count) {
  auto* scope = context(handle);
  if (!scope) return kOfxStatFailed;
  if (!validPrimitive(primitive, count)) return kOfxStatErrValue;
  return scope->submit(primitive, points, static_cast<std::size_t>(count));
}

OfxStatus drawText(OfxDrawContextHandle handle, const char* text, const OfxPointD* position, int alignment) {
  auto* scope = context(handle);
  if (!scope || scope->failed) return kOfxStatFailed;
  constexpr int alignmentMask = kOfxDrawTextAlignmentLeft | kOfxDrawTextAlignmentRight |
      kOfxDrawTextAlignmentTop | kOfxDrawTextAlignmentBottom | kOfxDrawTextAlignmentBaseline;
  if (!text || (alignment & ~alignmentMask) != 0) return kOfxStatErrValue;
  const auto limit = std::min(scope->sink.textCapacity,
      static_cast<std::size_t>(MONDRIAN_OPENFX_MAX_STRING_BYTES));
  std::size_t bytes = 0;
  while (bytes < limit && text[bytes]) ++bytes;
  if (text[bytes]) {
    scope->failed = true;
    return kOfxStatFailed;
  }
  if (!validUtf8(text, bytes)) return kOfxStatErrValue;
  return scope->submit(kOfxDrawPrimitiveLines, position, 1, text, bytes, alignment);
}
}

const OfxDrawSuiteV1* viewerDrawSuite() noexcept {
  static const OfxDrawSuiteV1 suite{getColour, setColour, setLineWidth, setLineStipple, draw, drawText};
  return &suite;
}

bool validOverlayView(const OverlayView& view) noexcept {
  return std::isfinite(view.time) && finite(view.renderScale) && finite(view.pixelScale) &&
      finite(view.viewportSize) && view.viewportSize.x > 0 && view.viewportSize.y > 0 &&
      view.renderScale.x > 0 && view.renderScale.y > 0 && view.pixelScale.x > 0 && view.pixelScale.y > 0 &&
      std::all_of(view.palette.begin(), view.palette.end(), validColour);
}

ViewerOverlay::ViewerOverlay(OFX::Host::Interact::Descriptor& descriptor, OfxImageEffectHandle effect,
                             const OverlayView& view)
    : Instance(descriptor, effect), _view(view) {
  _argProperties.createProperty({kOfxInteractPropDrawContext,
      OFX::Host::Property::ePointer, 1, true, nullptr});
}

ViewerOverlay::~ViewerOverlay() { destroyInstanceAction(); }

OfxStatus ViewerOverlay::draw(const OverlayView& view, const OverlayDrawSink* sink) {
  if (activeDraw) return kOfxStatFailed;
  _view = view;
  if (getState() != OFX::Host::Interact::eCreated) {
    const auto created = createInstanceAction();
    if (created != kOfxStatOK && created != kOfxStatReplyDefault) {
      takeRedraw();
      return created;
    }
  }
  if (!sink) return drawAction(view.time, view.renderScale);
  const auto handle = allocateContextHandle();
  if (!handle) return kOfxStatFailed;
  DrawScope scope{view, *sink, view.palette[kOfxStandardColourOverlayActive], handle};
  struct EndDraw {
    OFX::Host::Property::Set& args;
    ~EndDraw() {
      activeDraw = nullptr;
      try { args.setPointerProperty(kOfxInteractPropDrawContext, nullptr); }
      catch (...) { /* The action handle has already lost its authority. */ }
    }
  } end{_argProperties};
  _argProperties.setPointerProperty(kOfxInteractPropDrawContext, handle);
  activeDraw = &scope;
  const auto status = drawAction(view.time, view.renderScale);
  return scope.failed && (status == kOfxStatOK || status == kOfxStatReplyDefault) ? kOfxStatFailed : status;
}

OfxStatus ViewerOverlay::input(const OverlayView& view, const MondrianOpenFxOverlayInput& event) {
  if (getState() != OFX::Host::Interact::eCreated || activeDraw) return kOfxStatFailed;
  _view = view;
  if (event.kind == MONDRIAN_OPENFX_OVERLAY_LOSE_FOCUS) return loseFocus();
  if (event.kind == MONDRIAN_OPENFX_OVERLAY_GAIN_FOCUS) {
    if (_focused) return kOfxStatReplyDefault;
    const auto status = gainFocusAction(view.time, view.renderScale);
    _focused = status == kOfxStatOK || status == kOfxStatReplyDefault;
    return status;
  }
  if (!_focused) return kOfxStatReplyDefault;
  if (event.kind >= MONDRIAN_OPENFX_OVERLAY_KEY_DOWN &&
      event.kind <= MONDRIAN_OPENFX_OVERLAY_KEY_UP) {
    if (event.key_symbol < 0 || event.key_text_bytes > MONDRIAN_OPENFX_MAX_STRING_BYTES ||
        (event.key_text_bytes && (!event.key_text ||
          std::memchr(event.key_text, 0, event.key_text_bytes) ||
          !validUtf8(event.key_text, event.key_text_bytes)))) return kOfxStatErrValue;
    std::string text(event.key_text_bytes ? event.key_text : "", event.key_text_bytes);
    switch (event.kind) {
      case MONDRIAN_OPENFX_OVERLAY_KEY_DOWN:
        return keyDownAction(view.time, view.renderScale, event.key_symbol, text.data());
      case MONDRIAN_OPENFX_OVERLAY_KEY_REPEAT:
        return keyRepeatAction(view.time, view.renderScale, event.key_symbol, text.data());
      default:
        return keyUpAction(view.time, view.renderScale, event.key_symbol, text.data());
    }
  }
  const OfxPointD canonical{event.canonical[0], event.canonical[1]};
  const OfxPointI viewport{event.viewport[0], event.viewport[1]};
  if (!finite(canonical) || !std::isfinite(event.pressure) || event.pressure < 0 ||
      event.pressure > 1) return kOfxStatErrValue;
  switch (event.kind) {
  case MONDRIAN_OPENFX_OVERLAY_PEN_DOWN:
    return penDownAction(view.time, view.renderScale, canonical, viewport, event.pressure);
  case MONDRIAN_OPENFX_OVERLAY_PEN_MOTION:
    return penMotionAction(view.time, view.renderScale, canonical, viewport, event.pressure);
  case MONDRIAN_OPENFX_OVERLAY_PEN_UP:
    return penUpAction(view.time, view.renderScale, canonical, viewport, event.pressure);
  default:
    return kOfxStatErrValue;
  }
}

OfxStatus ViewerOverlay::loseFocus() {
  if (!_focused) return kOfxStatReplyDefault;
  _focused = false;
  return loseFocusAction(_view.time, _view.renderScale);
}

bool ViewerOverlay::takeRedraw() noexcept { return _redraw.exchange(false); }

#ifdef kOfxInteractPropViewportSize
void ViewerOverlay::getViewportSize(double& x, double& y) const { x = _view.viewportSize.x; y = _view.viewportSize.y; }
#endif
void ViewerOverlay::getPixelScale(double& x, double& y) const { x = _view.pixelScale.x; y = _view.pixelScale.y; }
void ViewerOverlay::getBackgroundColour(double& r, double& g, double& b) const {
  const auto& colour = _view.palette[kOfxStandardColourOverlayBackground];
  r = colour.r; g = colour.g; b = colour.b;
}
bool ViewerOverlay::getSuggestedColour(double&, double&, double&) const { return false; }
OfxStatus ViewerOverlay::swapBuffers() { return kOfxStatReplyDefault; }
OfxStatus ViewerOverlay::redraw() { _redraw.store(true); return kOfxStatOK; }
}
