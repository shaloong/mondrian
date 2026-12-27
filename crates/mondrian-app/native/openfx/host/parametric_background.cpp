// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "parametric_background.h"
#include <cmath>

namespace MondrianOpenFx {

class ParametricBackground::Interact final : public OFX::Host::Interact::Instance {
public:
  ParametricBackgroundView view;
  bool redrawRequested = false;

  Interact(OFX::Host::Interact::Descriptor& descriptor, OfxImageEffectHandle effect,
           const ParametricBackgroundView& initial)
      : Instance(descriptor, effect), view(initial) {}

#ifdef kOfxInteractPropViewportSize
  void getViewportSize(double& width, double& height) const override {
    width = view.width;
    height = view.height;
  }
#endif
  void getPixelScale(double& x, double& y) const override {
    x = (view.bounds[2] - view.bounds[0]) / view.width;
    y = (view.bounds[3] - view.bounds[1]) / view.height;
  }
  void getBackgroundColour(double& r, double& g, double& b) const override { r = g = b = 0; }
  bool getSuggestedColour(double&, double&, double&) const override { return false; }
  OfxStatus swapBuffers() override {
    // The host publishes the offscreen surface after the Draw action returns.
    return kOfxStatOK;
  }
  OfxStatus redraw() override {
    redrawRequested = true;
    return kOfxStatOK;
  }
};

ParametricBackground::ParametricBackground(OfxPluginEntryPoint& entry, OfxImageEffectHandle effect)
    : effect_(effect) {
  descriptor_.setEntryPoint(&entry);
}

ParametricBackground::~ParametricBackground() {
  if (!instance_) return;
  surface_.withCurrent([](void* state) {
    auto& self = *static_cast<ParametricBackground*>(state);
    self.instance_->destroyInstanceAction();
    return true;
  }, this);
}

OfxStatus ParametricBackground::draw(const ParametricBackgroundView& view, std::uint8_t* rgba,
                                     std::size_t bytes, bool& redraw) {
  redraw = false;
  if (!effect_ || !std::isfinite(view.time) || !std::isfinite(view.renderScale.x) ||
      !std::isfinite(view.renderScale.y) || view.renderScale.x <= 0 || view.renderScale.y <= 0)
    return kOfxStatFailed;
  struct Invocation {
    ParametricBackground& self;
    const ParametricBackgroundView& view;
    OfxStatus status = kOfxStatFailed;
  } invocation{*this, view};
  const bool drawn = surface_.draw(view.width, view.height, view.bounds, rgba, bytes, [](void* state) {
    auto& call = *static_cast<Invocation*>(state);
    auto& self = call.self;
    if (!self.instance_) {
      call.status = self.descriptor_.describe(8, true);
      if (call.status != kOfxStatOK && call.status != kOfxStatReplyDefault) return false;
      self.instance_ = std::make_unique<Interact>(self.descriptor_, self.effect_, call.view);
    }
    self.instance_->view = call.view;
    if (self.instance_->getState() != OFX::Host::Interact::eCreated) {
      call.status = self.instance_->createInstanceAction();
      if (call.status != kOfxStatOK && call.status != kOfxStatReplyDefault) return false;
    }
    self.instance_->redrawRequested = false;
    call.status = self.instance_->drawAction(call.view.time, call.view.renderScale);
    return call.status == kOfxStatOK;
  }, &invocation);
  redraw = drawn && instance_->redrawRequested;
  // A surface failure has no plugin status. Preserve an explicit action
  // refusal (including ErrMemory) without publishing its partial raster.
  if (drawn) return kOfxStatOK;
  return invocation.status == kOfxStatOK ? kOfxStatFailed : invocation.status;
}
}
