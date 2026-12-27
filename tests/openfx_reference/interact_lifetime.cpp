// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause

#include "ofxCore.h"
#include "ofxProperty.h"
#include "ofxImageEffect.h"
#include "ofxInteract.h"
#include "ofxhPropertySuite.h"
#include "ofxhInteract.h"
#include <cstdio>
#include <cstdlib>
#include <cstring>

namespace {
namespace Interact = OFX::Host::Interact;
namespace Property = OFX::Host::Property;

void require(bool condition, const char* message) {
  if (!condition) {
    std::fprintf(stderr, "%s\n", message);
    std::exit(1);
  }
}

struct Trace {
  OfxStatus createStatus = kOfxStatOK;
  OfxStatus destroyStatus = kOfxStatOK;
  int create = 0;
  int draw = 0;
  int destroy = 0;
  bool effectAlive = true;
  const void* handle = nullptr;
  double expectedScale = 2.0;
};

Trace* trace = nullptr;

OfxStatus entry(const char* action, const void* handle, OfxPropertySetHandle input, OfxPropertySetHandle) {
  if (std::strcmp(action, kOfxActionDescribe) == 0) return kOfxStatOK;
  if (std::strcmp(action, kOfxActionCreateInstance) == 0) {
    ++trace->create;
    trace->handle = handle;
    return trace->createStatus;
  }
  const auto* property = static_cast<const OfxPropertySuiteV1*>(Property::GetSuite(1));
  if (std::strcmp(action, kOfxInteractActionDraw) == 0) {
    ++trace->draw;
    double scale = 0;
    require(handle == trace->handle &&
        property->propGetDouble(input, kOfxInteractPropPixelScale, 0, &scale) == kOfxStatOK &&
        scale == trace->expectedScale, "Draw did not observe the view on the same handle");
    return kOfxStatOK;
  }
  if (std::strcmp(action, kOfxActionDestroyInstance) != 0) return kOfxStatReplyDefault;

  ++trace->destroy;
  require(trace->create > 0, "Destroy ran despite no Create");
  require(trace->effectAlive && handle == trace->handle,
      "Destroy lost the original interact or associated effect");
  const auto* interact = static_cast<const OfxInteractSuiteV1*>(Interact::GetSuite(1));
  OfxPropertySetHandle props = nullptr;
  void* effect = nullptr;
  double scale = 0;
  const auto live = static_cast<OfxInteractHandle>(const_cast<void*>(handle));
  require(interact->interactGetPropertySet(live, &props) == kOfxStatOK &&
      property->propGetPointer(props, kOfxPropEffectInstance, 0, &effect) == kOfxStatOK &&
      effect == trace &&
      property->propGetDouble(props, kOfxInteractPropPixelScale, 0, &scale) == kOfxStatOK &&
      scale == trace->expectedScale, "Destroy did not retain the effect and concrete geometry hooks");
  double prefix[] = {-1, -2, -3};
  require(property->propGetDoubleN(props, kOfxInteractPropPixelScale, 0, prefix) == kOfxStatOK &&
      prefix[0] == -1 && prefix[1] == -2 && prefix[2] == -3,
      "An empty Interact geometry read wrote to the destination");
  require(property->propGetDoubleN(props, kOfxInteractPropPixelScale, 1, prefix) == kOfxStatOK &&
      prefix[0] == scale && prefix[1] == -2 && prefix[2] == -3,
      "An Interact geometry prefix wrote beyond the requested component");
  prefix[0] = -1;
  require(property->propGetDoubleN(props, kOfxInteractPropSuggestedColour, 1, prefix) == kOfxStatReplyDefault &&
      prefix[0] == -1 && prefix[1] == -2 && prefix[2] == -3,
      "An unavailable suggested colour modified the destination");
  return trace->destroyStatus;
}

class TestInteract final : public Interact::Instance {
public:
  TestInteract(Interact::Descriptor& descriptor, Trace& effect)
      : Instance(descriptor, &effect) {}
  ~TestInteract() override { destroyInstanceAction(); }

#ifdef kOfxInteractPropViewportSize
  void getViewportSize(double& width, double& height) const override { width = 640; height = 480; }
#endif
  double viewScale = 2.0;
  void getPixelScale(double& x, double& y) const override { x = viewScale; y = 3.0; }
  void getBackgroundColour(double& r, double& g, double& b) const override { r = g = b = 0; }
  bool getSuggestedColour(double& r, double& g, double& b) const override {
    r = g = b = 0.25;
    return false;
  }
  OfxStatus swapBuffers() override { return kOfxStatReplyDefault; }
  OfxStatus redraw() override { return kOfxStatOK; }
};
}

int main() {
  Interact::Descriptor descriptor;
  descriptor.setEntryPoint(&entry);
  require(descriptor.describe(8, true) == kOfxStatOK, "Interact Describe failed");
  Trace uncreated;
  trace = &uncreated;
  {
    TestInteract unused(descriptor, uncreated);
    require(unused.drawAction(0, {1, 1}) == kOfxStatFailed, "Draw was admitted before Create");
  }
  require(uncreated.destroy == 0, "Destroy dispatched for an unused Interact");

  Trace refused;
  refused.createStatus = kOfxStatFailed;
  trace = &refused;
  {
    TestInteract instance(descriptor, refused);
    require(instance.createInstanceAction() == kOfxStatFailed, "Create refusal changed status");
    require(instance.createInstanceAction() == kOfxStatFailed, "Refused Create was repeated");
  }
  require(refused.create == 1 && refused.destroy == 0, "Refused Create leaked lifecycle callbacks");

  Trace accepted;
  accepted.createStatus = kOfxStatErrMemory;
  trace = &accepted;
  {
    TestInteract instance(descriptor, accepted);
    require(instance.createInstanceAction() == kOfxStatErrMemory, "Memory refusal changed status");
    accepted.createStatus = kOfxStatReplyDefault;
    require(instance.createInstanceAction() == kOfxStatReplyDefault, "A caller could not retry a memory refusal");
    require(instance.createInstanceAction() == kOfxStatFailed, "Successful Create was repeated");
    require(instance.drawAction(0, {1, 1}) == kOfxStatOK, "Draw failed on the first view");
    accepted.expectedScale = instance.viewScale = 4.0;
    require(instance.drawAction(1, {1, 1}) == kOfxStatOK, "Draw failed on the next view");
    accepted.destroyStatus = kOfxStatFailed;
    require(instance.destroyInstanceAction() == kOfxStatFailed, "Destroy error changed status");
    require(instance.destroyInstanceAction() == kOfxStatReplyDefault, "Destroy was repeated");
    require(instance.drawAction(2, {1, 1}) == kOfxStatFailed, "Closed Interact admitted Draw");
    accepted.effectAlive = false;
  }
  require(accepted.create == 2 && accepted.draw == 2 && accepted.destroy == 1,
      "The accepted lifetime did not issue the expected callbacks");

  Trace scoped;
  trace = &scoped;
  {
    TestInteract instance(descriptor, scoped);
    require(instance.createInstanceAction() == kOfxStatOK, "Scoped Create failed");
  }
  require(scoped.destroy == 1, "Concrete destruction did not retire the foreign Interact");
  std::puts("Interact lifecycle: four cases passed");
}
