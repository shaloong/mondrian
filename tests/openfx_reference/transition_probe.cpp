// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Independent image-suite consumer; not third-party compatibility evidence.
#include "ofxCore.h"
#include "ofxImageEffect.h"
#include "ofxParam.h"
#include "ofxProperty.h"
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#include <string>

namespace {
OfxHost* host = nullptr;
const OfxPropertySuiteV1* property = nullptr;
const OfxImageEffectSuiteV1* image = nullptr;
const OfxParameterSuiteV1* parameter = nullptr;
bool cachedInputDomains = false, inputsChanged = false;
int inputDomains[2][4]{};
void setHost(OfxHost* value) { host = value; }
bool mode(const char* value) {
  const char* configured = std::getenv("MONDRIAN_OPENFX_TRANSITION_MODE");
  return configured && !std::strcmp(configured, value);
}
bool groupProbe() {
  return mode("inspector_group") || mode("inspector_visibility") || mode("inspector_button");
}
bool scalar(OfxImageEffectHandle effect, const char* name, double time, double& value) {
  OfxParamSetHandle set = nullptr; OfxParamHandle param = nullptr;
  return image->getParamSet(effect, &set) == kOfxStatOK &&
      parameter->paramGetHandle(set, name, &param, nullptr) == kOfxStatOK &&
      parameter->paramGetValueAtTime(param, time, &value) == kOfxStatOK && std::isfinite(value);
}
bool inspectorGroupEnabledness(OfxImageEffectHandle effect) {
  OfxParamSetHandle set = nullptr;
  OfxParamHandle toggle = nullptr, group = nullptr;
  OfxPropertySetHandle props = nullptr;
  int enabled = 0;
  return image->getParamSet(effect, &set) == kOfxStatOK &&
      parameter->paramGetHandle(set, "EnableSampling", &toggle, nullptr) == kOfxStatOK &&
      parameter->paramGetHandle(set, "Sampling", &group, &props) == kOfxStatOK &&
      parameter->paramGetValue(toggle, &enabled) == kOfxStatOK &&
      (mode("inspector_visibility")
        ? property->propSetInt(props, kOfxParamPropSecret, 0, !enabled)
        : property->propSetInt(props, kOfxParamPropEnabled, 0, enabled)) == kOfxStatOK;
}
OfxStatus pressSamplingButton(OfxImageEffectHandle effect, OfxPropertySetHandle in, bool reject) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle scalar = nullptr, payload = nullptr;
  double time = 0, value = 0;
  const unsigned char marker = 42;
  const OfxBytes bytes{&marker, 1};
  if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      image->getParamSet(effect, &params) != kOfxStatOK ||
      parameter->paramGetHandle(params, "GroupedValue", &scalar, nullptr) != kOfxStatOK ||
      parameter->paramGetHandle(params, "ButtonKeys", &payload, nullptr) != kOfxStatOK ||
      parameter->paramGetValue(scalar, &value) != kOfxStatOK ||
      parameter->paramSetValue(scalar, value + 0.25) != kOfxStatOK ||
      parameter->paramSetValueAtTime(payload, time + 0.5, &bytes) != kOfxStatOK) {
    return kOfxStatFailed;
  }
  return reject ? kOfxStatFailed : kOfxStatOK;
}
bool hostParameter(OfxImageEffectHandle effect) {
  OfxParamSetHandle set = nullptr; OfxParamHandle param = nullptr; OfxPropertySetHandle props = nullptr;
  double before = 0, after = 0, minimum = -1, maximum = -1;
  char* label = nullptr;
  const auto displayRangeRemainsHostOwned = [&] {
    for (const char* name : {kOfxParamPropDisplayMin, kOfxParamPropDisplayMax}) {
      const double expected = !std::strcmp(name, kOfxParamPropDisplayMin) ? 0.0 : 1.0;
      const double other = 1.0 - expected;
      double retained = -1;
      if (property->propGetDouble(props, name, 0, &retained) != kOfxStatOK ||
          retained != expected ||
          property->propSetDouble(props, name, 0, expected) != kOfxStatOK ||
          property->propSetDoubleN(props, name, 1, &expected) != kOfxStatOK ||
          property->propSetDouble(props, name, 0, other) == kOfxStatOK ||
          property->propSetDoubleN(props, name, 1, &other) == kOfxStatOK ||
          property->propSetDouble(props, name, 1, expected) == kOfxStatOK ||
          property->propSetDoubleN(props, name, 2, &expected) == kOfxStatOK ||
          property->propReset(props, name) == kOfxStatOK ||
          property->propGetDouble(props, name, 0, &retained) != kOfxStatOK ||
          retained != expected) { return false; }
    }
    return true;
  };
  return image->getParamSet(effect, &set) == kOfxStatOK &&
      parameter->paramGetHandle(set, "Transition", &param, &props) == kOfxStatOK &&
      parameter->paramGetValue(param, &before) == kOfxStatOK && before >= 0 && before <= 1 &&
      property->propGetString(props, kOfxPropLabel, 0, &label) == kOfxStatOK && label && !std::strcmp(label, "Transition") &&
      property->propGetDouble(props, kOfxParamPropMin, 0, &minimum) == kOfxStatOK && minimum == 0 &&
      property->propGetDouble(props, kOfxParamPropMax, 0, &maximum) == kOfxStatOK && maximum == 1 &&
      parameter->paramSetValue(param, .875) == kOfxStatErrUnsupported &&
      property->propSetString(props, kOfxPropLabel, 0, "Plugin takeover") != kOfxStatOK &&
      property->propSetDouble(props, kOfxParamPropMin, 0, -1) != kOfxStatOK &&
      displayRangeRemainsHostOwned() &&
      parameter->paramGetValue(param, &after) == kOfxStatOK && after == before;
}
struct Image {
  OfxPropertySetHandle value = nullptr;
  void* data = nullptr;
  int stride = 0, bounds[4]{};
  double par = 0;
  ~Image() { if (value) { image->clipReleaseImage(value); } }
  bool fetch(OfxImageClipHandle clip, double time) {
    return image->clipGetImage(clip, time, nullptr, &value) == kOfxStatOK && value &&
        property->propGetPointer(value, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
        property->propGetInt(value, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK &&
        property->propGetIntN(value, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
        property->propGetDouble(value, kOfxImagePropPixelAspectRatio, 0, &par) == kOfxStatOK && par > 0;
  }
  float sample(double canonicalX, double canonicalY, double sx, double sy, int lane) const {
    const int x = static_cast<int>(std::floor(canonicalX * sx / par));
    const int y = static_cast<int>(std::floor(canonicalY * sy));
    if (x < bounds[0] || x >= bounds[2] || y < bounds[1] || y >= bounds[3]) { return 0; }
    const auto* row = reinterpret_cast<const float*>(static_cast<const char*>(data) + (y - bounds[1]) * stride);
    return row[4 * (x - bounds[0]) + lane];
  }
};
bool absentHistory(OfxImageClipHandle clip, bool pixelsFirst) {
  constexpr double time = -.5; // An explicit hole inside both selected input ranges.
  const auto pixels = [&] {
    OfxPropertySetHandle value = nullptr;
    const auto status = image->clipGetImage(clip, time, nullptr, &value);
    const bool absent = status == kOfxStatFailed && value == nullptr;
    if (value) { image->clipReleaseImage(value); }
    return absent;
  };
  const auto geometry = [&] {
    OfxRectD rod{};
    return image->clipGetRegionOfDefinition(clip, time, &rod) == kOfxStatOK &&
        rod.x1 == 0 && rod.y1 == 0 && rod.x2 == 0 && rod.y2 == 0;
  };
  for (int repeat = 0; repeat < 2; ++repeat) {
    if (pixelsFirst ? !(pixels() && geometry()) : !(geometry() && pixels())) { return false; }
  }
  return true;
}
OfxStatus render(OfxImageEffectHandle effect, OfxPropertySetHandle in) {
  double time = 0, amount = 0, offset = 0, tint = 0, scale[2]{}; int window[4]{};
  OfxImageClipHandle from = nullptr, to = nullptr, output = nullptr;
  Image a, b, out;
  if (!hostParameter(effect) || property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      !scalar(effect, "Transition", time, amount) || !scalar(effect, "SampleOffset", time, offset) ||
      property->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
      property->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK ||
      image->clipGetHandle(effect, "SourceFrom", &from, nullptr) != kOfxStatOK ||
      image->clipGetHandle(effect, "SourceTo", &to, nullptr) != kOfxStatOK ||
      image->clipGetHandle(effect, "Output", &output, nullptr) != kOfxStatOK) { return kOfxStatFailed; }
  if (mode("absent_history") &&
      (!absentHistory(from, amount >= .5) || !absentHistory(to, amount < .5))) { return kOfxStatFailed; }
  if (mode("advisory_range")) {
    for (auto clip : {from, to}) {
      OfxPropertySetHandle props = nullptr;
      double range[2]{};
      if (image->clipGetPropertySet(clip, &props) != kOfxStatOK ||
          property->propGetDoubleN(props, kOfxImageEffectPropFrameRange, 2, range) != kOfxStatOK ||
          range[0] != 1 || range[1] != 1) { return kOfxStatFailed; }
    }
  }
  if (
      !a.fetch(from, time + offset) ||
      !b.fetch(to, mode("same_history") ? time + offset : time - offset) ||
      !out.fetch(output, time)) { return kOfxStatFailed; }
  if (mode("progress_queries") || mode("nle")) {
    OfxParamSetHandle set = nullptr; OfxParamHandle progress = nullptr;
    double before = 0, after = 0, derivative = 0, integral = 0;
    constexpr double delta = 0.25; // Explicit fractional native query, independent of project defaults.
    if (image->getParamSet(effect, &set) != kOfxStatOK ||
        parameter->paramGetHandle(set, "Transition", &progress, nullptr) != kOfxStatOK ||
        parameter->paramGetValueAtTime(progress, time-delta, &before) != kOfxStatOK ||
        parameter->paramGetValueAtTime(progress, time+delta, &after) != kOfxStatOK ||
        parameter->paramGetDerivative(progress, time, &derivative) != kOfxStatOK ||
        parameter->paramGetIntegral(progress, time-delta, time+delta, &integral) != kOfxStatOK ||
        !std::isfinite(before) || !std::isfinite(after) || !std::isfinite(derivative) || !std::isfinite(integral) ||
        before < 0 || after > 1 || before > amount || after < amount ||
        (amount == 0 && !(after > amount)) || (amount == 1 && !(before < amount))) {
      return kOfxStatFailed;
    }
    if (amount > 0 && amount < 1 &&
        (!(before < amount && amount < after && derivative > 0) ||
         std::abs((after-before)/(2*delta)-derivative) > 1e-12 ||
         std::abs(integral-(before+after)*delta) > 1e-12)) { return kOfxStatFailed; }
  }
  char* aId = nullptr; char* bId = nullptr;
  if (property->propGetString(a.value, kOfxImagePropUniqueIdentifier, 0, &aId) != kOfxStatOK ||
      property->propGetString(b.value, kOfxImagePropUniqueIdentifier, 0, &bId) != kOfxStatOK ||
      !aId || !bId || !std::strcmp(aId, bId)) { return kOfxStatFailed; }
  if (mode("same_history")) {
    // Independent handles for the same two selected values must reuse content
    // identity, while the distinct clips must never share a cache entry/ID.
    Image againFrom, againTo;
    char* fromId = nullptr; char* toId = nullptr;
    if (!againFrom.fetch(from, time + offset) || !againTo.fetch(to, time + offset) ||
        property->propGetString(againFrom.value, kOfxImagePropUniqueIdentifier, 0, &fromId) != kOfxStatOK ||
        property->propGetString(againTo.value, kOfxImagePropUniqueIdentifier, 0, &toId) != kOfxStatOK ||
        !fromId || !toId || std::strcmp(aId, fromId) || std::strcmp(bId, toId)) { return kOfxStatFailed; }
  }
  char* aAlpha = nullptr; char* bAlpha = nullptr;
  if (property->propGetString(a.value, kOfxImageEffectPropPreMultiplication, 0, &aAlpha) != kOfxStatOK ||
      property->propGetString(b.value, kOfxImageEffectPropPreMultiplication, 0, &bAlpha) != kOfxStatOK ||
      !aAlpha || !bAlpha) { return kOfxStatFailed; }
  if (mode("nle") || groupProbe()) {
    // Complete NLE inputs retain their actual associated Float representation.
    if (std::strcmp(aAlpha, kOfxImagePreMultiplied) ||
        std::strcmp(bAlpha, kOfxImagePreMultiplied)) { return kOfxStatFailed; }
  } else if (std::strcmp(aAlpha, kOfxImageUnPreMultiplied) ||
             std::strcmp(bAlpha, kOfxImageOpaque)) { return kOfxStatFailed; }
  OfxPropertySetHandle inputImages[]{a.value,b.value};
  for (int i = 0; i < 2; ++i) {
    int domain[4]{};
    if (property->propGetIntN(inputImages[i], kOfxImagePropRegionOfDefinition, 4, domain) != kOfxStatOK ||
        (cachedInputDomains && !inputsChanged && std::memcmp(domain,inputDomains[i],sizeof(domain)))) { return kOfxStatFailed; }
    std::memcpy(inputDomains[i],domain,sizeof(domain));
  }
  cachedInputDomains = true; inputsChanged = false;
  if (window[0] < out.bounds[0] || window[1] < out.bounds[1] ||
      window[2] > out.bounds[2] || window[3] > out.bounds[3]) { return kOfxStatFailed; }
  if (mode("inspector_button") && !scalar(effect, "GroupedValue", time, tint)) {
    return kOfxStatFailed;
  }
  for (int y = window[1]; y < window[3]; ++y) {
    auto* row = reinterpret_cast<float*>(static_cast<char*>(out.data) + (y - out.bounds[1]) * out.stride);
    for (int x = window[0]; x < window[2]; ++x) {
      const double cx = (x + .5) * out.par / scale[0], cy = (y + .5) / scale[1];
      for (int lane = 0; lane < 4; ++lane) {
        const float av = a.sample(cx, cy, scale[0], scale[1], lane);
        const float bv = b.sample(cx, cy, scale[0], scale[1], lane);
        const auto value = (1 - amount) * av + amount * bv;
        row[4 * (x - out.bounds[0]) + lane] = static_cast<float>(value * (lane == 0 ? 1 + tint : 1));
      }
    }
  }
  return kOfxStatOK;
}
OfxStatus entry(const char* action, const void* raw, OfxPropertySetHandle in, OfxPropertySetHandle out) {
  if (mode("nle")) {
    if (const char* path = std::getenv("MONDRIAN_OPENFX_TRANSITION_RENDER_LOG")) {
      if (auto* stream = std::fopen(path, "ab")) {
        std::fprintf(stream, "%s\n", action); std::fclose(stream);
      }
    }
  }
  if (const char* path = std::getenv("MONDRIAN_OPENFX_TRANSITION_ACTION_LOG")) {
    if (auto* stream = std::fopen(path, "ab")) { std::fputc('A', stream); std::fclose(stream); }
  }
  if (!std::strcmp(action, kOfxActionLoad)) {
    property = static_cast<const OfxPropertySuiteV1*>(host->fetchSuite(host->host, kOfxPropertySuite, 1));
    image = static_cast<const OfxImageEffectSuiteV1*>(host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
    parameter = static_cast<const OfxParameterSuiteV1*>(host->fetchSuite(host->host, kOfxParameterSuite, 1));
    if (!property || !image || !parameter) { return kOfxStatErrMissingHostFeature; }
    int count = 0, multiplePARs = 0; bool transition = false;
    if (property->propGetDimension(host->host, kOfxImageEffectPropSupportedContexts, &count) != kOfxStatOK ||
        property->propGetInt(host->host, kOfxImageEffectPropSupportsMultipleClipPARs, 0, &multiplePARs) != kOfxStatOK ||
        !multiplePARs) { return kOfxStatErrMissingHostFeature; }
    for (int i = 0; i < count; ++i) {
      char* context = nullptr;
      if (property->propGetString(host->host, kOfxImageEffectPropSupportedContexts, i, &context) != kOfxStatOK) { return kOfxStatFailed; }
      transition = transition || (context && !std::strcmp(context, kOfxImageEffectContextTransition));
    }
    return transition ? kOfxStatOK : kOfxStatErrMissingHostFeature;
  }
  if (!std::strcmp(action, kOfxActionUnload) || !std::strcmp(action, kOfxActionDestroyInstance)) { return kOfxStatOK; }
  const auto effect = static_cast<OfxImageEffectHandle>(const_cast<void*>(raw));
  if (!std::strcmp(action, kOfxActionCreateInstance)) {
    cachedInputDomains = false; inputsChanged = false;
    return hostParameter(effect) && (!groupProbe() || inspectorGroupEnabledness(effect))
        ? kOfxStatOK : kOfxStatFailed;
  }
  if (!std::strcmp(action, kOfxActionInstanceChanged)) {
    char* type = nullptr; char* name = nullptr;
    if (groupProbe() && property->propGetString(in, kOfxPropName, 0, &name) == kOfxStatOK && name) {
      if (!std::strcmp(name, "EnableSampling")) {
        return inspectorGroupEnabledness(effect) ? kOfxStatOK : kOfxStatFailed;
      }
      if (mode("inspector_button") && (!std::strcmp(name, "ApplySampling") || !std::strcmp(name, "RejectSampling"))) {
        return pressSamplingButton(effect, in, !std::strcmp(name, "RejectSampling"));
      }
    }
    if (property->propGetString(in,kOfxPropType,0,&type) == kOfxStatOK && type && !std::strcmp(type,kOfxTypeClip) &&
        property->propGetString(in,kOfxPropName,0,&name) == kOfxStatOK && name &&
        (!std::strcmp(name,"SourceFrom") || !std::strcmp(name,"SourceTo"))) { inputsChanged = true; }
    return kOfxStatReplyDefault;
  }
  if (!std::strcmp(action, kOfxActionDescribe)) {
    OfxPropertySetHandle props = nullptr;
    if (image->getPropertySet(effect, &props) != kOfxStatOK) { return kOfxStatFailed; }
    property->propSetString(props, kOfxPropLabel, 0, "Transition input probe");
    property->propSetString(props, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextTransition);
    property->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat);
    property->propSetInt(props, kOfxImageEffectPropSupportsMultiResolution, 0, 1);
    property->propSetInt(props, kOfxImageEffectPropSupportsMultipleClipPARs, 0, !mode("single_par"));
    property->propSetInt(props, kOfxImageEffectPropSupportsTiles, 0, 1);
    property->propSetInt(props, kOfxImageEffectPropTemporalClipAccess, 0, 1);
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxImageEffectActionDescribeInContext)) {
    for (const char* name : {"SourceFrom", "SourceTo", "Output"}) {
      if ((mode("missing_from") && !std::strcmp(name, "SourceFrom")) ||
          (mode("missing_to") && !std::strcmp(name, "SourceTo")) ||
          (mode("missing_output") && !std::strcmp(name, "Output"))) { continue; }
      OfxPropertySetHandle props = nullptr;
      if (image->clipDefine(effect, name, &props) != kOfxStatOK) { return kOfxStatFailed; }
      property->propSetString(props, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA);
      property->propSetInt(props, kOfxImageEffectPropSupportsTiles, 0, 1);
      if (std::strcmp(name, "Output")) { property->propSetInt(props, kOfxImageEffectPropTemporalClipAccess, 0, 1); }
    }
    if (mode("required_extra") || mode("optional_extra")) {
      OfxPropertySetHandle extra = nullptr;
      if (image->clipDefine(effect, "ExtraRequired", &extra) != kOfxStatOK ||
          property->propSetString(extra, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA) != kOfxStatOK ||
          property->propSetInt(extra, kOfxImageClipPropOptional, 0, mode("optional_extra")) != kOfxStatOK) { return kOfxStatFailed; }
    }
    OfxParamSetHandle set = nullptr; OfxPropertySetHandle props = nullptr;
    if (image->getParamSet(effect, &set) != kOfxStatOK) { return kOfxStatFailed; }
    if (!mode("missing_parameter")) {
      if (parameter->paramDefine(set, mode("tuple_parameter") ? kOfxParamTypeDouble2D : kOfxParamTypeDouble,
          "Transition", &props) != kOfxStatOK) { return kOfxStatFailed; }
      property->propSetString(props, kOfxPropLabel, 0, "Plugin progress label");
      property->propSetDouble(props, kOfxParamPropMin, 0, -100);
      property->propSetDouble(props, kOfxParamPropMax, 0, 100);
    }
    if (groupProbe()) {
      if (parameter->paramDefine(set, kOfxParamTypeBoolean, "EnableSampling", &props) != kOfxStatOK ||
          property->propSetInt(props, kOfxParamPropDefault, 0, 1) != kOfxStatOK ||
          parameter->paramDefine(set, kOfxParamTypeGroup, "Sampling", &props) != kOfxStatOK ||
          property->propSetInt(props, kOfxParamPropGroupOpen, 0, 1) != kOfxStatOK ||
          parameter->paramDefine(set, kOfxParamTypeDouble, "GroupedValue", &props) != kOfxStatOK ||
          property->propSetString(props, kOfxParamPropParent, 0, "Sampling") != kOfxStatOK) {
        return kOfxStatFailed;
      }
    }
    if (mode("inspector_button")) {
      if (parameter->paramDefine(set, kOfxParamTypeBytes, "ButtonKeys", &props) != kOfxStatOK ||
          property->propSetInt(props, kOfxParamPropPersistant, 0, 1) != kOfxStatOK ||
          property->propSetInt(props, kOfxParamPropAnimates, 0, 1) != kOfxStatOK) {
        return kOfxStatFailed;
      }
      for (const char* button : {"ApplySampling", "RejectSampling"}) {
        if (parameter->paramDefine(set, kOfxParamTypePushButton, button, &props) != kOfxStatOK ||
            property->propSetString(props, kOfxParamPropParent, 0, "Sampling") != kOfxStatOK) {
          return kOfxStatFailed;
        }
      }
    }
    return parameter->paramDefine(set, kOfxParamTypeDouble, "SampleOffset", nullptr);
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetRegionOfDefinition) &&
      (mode("temporal_rod") || mode("advisory_range"))) {
    // The default Transition RoD uses current inputs. This mode deliberately
    // renders historical images even when both current inputs are absent, so
    // its output domain must describe those actual selected historical images.
    double time = 0, offset = 0;
    OfxImageClipHandle from = nullptr, to = nullptr;
    OfxRectD a{}, b{}, rod{};
    if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
        !scalar(effect, "SampleOffset", time, offset) ||
        image->clipGetHandle(effect, "SourceFrom", &from, nullptr) != kOfxStatOK ||
        image->clipGetHandle(effect, "SourceTo", &to, nullptr) != kOfxStatOK ||
        image->clipGetRegionOfDefinition(from, time + offset, &a) != kOfxStatOK ||
        image->clipGetRegionOfDefinition(to, time - offset, &b) != kOfxStatOK) { return kOfxStatFailed; }
    const bool emptyA = a.x1 >= a.x2 || a.y1 >= a.y2;
    const bool emptyB = b.x1 >= b.x2 || b.y1 >= b.y2;
    if (emptyA && emptyB) { rod = OfxRectD{0,0,0,0}; }
    else if (emptyA) { rod = b; }
    else if (emptyB) { rod = a; }
    else { rod = OfxRectD{std::fmin(a.x1,b.x1),std::fmin(a.y1,b.y1),std::fmax(a.x2,b.x2),std::fmax(a.y2,b.y2)}; }
    const double values[]{rod.x1,rod.y1,rod.x2,rod.y2};
    return property->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, values);
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetFramesNeeded)) {
    double time = 0, offset = 0;
    if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
        !scalar(effect, "SampleOffset", time, offset)) { return kOfxStatFailed; }
    const double toTime = mode("same_history") ? time + offset : time - offset;
    const double a[]{time + offset, time + offset, -.5, -.5}, b[]{toTime, toTime, -.5, -.5};
    const int count = mode("absent_history") ? 4 : 2;
    if (property->propSetDoubleN(out, "OfxImageClipPropFrameRange_SourceFrom", count, a) != kOfxStatOK ||
        property->propSetDoubleN(out, "OfxImageClipPropFrameRange_SourceTo", count, b) != kOfxStatOK) { return kOfxStatFailed; }
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetClipPreferences)) {
    if (mode("components")) { return property->propSetString(out, "OfxImageClipPropComponents_SourceTo", 0, kOfxImageComponentAlpha); }
    if (mode("depth")) { return property->propSetString(out, "OfxImageClipPropDepth_SourceFrom", 0, kOfxBitDepthByte); }
    if (mode("par")) { return property->propSetDouble(out, "OfxImageClipPropPAR_SourceTo", 0, 3); }
    if (mode("premult")) { return property->propSetString(out, kOfxImageEffectPropPreMultiplication, 0, kOfxImagePreMultiplied); }
    if (mode("continuous")) { return property->propSetInt(out, kOfxImageClipPropContinuousSamples, 0, 1); }
    return kOfxStatReplyDefault;
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetRegionsOfInterest) && mode("roi")) {
    const double a[]{0,0,2,2}, b[]{2,0,4,2};
    if (property->propSetDoubleN(out, "OfxImageClipPropRoI_SourceFrom", 4, a) != kOfxStatOK ||
        property->propSetDoubleN(out, "OfxImageClipPropRoI_SourceTo", 4, b) != kOfxStatOK) { return kOfxStatFailed; }
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxImageEffectActionRender)) { return render(effect, in); }
  return kOfxStatReplyDefault;
}
OfxPlugin plugin{kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.transition", 1, 0, setHost, entry};
}
extern "C" {
OfxExport int OfxGetNumberOfPlugins() { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &plugin : nullptr; }
}
