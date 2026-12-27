// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#ifndef MONDRIAN_OPENFX_VIEWER_OVERLAY_H
#define MONDRIAN_OPENFX_VIEWER_OVERLAY_H

#include "ofxCore.h"
#include "ofxDrawSuite.h"
#include "ofxImageEffect.h"
#include "ofxInteract.h"
#include "ofxhPropertySuite.h"
#include "ofxhInteract.h"
#include <array>
#include <atomic>
#include <cstddef>

struct MondrianOpenFxOverlayInput;

namespace MondrianOpenFx {
struct OverlayView {
  OfxTime time;
  OfxPointD renderScale;
  OfxPointD pixelScale;
  OfxPointD viewportSize;
  std::array<OfxRGBAColourF, kOfxStandardColourOverlayText + 1> palette;
};

struct OverlayCommand {
  OfxRGBAColourF colour;
  float lineWidth;
  OfxDrawLineStipplePattern stipple;
  // Text supplies one anchor point. Shape commands supply a primitive.
  OfxDrawPrimitive primitive;
  const OfxPointD* points;
  std::size_t pointCount;
  const char* text;
  std::size_t textBytes;
  int textAlignment;
};

struct OverlayDrawSink {
  void* context;
  // Borrowed command and payload last only through emit. The caller publishes
  // its accumulated commands only when the Draw action returns kOfxStatOK.
  bool (*emit)(void*, const OverlayCommand&) noexcept;
  std::size_t commandCapacity;
  std::size_t pointCapacity;
  std::size_t textCapacity;
};

const OfxDrawSuiteV1* viewerDrawSuite() noexcept;
bool validOverlayView(const OverlayView&) noexcept;

class ViewerOverlay final : public OFX::Host::Interact::Instance {
  OverlayView _view;
  bool _focused = false;
  std::atomic<bool> _redraw{false};

public:
  ViewerOverlay(OFX::Host::Interact::Descriptor&, OfxImageEffectHandle, const OverlayView&);
  ~ViewerOverlay() override;
  // A null command sink is the legacy GL draw with an already current context.
  OfxStatus draw(const OverlayView&, const OverlayDrawSink*);
  OfxStatus input(const OverlayView&, const MondrianOpenFxOverlayInput&);
  OfxStatus loseFocus();
  bool takeRedraw() noexcept;

#ifdef kOfxInteractPropViewportSize
  void getViewportSize(double&, double&) const override;
#endif
  void getPixelScale(double&, double&) const override;
  void getBackgroundColour(double&, double&, double&) const override;
  bool getSuggestedColour(double&, double&, double&) const override;
  OfxStatus swapBuffers() override;
  OfxStatus redraw() override;
};
}
#endif
