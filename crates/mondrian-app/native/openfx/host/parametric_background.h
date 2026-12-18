// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#pragma once

#include "legacy_gl_surface.h"
#include "ofxImageEffect.h"
#include "ofxhPropertySuite.h"
#include "ofxhInteract.h"

namespace MondrianOpenFx {

struct ParametricBackgroundView {
  std::array<double, 4> bounds;  // x-min, y-min, x-max, y-max in parameter units.
  std::uint32_t width;
  std::uint32_t height;
  OfxTime time;
  OfxPointD renderScale;
};

// Owned by the effect's native worker. The entry point and effect must remain
// valid until this object is closed. Only Describe, Create, Draw and Destroy
// reach the background interact.
class ParametricBackground {
  class Interact;
  LegacyGlSurface surface_;
  OFX::Host::Interact::Descriptor descriptor_;
  std::unique_ptr<Interact> instance_;
  OfxImageEffectHandle effect_;

public:
  ParametricBackground(OfxPluginEntryPoint&, OfxImageEffectHandle);
  ~ParametricBackground();
  OfxStatus draw(const ParametricBackgroundView&, std::uint8_t* rgba, std::size_t bytes, bool& redraw);
};

}
