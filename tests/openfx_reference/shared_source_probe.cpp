// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Two real named clips consume the same complete producer. Request a cold ROI
// first; the second clip must not cause another producer execution in the host.
#include "ofxCore.h"
#include "ofxImageEffect.h"
#include "ofxPixels.h"
#include "ofxProperty.h"
#include <array>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>

namespace {
OfxHost* host = nullptr;
const OfxPropertySuiteV1* property = nullptr;
const OfxImageEffectSuiteV1* image = nullptr;
void setHost(OfxHost* value) { host = value; }
bool log(const char* action) {
  const char* path = std::getenv("MONDRIAN_OPENFX_SHARED_SOURCE_LOG");
  if (!path) { return false; }
  FILE* file = std::fopen(path, "ab");
  if (!file) { return false; }
  const bool written = std::fprintf(file, "%s\n", action) > 0;
  return std::fclose(file) == 0 && written;
}
bool parMode() {
  const char* mode = std::getenv("MONDRIAN_OPENFX_SOURCE_DELIVERY_SAMPLING");
  return mode && !std::strcmp(mode, "par");
}
std::array<double, 4> rod(double time) {
  if (time < 1) { return {-2, -2, 10, 4}; }
  if (time < 3) { return {.125, 1e-300, 1.875, 1e-200}; }
  return {.5, .5, .5, 1.5};
}
std::array<int, 4> bounds(double time) {
  if (time < 1) { return parMode() ? std::array<int, 4>{-1, -2, 4, 3}
                                  : std::array<int, 4>{-2, -2, 10, 4}; }
  return {0, 0, parMode() ? 1 : 2, 1};
}
bool geometry(OfxImageClipHandle clip, double time) {
  OfxRectD actual{};
  return image->clipGetRegionOfDefinition(clip, time, &actual) == kOfxStatOK &&
      std::array<double, 4>{actual.x1, actual.y1, actual.x2, actual.y2} == rod(time);
}
struct View {
  OfxPropertySetHandle handle = nullptr;
  OfxRGBAColourF* data = nullptr;
  int stride = 0;
  std::array<int, 4> window{}, support{};
  std::string uid;
  ~View() { if (handle) { image->clipReleaseImage(handle); } }
  bool fetch(OfxImageClipHandle clip, double time, const OfxRectD* region = nullptr) {
    void* pointer = nullptr;
    char* identity = nullptr;
    double par = 0;
    if (image->clipGetImage(clip, time, region, &handle) != kOfxStatOK || !handle ||
        property->propGetPointer(handle, kOfxImagePropData, 0, &pointer) != kOfxStatOK || !pointer ||
        property->propGetInt(handle, kOfxImagePropRowBytes, 0, &stride) != kOfxStatOK || stride == 0 ||
        property->propGetIntN(handle, kOfxImagePropBounds, 4, window.data()) != kOfxStatOK ||
        property->propGetIntN(handle, kOfxImagePropRegionOfDefinition, 4, support.data()) != kOfxStatOK ||
        property->propGetDouble(handle, kOfxImagePropPixelAspectRatio, 0, &par) != kOfxStatOK ||
        par != (parMode() ? 1.5 : 1.) ||
        property->propGetString(handle, kOfxImagePropUniqueIdentifier, 0, &identity) != kOfxStatOK || !identity) {
      return false;
    }
    data = static_cast<OfxRGBAColourF*>(pointer);
    uid = identity;
    return true;
  }
  OfxRGBAColourF& at(int x, int y) const {
    auto* row = reinterpret_cast<char*>(data) + (y - window[1]) * stride;
    return reinterpret_cast<OfxRGBAColourF*>(row)[x - window[0]];
  }
};
bool equal(OfxRGBAColourF a, OfxRGBAColourF b) {
  return a.r == b.r && a.g == b.g && a.b == b.b && a.a == b.a;
}
bool readableRegion(const View& view, const View& whole) {
  // A cold region may own a different mapping from a later complete fetch.
  // Content identity and every action-scoped lease survive that upgrade;
  // its address and physical stride belong to its own backing.
  if (view.uid != whole.uid || view.stride >= 0 ||
      -int64_t(view.stride) < int64_t(view.window[2] - view.window[0]) * sizeof(OfxRGBAColourF) ||
      view.window[0] < whole.window[0] || view.window[1] < whole.window[1] ||
      view.window[2] > whole.window[2] || view.window[3] > whole.window[3]) { return false; }
  for (int y = view.window[1]; y < view.window[3]; ++y) {
    for (int x = view.window[0]; x < view.window[2]; ++x) {
      if (!equal(view.at(x, y), whole.at(x, y))) { return false; }
    }
  }
  return true;
}
bool absent(OfxImageClipHandle clip, double time) {
  OfxPropertySetHandle value = nullptr;
  const auto status = image->clipGetImage(clip, time, nullptr, &value);
  if (value) { image->clipReleaseImage(value); return false; }
  return status == kOfxStatFailed;
}
bool render(OfxImageEffectHandle handle, double time) {
  OfxImageClipHandle first = nullptr, second = nullptr, output = nullptr;
  if (image->clipGetHandle(handle, "Source", &first, nullptr) != kOfxStatOK ||
      image->clipGetHandle(handle, "Peer", &second, nullptr) != kOfxStatOK ||
      image->clipGetHandle(handle, "Output", &output, nullptr) != kOfxStatOK ||
      !geometry(first, time) || !geometry(second, time)) { return false; }
  View result;
  if (!result.fetch(output, time) || result.window != std::array<int, 4>{0, 0, 4, 3}) { return false; }
  OfxRGBAColourF sum{0, 0, 0, 0};
  if (time >= 3) {
    if (!absent(first, time) || !absent(second, time)) { return false; }
  } else {
    const bool tiny = time >= 1;
    const OfxRectD demand = tiny ? OfxRectD{.125, 1e-300, 1., 1e-200}
                                : OfxRectD{-1.5, -1.5, -.5, -.5};
    const auto subset = tiny ? std::array<int, 4>{0, 0, 1, 1}
                            : parMode() ? std::array<int, 4>{-1, -1, 0, 0}
                                        : std::array<int, 4>{-2, -2, 0, 0};
    const auto complete = bounds(time);
    View cold, whole, peer;
    // Deliberately no full image fetch on either clip before this call.
    if (!cold.fetch(first, time, &demand) || cold.window != subset || cold.support != complete ||
        !whole.fetch(first, time) || whole.window != complete || whole.support != complete ||
        !readableRegion(cold, whole) ||
        !peer.fetch(second, time) || peer.window != complete || peer.support != complete ||
        !readableRegion(whole, whole) || !readableRegion(peer, peer)) { return false; }
    for (int y = complete[1]; y < complete[3]; ++y) {
      for (int x = complete[0]; x < complete[2]; ++x) {
        if (!equal(whole.at(x, y), peer.at(x, y))) { return false; }
      }
    }
    std::atomic<bool> valid{true};
    std::array<std::thread, 8> readers;
    for (size_t i = 0; i < readers.size(); ++i) {
      readers[i] = std::thread([&, i] {
        View view;
        const auto& full = i % 2 ? peer : whole;
        if (!view.fetch(i % 2 ? second : first, time, &demand) ||
            view.window != subset || view.support != complete ||
            !readableRegion(view, full)) { valid.store(false); }
      });
    }
    for (auto& reader : readers) { reader.join(); }
    if (!valid.load() || !readableRegion(cold, whole) ||
        !log("cold-then-full-and-peer")) { return false; }
    const auto a = whole.at(complete[0], complete[1]);
    const auto b = peer.at(complete[0], complete[1]);
    sum = {a.r + b.r, a.g + b.g, a.b + b.b, a.a + b.a};
  }
  for (int y = 0; y < 3; ++y) for (int x = 0; x < 4; ++x) { result.at(x, y) = sum; }
  return geometry(first, time) && geometry(second, time) && log("shared-consumer-rendered");
}
OfxStatus entry(const char* action, const void* raw, OfxPropertySetHandle in, OfxPropertySetHandle out) {
  try {
    if (!log(action)) { return kOfxStatFailed; }
    if (!std::strcmp(action, kOfxActionLoad)) {
      property = static_cast<const OfxPropertySuiteV1*>(host->fetchSuite(host->host, kOfxPropertySuite, 1));
      image = static_cast<const OfxImageEffectSuiteV1*>(host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
      return property && image ? kOfxStatOK : kOfxStatErrMissingHostFeature;
    }
    if (!std::strcmp(action, kOfxActionUnload)) { return kOfxStatOK; }
    if (!std::strcmp(action, kOfxActionCreateInstance) ||
        !std::strcmp(action, kOfxActionDestroyInstance)) { return kOfxStatOK; }
    const auto handle = static_cast<OfxImageEffectHandle>(const_cast<void*>(raw));
    OfxPropertySetHandle props = nullptr;
    if (image->getPropertySet(handle, &props) != kOfxStatOK) { return kOfxStatErrBadHandle; }
    if (!std::strcmp(action, kOfxActionDescribe)) {
      property->propSetString(props, kOfxPropLabel, 0, "Shared complete producer probe");
      property->propSetString(props, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextGeneral);
      property->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat);
      property->propSetInt(props, kOfxImageEffectPropTemporalClipAccess, 0, 1);
      property->propSetInt(props, kOfxImageEffectPropSupportsMultiResolution, 0, 1);
      property->propSetInt(props, kOfxImageEffectPropSupportsTiles, 0, 1);
      return kOfxStatOK;
    }
    if (!std::strcmp(action, kOfxImageEffectActionDescribeInContext)) {
      for (const char* name : {"Output", "Source", "Peer"}) {
        OfxPropertySetHandle clip = nullptr;
        if (image->clipDefine(handle, name, &clip) != kOfxStatOK) { return kOfxStatFailed; }
        property->propSetString(clip, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA);
        property->propSetInt(clip, kOfxImageEffectPropSupportsTiles, 0, 1);
        property->propSetInt(clip, kOfxImageEffectPropTemporalClipAccess, 0, std::strcmp(name, "Output") ? 1 : 0);
      }
      return kOfxStatOK;
    }
    double time = 0;
    if (!std::strcmp(action, kOfxImageEffectActionGetRegionOfDefinition)) {
      const double output[]{0, 0, parMode() ? 12. : 4., parMode() ? 4.5 : 3.};
      return property->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, output);
    }
    if (!std::strcmp(action, kOfxImageEffectActionGetFramesNeeded)) {
      if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return kOfxStatFailed; }
      for (const char* name : {"Source", "Peer"}) {
        OfxImageClipHandle clip = nullptr;
        OfxPropertySetHandle forbidden = nullptr;
        if (image->clipGetHandle(handle, name, &clip, nullptr) != kOfxStatOK ||
            !geometry(clip, time) || !geometry(clip, time) ||
            image->clipGetImage(clip, time, nullptr, &forbidden) != kOfxStatFailed || forbidden) {
          if (forbidden) { image->clipReleaseImage(forbidden); }
          return kOfxStatFailed;
        }
      }
      return kOfxStatReplyDefault;
    }
    if (!std::strcmp(action, kOfxImageEffectActionRender)) {
      double scale[2]{};
      return property->propGetDouble(in, kOfxPropTime, 0, &time) == kOfxStatOK &&
          property->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) == kOfxStatOK &&
          scale[0] == (parMode() ? .5 : 1.) && scale[1] == (parMode() ? 2. / 3. : 1.) &&
          render(handle, time) ? kOfxStatOK : kOfxStatFailed;
    }
    return kOfxStatReplyDefault;
  } catch (...) { return kOfxStatFailed; }
}
OfxPlugin plugin{kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.shared-source", 1, 0, setHost, entry};
}
extern "C" {
OfxExport int OfxGetNumberOfPlugins() { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &plugin : nullptr; }
}
