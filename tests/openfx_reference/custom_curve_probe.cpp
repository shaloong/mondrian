// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "ofxImageEffect.h"
#include "ofxParam.h"
#include "ofxParametricParam.h"
#include "ofxPixels.h"
#include <algorithm>
#include <cmath>
#include <cstddef>
#include <cstdio>
#include <cstdlib>
#include <cstring>

namespace {
OfxHost* host = nullptr;

template<class Suite>
const Suite* suite(const char* name) {
  return static_cast<const Suite*>(host->fetchSuite(host->host, name, 1));
}

bool number(const char* text, double& result) {
  if (!text || !*text) return false;
  char* end = nullptr;
  result = std::strtod(text, &end);
  return end != text && !*end && std::isfinite(result);
}

OfxStatus editParametric(const char* name, OfxParamHandle curve, OfxParamSetHandle set) {
  const auto* params = suite<OfxParameterSuiteV1>(kOfxParameterSuite);
  const auto* transfer = suite<OfxParametricParameterSuiteV1>(kOfxParametricParameterSuite);
  if (!transfer) return kOfxStatErrMissingHostFeature;
  unsigned int count = 0;
  if (params->paramGetNumKeys(curve, &count) != kOfxStatOK) return kOfxStatFailed;
  if (!std::strcmp(name, "copy-keys") || !std::strcmp(name, "copy-back")) {
    OfxParamHandle target = nullptr;
    if (params->paramGetHandle(set, "target", &target, nullptr) != kOfxStatOK) return kOfxStatFailed;
    if (!std::strcmp(name, "copy-back")) return params->paramCopy(curve, target, 0.0, nullptr);
    const OfxRangeD all{0.0, 0.0};
    const OfxRangeD later{4.5, 4.5};
    OfxTime time = 0;
    double held = 0;
    if (params->paramCopy(target, curve, 0.0, &all) != kOfxStatOK ||
        params->paramGetNumKeys(target, &count) != kOfxStatOK || count != 2 ||
        params->paramCopy(target, curve, 1.0, &later) != kOfxStatOK ||
        params->paramGetNumKeys(target, &count) != kOfxStatOK || count != 1 ||
        params->paramGetKeyTime(target, 0, &time) != kOfxStatOK || time != 5.5 ||
        transfer->parametricParamGetValue(target, 0, 0.0, 1.0, &held) != kOfxStatOK || held != 0.5)
      return kOfxStatFailed;
    return kOfxStatOK;
  }
  if (!std::strcmp(name, "delete-exact")) {
    double before = 0;
    if (params->paramDeleteKey(curve, 1.0) != kOfxStatErrBadIndex ||
        params->paramDeleteKey(curve, 1.5) != kOfxStatOK ||
        transfer->parametricParamAddControlPoint(curve, 0, 6.5, 0.75, 0.375, true) != kOfxStatOK ||
        params->paramDeleteKey(curve, 6.5) != kOfxStatOK ||
        params->paramGetNumKeys(curve, &count) != kOfxStatOK || count != 1 ||
        transfer->parametricParamGetValue(curve, 0, 0.0, 1.0, &before) != kOfxStatOK || before != 0.5)
      return kOfxStatFailed;
    return kOfxStatOK;
  }
  if (!std::strcmp(name, "delete-all")) {
    double held = 0;
    if (params->paramDeleteAllKeys(curve) != kOfxStatOK ||
        params->paramGetNumKeys(curve, &count) != kOfxStatOK || count != 0 ||
        transfer->parametricParamGetValue(curve, 0, -1.0, 1.0, &held) != kOfxStatOK || held != 0.5)
      return kOfxStatFailed;
    return kOfxStatOK;
  }
  if (!std::strcmp(name, "delete-point") || !std::strcmp(name, "clear-points")) {
    const bool clear = !std::strcmp(name, "clear-points");
    const auto status = clear ? transfer->parametricParamDeleteAllControlPoints(curve, 0) :
        transfer->parametricParamDeleteControlPoint(curve, 0, 1);
    int early = -1, late = -1;
    if (status != kOfxStatOK || params->paramGetNumKeys(curve, &count) != kOfxStatOK || count != 2 ||
        transfer->parametricParamGetNControlPoints(curve, 0, 1.5, &early) != kOfxStatOK ||
        transfer->parametricParamGetNControlPoints(curve, 0, 4.5, &late) != kOfxStatOK ||
        early != (clear ? 0 : 1) || late != (clear ? 0 : 2)) return kOfxStatFailed;
    return kOfxStatOK;
  }
  if (!std::strcmp(name, "reject-point-delete")) {
    // The later shape has a third point but the base and first key do not.
    if (transfer->parametricParamDeleteControlPoint(curve, 0, 2) != kOfxStatErrBadIndex)
      return kOfxStatFailed;
    int points = -1;
    if (transfer->parametricParamGetNControlPoints(curve, 0, 4.5, &points) != kOfxStatOK || points != 3)
      return kOfxStatFailed;
    return kOfxStatOK;
  }
  if (!std::strcmp(name, "replace-key")) {
    return count == 2
        ? transfer->parametricParamSetNthControlPoint(curve, 0, 4.5, 2, 1.0, 0.625, false)
        : kOfxStatFailed;
  }
  if (!std::strcmp(name, "reject-key")) {
    if (transfer->parametricParamAddControlPoint(curve, 0, 8.5, 0.75, 0.0, true) != kOfxStatOK ||
        transfer->parametricParamSetNthControlPoint(curve, 0, 8.5, 99, 1.0, 0.0, false) !=
            kOfxStatErrBadIndex) return kOfxStatFailed;
    // A handled setter error must still discard the earlier successful edit.
    return kOfxStatOK;
  }
  if (std::strcmp(name, "plant-keys")) return kOfxStatReplyDefault;
  if (count != 0 ||
      transfer->parametricParamSetNthControlPoint(curve, 0, 1.5, 1, 1.0, 1.0, true) != kOfxStatOK ||
      transfer->parametricParamAddControlPoint(curve, 0, 4.5, 0.5, 0.25, false) != kOfxStatOK ||
      transfer->parametricParamSetNthControlPoint(curve, 0, 4.5, 2, 1.0, 0.5, false) != kOfxStatOK)
    return kOfxStatFailed;
  double first = 0, second = 0, before = 0, at = 0;
  int next = -1;
  return params->paramGetNumKeys(curve, &count) == kOfxStatOK && count == 2 &&
      params->paramGetKeyTime(curve, 0, &first) == kOfxStatOK && first == 1.5 &&
      params->paramGetKeyTime(curve, 1, &second) == kOfxStatOK && second == 4.5 &&
      params->paramGetKeyIndex(curve, first, 1, &next) == kOfxStatOK && next == 1 &&
      transfer->parametricParamGetValue(curve, 0, 4.0, 1.0, &before) == kOfxStatOK && before == 1.0 &&
      transfer->parametricParamGetValue(curve, 0, 4.5, 1.0, &at) == kOfxStatOK && at == 0.5
      ? kOfxStatOK : kOfxStatFailed;
}

OfxStatus interpolate(OfxParamSetHandle instance, OfxPropertySetHandle in,
                      OfxPropertySetHandle out) {
  const auto* prop = suite<OfxPropertySuiteV1>(kOfxPropertySuite);
  const auto* params = suite<OfxParameterSuiteV1>(kOfxParameterSuite);
  OfxParamHandle parameter = nullptr;
  char* name = nullptr;
  char* text[2]{};
  double time = 0, amount = 0, keys[2]{}, values[2]{};
  if (params->paramGetHandle(instance, "curve", &parameter, nullptr) != kOfxStatOK ||
      prop->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK ||
      !name || std::strcmp(name, "curve") ||
      prop->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      prop->propGetDouble(in, kOfxParamPropInterpolationAmount, 0, &amount) != kOfxStatOK ||
      prop->propGetDoubleN(in, kOfxParamPropInterpolationTime, 2, keys) != kOfxStatOK ||
      prop->propGetStringN(in, kOfxParamPropCustomValue, 2, text) != kOfxStatOK ||
      !number(text[0], values[0]) || !number(text[1], values[1]) ||
      !(keys[0] < time && time < keys[1]) ||
      amount != (time - keys[0]) / (keys[1] - keys[0])) return kOfxStatFailed;
  // Recursive interpolation must fail without changing its output pointer.
  const char* recursive = nullptr;
  const char* exact = nullptr;
  double atKey = 0;
  if (params->paramGetValueAtTime(parameter, time, &recursive) != kOfxStatFailed || recursive ||
      params->paramGetValueAtTime(parameter, keys[0], &exact) != kOfxStatOK ||
      !number(exact, atKey) || atKey != values[0] ||
      params->paramSetValueAtTime(parameter, time, const_cast<char*>("99")) != kOfxStatErrUnsupported)
    return kOfxStatFailed;
  // A refused write leaves the output empty. The callback can then
  // set its result at index zero.
  int dimension = -1;
  if (prop->propSetString(out, kOfxParamPropCustomValue, 1, "unexpected") != kOfxStatErrBadIndex ||
      prop->propGetDimension(out, kOfxParamPropCustomValue, &dimension) != kOfxStatOK || dimension != 0)
    return kOfxStatFailed;
  char encoded[64] = {};
  std::snprintf(encoded, sizeof(encoded), "%.17g", values[0] + (values[1] - values[0]) * amount * amount);
  return prop->propSetString(out, kOfxParamPropCustomValue, 0, encoded);
}

OfxStatus run(const char* action, const void* handle, OfxPropertySetHandle in, OfxPropertySetHandle) {
  if (!std::strcmp(action, kOfxActionLoad) || !std::strcmp(action, kOfxActionUnload))
    return kOfxStatOK;
  const bool parametric = std::getenv("MONDRIAN_OPENFX_PARAMETRIC_WRITE_PROBE") != nullptr;
  const auto* prop = suite<OfxPropertySuiteV1>(kOfxPropertySuite);
  const auto* image = suite<OfxImageEffectSuiteV1>(kOfxImageEffectSuite);
  const auto* params = suite<OfxParameterSuiteV1>(kOfxParameterSuite);
  auto effect = static_cast<OfxImageEffectHandle>(const_cast<void*>(handle));
  if (!std::strcmp(action, kOfxActionDescribe)) {
    OfxPropertySetHandle properties = nullptr;
    int supports = 0;
    const char* animation = parametric ? kOfxParamHostPropSupportsParametricAnimation :
        kOfxParamHostPropSupportsCustomAnimation;
    if (prop->propGetInt(host->host, animation, 0, &supports) != kOfxStatOK ||
        !supports || image->getPropertySet(effect, &properties) != kOfxStatOK ||
        prop->propSetString(properties, kOfxPropLabel, 0, "Custom curve probe") != kOfxStatOK ||
        prop->propSetString(properties, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextFilter) != kOfxStatOK ||
        prop->propSetString(properties, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat) != kOfxStatOK)
      return kOfxStatFailed;
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxImageEffectActionDescribeInContext)) {
    OfxPropertySetHandle properties = nullptr;
    for (const char* name : {kOfxImageEffectOutputClipName, kOfxImageEffectSimpleSourceClipName}) {
      if (image->clipDefine(effect, name, &properties) != kOfxStatOK ||
          prop->propSetString(properties, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA) != kOfxStatOK)
        return kOfxStatFailed;
    }
    OfxParamSetHandle set = nullptr;
    if (image->getParamSet(effect, &set) != kOfxStatOK) return kOfxStatFailed;
    if (parametric) {
      for (const auto* name : {"curve", "target"}) {
        const double min = !std::strcmp(name, "curve") ? 0.0 : 2.0;
        const double domain[] = {min, min + 1.0};
        if (params->paramDefine(set, kOfxParamTypeParametric, name, &properties) != kOfxStatOK ||
            prop->propSetDoubleN(properties, kOfxParamPropParametricRange, 2, domain) != kOfxStatOK ||
            prop->propSetInt(properties, kOfxParamPropAnimates, 0, 1) != kOfxStatOK ||
            prop->propSetInt(properties, kOfxParamPropPersistant, 0, 1) != kOfxStatOK)
          return kOfxStatFailed;
      }
      for (const auto* name : {"plant-keys", "replace-key", "reject-key", "copy-keys",
                               "copy-back", "delete-exact", "delete-all",
                               "delete-point", "clear-points", "reject-point-delete"}) {
        if (params->paramDefine(set, kOfxParamTypePushButton, name, &properties) != kOfxStatOK)
          return kOfxStatFailed;
      }
      return kOfxStatOK;
    }
    if (params->paramDefine(set, kOfxParamTypeCustom, "curve", &properties) != kOfxStatOK ||
        prop->propSetString(properties, kOfxParamPropDefault, 0, "0") != kOfxStatOK ||
        prop->propSetInt(properties, kOfxParamPropAnimates, 0, 1) != kOfxStatOK ||
        prop->propSetInt(properties, kOfxParamPropPersistant, 0, 1) != kOfxStatOK ||
        prop->propSetPointer(properties, kOfxParamPropCustomInterpCallbackV1, 0,
                            reinterpret_cast<void*>(&interpolate)) != kOfxStatOK ||
        params->paramDefine(set, kOfxParamTypeCustom, "constant", &properties) != kOfxStatOK ||
        prop->propSetString(properties, kOfxParamPropDefault, 0, "0") != kOfxStatOK ||
        prop->propSetInt(properties, kOfxParamPropAnimates, 0, 0) != kOfxStatOK ||
        prop->propSetInt(properties, kOfxParamPropPersistant, 0, 1) != kOfxStatOK)
      return kOfxStatFailed;
    for (const char* button : {"plant-keys", "copy-empty-range", "copy-static", "refuse-present-key"}) {
      if (params->paramDefine(set, kOfxParamTypePushButton, button, &properties) != kOfxStatOK)
        return kOfxStatFailed;
    }
    return kOfxStatOK;
  }
  const bool changed = !std::strcmp(action, kOfxActionInstanceChanged);
  const bool render = !std::strcmp(action, kOfxImageEffectActionRender);
  if (!changed && !render) return kOfxStatReplyDefault;
  OfxParamSetHandle set = nullptr;
  OfxParamHandle parameter = nullptr;
  if (image->getParamSet(effect, &set) != kOfxStatOK ||
      params->paramGetHandle(set, "curve", &parameter, nullptr) != kOfxStatOK) return kOfxStatFailed;
  if (changed) {
    char* name = nullptr;
    if (prop->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name) return kOfxStatFailed;
    if (parametric) return editParametric(name, parameter, set);
    OfxParamHandle constant = nullptr;
    if (params->paramGetHandle(set, "constant", &constant, nullptr) != kOfxStatOK) return kOfxStatFailed;
    if (!std::strcmp(name, "copy-empty-range")) {
      // [1, 3] selects neither planted key. The static destination should get
      // the value sampled at the action frame, including plugin interpolation.
      const OfxRangeD range{1, 3};
      return params->paramCopy(constant, parameter, 2.0, &range);
    }
    if (!std::strcmp(name, "copy-static")) {
      // Use a value staged earlier in this same action and discard every old
      // destination key. The offset has no effect on an unanimated source.
      const OfxRangeD range{1, 3};
      if (params->paramSetValue(constant, const_cast<char*>("0.75")) != kOfxStatOK ||
          params->paramCopy(parameter, constant, 2.0, &range) != kOfxStatOK) return kOfxStatFailed;
      unsigned count = 0;
      const char* text = nullptr;
      double value = 0;
      if (params->paramGetNumKeys(parameter, &count) != kOfxStatOK || count ||
          params->paramGetValueAtTime(parameter, 4, &text) != kOfxStatOK ||
          !number(text, value) || value != 0.75) return kOfxStatFailed;
      return kOfxStatOK;
    }
    if (!std::strcmp(name, "refuse-present-key")) {
      // The selected interval contains exactly one endpoint. Even if the
      // plugin handles the failure, its earlier edit must remain provisional.
      const OfxRangeD range{4, 4};
      if (params->paramSetValue(constant, const_cast<char*>("0.625")) != kOfxStatOK ||
          params->paramCopy(constant, parameter, 0.0, &range) != kOfxStatErrUnsupported)
        return kOfxStatFailed;
      return kOfxStatOK;
    }
    if (std::strcmp(name, "plant-keys")) return kOfxStatReplyDefault;
    if (params->paramSetValueAtTime(parameter, 0.0, const_cast<char*>("0")) != kOfxStatOK ||
        params->paramSetValueAtTime(parameter, 4.0, const_cast<char*>("1")) != kOfxStatOK)
      return kOfxStatFailed;
    int index = -1;
    const char* sample = nullptr;
    double value = 0;
    if (params->paramGetKeyIndex(parameter, 4.0, 0, &index) != kOfxStatOK || index != 1 ||
        params->paramGetValueAtTime(parameter, 2.0, &sample) != kOfxStatOK ||
        !number(sample, value) || value != 0.25) return kOfxStatFailed;
    return kOfxStatOK;
  }

  OfxTime time = 0;
  const char* text = nullptr;
  double current = 0, explicitValue = 0, later = 0;
  if (prop->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) return kOfxStatFailed;
  if (parametric) {
    const auto* transfer = suite<OfxParametricParameterSuiteV1>(kOfxParametricParameterSuite);
    if (!transfer ||
        transfer->parametricParamGetValue(parameter, 0, time, 1.0, &current) != kOfxStatOK ||
        transfer->parametricParamGetValue(parameter, 0, time + 0.5, 1.0, &later) != kOfxStatOK)
      return kOfxStatFailed;
  } else if (params->paramGetValue(parameter, &text) != kOfxStatOK || !number(text, current) ||
      params->paramGetValueAtTime(parameter, time, &text) != kOfxStatOK ||
      !number(text, explicitValue) || current != explicitValue ||
      params->paramGetValueAtTime(parameter, time + 0.5, &text) != kOfxStatOK ||
      !number(text, later)) return kOfxStatFailed;
  OfxImageClipHandle output = nullptr;
  OfxPropertySetHandle raster = nullptr;
  if (image->clipGetHandle(effect, kOfxImageEffectOutputClipName, &output, nullptr) != kOfxStatOK ||
      image->clipGetImage(output, time, nullptr, &raster) != kOfxStatOK) return kOfxStatFailed;

  void* pixels = nullptr;
  int bounds[4]{}, stride = 0;
  const bool valid = prop->propGetPointer(raster, kOfxImagePropData, 0, &pixels) == kOfxStatOK && pixels &&
      prop->propGetIntN(raster, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      prop->propGetInt(raster, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK;
  if (valid) {
    const OfxRGBAColourF colour{static_cast<float>(current), static_cast<float>(later), 0.0f, 1.0f};
    for (int y = bounds[1]; y < bounds[3]; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<unsigned char*>(pixels) +
          static_cast<std::ptrdiff_t>(y - bounds[1]) * stride);
      std::fill_n(row, bounds[2] - bounds[0], colour);
    }
  }
  image->clipReleaseImage(raster);
  return valid ? kOfxStatOK : kOfxStatFailed;
}

void setHost(OfxHost* value) { host = value; }
OfxPlugin effect{kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.custom-curve", 1, 0, setHost, run};
}

OfxExport int OfxGetNumberOfPlugins() { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &effect : nullptr; }
