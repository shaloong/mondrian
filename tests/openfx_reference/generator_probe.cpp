// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Independent, test-only Generator fixture; no official example implementation
// is included. SDK contracts: ofxCore.h setHost; ofxImageEffect.h Generator,
// Render, ClipPreferences, ProjectSize/Offset/PAR, Bounds and signed RowBytes.
#include "ofxImageEffect.h"
#include "ofxParametricParam.h"
#include "ofxPixels.h"

#include <algorithm>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <fstream>
#include <filesystem>
#include <initializer_list>
#include <iterator>
#include <string>
#include <thread>
#ifdef _WIN32
#include <process.h>
#else
#include <unistd.h>
#endif

namespace {
OfxHost* host = nullptr;
const OfxPropertySuiteV1* properties = nullptr;
const OfxImageEffectSuiteV1* images = nullptr;
const OfxParameterSuiteV1* parameters = nullptr;
const OfxParametricParameterSuiteV1* parametric = nullptr;

bool stringIs(OfxPropertySetHandle props, const char* name, const char* expected);

bool modeIs(const char* expected) {
  const char* mode = std::getenv("MONDRIAN_OPENFX_GENERATOR_MODE");
  return mode && std::strcmp(mode, expected) == 0;
}

const char* outputComponents() {
  if (modeIs("packed_rgb")) { return kOfxImageComponentRGB; }
  if (modeIs("packed_alpha")) { return kOfxImageComponentAlpha; }
  return kOfxImageComponentRGBA;
}

bool declaresInputs() {
  return modeIs("optional_inputs") || modeIs("required_source") || modeIs("required_aux");
}

bool scalarSpatialDefaultsMode() { return modeIs("scalar_spatial_defaults"); }
bool frameTimeParametersMode() { return modeIs("frame_time_parameters"); }
bool parametricDefaultsMode() { return modeIs("parametric_defaults"); }
bool parametricTimelineMode() { return modeIs("parametric_timeline"); }
bool usesParametric() { return parametricDefaultsMode() || parametricTimelineMode(); }
bool spatialDefaultsMode() { return modeIs("spatial_defaults") || scalarSpatialDefaultsMode(); }

struct ScalarSpatialParam {
  const char* name;
  const char* meaning;
  double seed;
  int axis;
  bool canonical;
};
constexpr ScalarSpatialParam scalarSpatialParams[] = {
    {"x_size", kOfxParamDoubleTypeX, 0.5, 0, false},
    {"x_position", kOfxParamDoubleTypeXAbsolute, 0.25, 0, false},
    {"y_size", kOfxParamDoubleTypeY, 0.5, 1, false},
    {"y_position", kOfxParamDoubleTypeYAbsolute, 0.25, 1, false},
    {"canonical_x", kOfxParamDoubleTypeX, 3.0, 0, true},
};

struct LegacySpatialParam {
  const char* name;
  const char* subtype;
  int dimensions;
  double defaults[2];
};
constexpr LegacySpatialParam legacySpatialParams[] = {
    {"legacy_x_size", "OfxParamDoubleTypeNormalisedX", 1, {0.125}},
    {"legacy_x_position", "OfxParamDoubleTypeNormalisedXAbsolute", 1, {0.25}},
    {"legacy_y_size", "OfxParamDoubleTypeNormalisedY", 1, {0.375}},
    {"legacy_y_position", "OfxParamDoubleTypeNormalisedYAbsolute", 1, {0.5}},
    {"legacy_size", "OfxParamDoubleTypeNormalisedXY", 2, {0.625, 0.75}},
    {"legacy_position", "OfxParamDoubleTypeNormalisedXYAbsolute", 2, {0.875, 1.0}},
};

bool legacySpatialValues(OfxParamSetHandle params, double time, double (&values)[8]) {
  int offset = 0;
  for (const auto& param : legacySpatialParams) {
    OfxParamHandle handle = nullptr;
    if (parameters->paramGetHandle(params, param.name, &handle, nullptr) != kOfxStatOK) return false;
    double* value = values + offset;
    double atTime[2]{};
    if (param.dimensions == 1) {
      if (parameters->paramGetValue(handle, value) != kOfxStatOK ||
          parameters->paramGetValueAtTime(handle, time, atTime) != kOfxStatOK) return false;
    } else {
      if (parameters->paramGetValue(handle, value, value + 1) != kOfxStatOK ||
          parameters->paramGetValueAtTime(handle, time, atTime, atTime + 1) != kOfxStatOK) return false;
    }
    for (int i = 0; i < param.dimensions; ++i) {
      if (value[i] != atTime[i]) return false;
    }
    offset += param.dimensions;
  }
  return true;
}

bool scalarSpatialValues(OfxImageEffectHandle effect, double time, double (&values)[5]) {
  OfxParamSetHandle params = nullptr;
  if (images->getParamSet(effect, &params) != kOfxStatOK) return false;
  for (size_t index=0; index<5; ++index) {
    OfxParamHandle handle = nullptr;
    double atTime = 0;
    if (parameters->paramGetHandle(params, scalarSpatialParams[index].name, &handle, nullptr) != kOfxStatOK ||
        parameters->paramGetValue(handle, &values[index]) != kOfxStatOK ||
        parameters->paramGetValueAtTime(handle, time, &atTime) != kOfxStatOK ||
        values[index] != atTime) return false;
  }
  return true;
}

bool scalarSpatialInitialDefaults(OfxImageEffectHandle effect, const double (&size)[2]) {
  double values[5]{};
  if (!scalarSpatialValues(effect, 0.0, values)) return false;
  for (size_t index=0; index<5; ++index) {
    const auto& param = scalarSpatialParams[index];
    if (values[index] != param.seed * (param.canonical ? 1.0 : size[param.axis])) return false;
  }
  OfxParamSetHandle params = nullptr;
  double legacy[8]{};
  if (images->getParamSet(effect, &params) != kOfxStatOK ||
      !legacySpatialValues(params, 0.0, legacy)) return false;
  int offset = 0;
  for (const auto& param : legacySpatialParams) {
    for (int i = 0; i < param.dimensions; ++i) {
      if (legacy[offset++] != param.defaults[i]) return false;
    }
  }
  return true;
}
bool tiledOutputMode() {
  return modeIs("image_domain") || modeIs("viewport_window") || modeIs("region_transport") ||
      modeIs("sparse_output");
}
bool imageDomainMode() {
  return tiledOutputMode() || modeIs("rounding_domain") || modeIs("untiled_image_domain");
}

bool spatialValues(OfxImageEffectHandle effect, double time, double values[3][2]) {
  OfxParamSetHandle params = nullptr;
  if (images->getParamSet(effect, &params) != kOfxStatOK) { return false; }
  const char* names[] = {"position", "size", "canonical"};
  for (int index=0; index<3; ++index) {
    OfxParamHandle handle = nullptr;
    double atTime[2]{};
    if (parameters->paramGetHandle(params, names[index], &handle, nullptr) != kOfxStatOK || !handle ||
        parameters->paramGetValue(handle, &values[index][0], &values[index][1]) != kOfxStatOK ||
        parameters->paramGetValueAtTime(handle, time, &atTime[0], &atTime[1]) != kOfxStatOK ||
        atTime[0] != values[index][0] || atTime[1] != values[index][1]) { return false; }
  }
  return true;
}

bool spatialInitialDefaults(OfxImageEffectHandle effect) {
  OfxPropertySetHandle props = nullptr;
  double size[2]{}, values[3][2]{};
  return images->getPropertySet(effect, &props) == kOfxStatOK &&
      properties->propGetDoubleN(props, kOfxImageEffectPropProjectSize, 2, size) == kOfxStatOK &&
      spatialValues(effect, 0.0, values) &&
      values[0][0] == size[0]*0.5 && values[0][1] == size[1]*0.25 &&
      values[1][0] == size[0] && values[1][1] == size[1] &&
      values[2][0] == 4.0 && values[2][1] == 5.0 &&
      (!scalarSpatialDefaultsMode() || scalarSpatialInitialDefaults(effect, size));
}

bool disconnectedInputs(OfxImageEffectHandle effect, bool fetch, double time) {
  for (const char* name : {kOfxImageEffectSimpleSourceClipName, "Aux"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle props = nullptr;
    int connected = -1;
    if (images->clipGetHandle(effect, name, &clip, &props) != kOfxStatOK || !clip || !props ||
        properties->propGetInt(props, kOfxImageClipPropConnected, 0, &connected) != kOfxStatOK || connected != 0 ||
        !stringIs(props, kOfxImageClipPropUnmappedPixelDepth, kOfxBitDepthNone) ||
        !stringIs(props, kOfxImageClipPropUnmappedComponents, kOfxImageComponentNone)) { return false; }
    if (fetch) {
      OfxPropertySetHandle image = nullptr;
      if (images->clipGetImage(clip, time, nullptr, &image) != kOfxStatFailed || image) { return false; }
    }
  }
  return true;
}

bool stringIs(OfxPropertySetHandle props, const char* name, const char* expected) {
  char* value = nullptr;
  return properties->propGetString(props, name, 0, &value) == kOfxStatOK &&
      value && std::strcmp(value, expected) == 0;
}

bool generatorInstance(OfxImageEffectHandle effect) {
  OfxPropertySetHandle props = nullptr;
  OfxImageClipHandle source = nullptr;
  double size[2]{}, extent[2]{}, offset[2]{}, par = 0.0;
  return images->getPropertySet(effect, &props) == kOfxStatOK && props &&
      stringIs(props, kOfxImageEffectPropContext, kOfxImageEffectContextGenerator) &&
      properties->propGetDoubleN(props, kOfxImageEffectPropProjectSize, 2, size) == kOfxStatOK &&
      properties->propGetDoubleN(props, kOfxImageEffectPropProjectExtent, 2, extent) == kOfxStatOK &&
      properties->propGetDoubleN(props, kOfxImageEffectPropProjectOffset, 2, offset) == kOfxStatOK &&
      properties->propGetDouble(props, kOfxImageEffectPropProjectPixelAspectRatio, 0, &par) == kOfxStatOK &&
      ((size[0] == 6.0 && size[1] == 2.0) ||
       (spatialDefaultsMode() && size[0] == 10.0 && size[1] == 4.0)) &&
      extent[0] == size[0] && extent[1] == size[1] &&
      offset[0] == 0.0 && offset[1] == 0.0 && par == 2.0 &&
      (declaresInputs() ? disconnectedInputs(effect, false, 0.0) :
        images->clipGetHandle(effect, kOfxImageEffectSimpleSourceClipName,
                              &source, nullptr) != kOfxStatOK && !source);
}

OfxStatus load() {
  if (!host || !host->host || !host->fetchSuite) { return kOfxStatErrMissingHostFeature; }
  properties = static_cast<const OfxPropertySuiteV1*>(
      host->fetchSuite(host->host, kOfxPropertySuite, 1));
  images = static_cast<const OfxImageEffectSuiteV1*>(
      host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
  parameters = static_cast<const OfxParameterSuiteV1*>(
      host->fetchSuite(host->host, kOfxParameterSuite, 1));
  if (usesParametric()) {
    parametric = static_cast<const OfxParametricParameterSuiteV1*>(
        host->fetchSuite(host->host, kOfxParametricParameterSuite, 1));
  }
  return properties && images && parameters && (!usesParametric() || parametric)
      ? kOfxStatOK : kOfxStatErrMissingHostFeature;
}

bool parametricValues(OfxParamSetHandle params, double time, double (&values)[3]) {
  OfxParamHandle curve = nullptr;
  int count = -1;
  if (parameters->paramGetHandle(params, "transfer", &curve, nullptr) != kOfxStatOK || !curve ||
      parametric->parametricParamGetValue(curve, 0, time, 0.5, &values[0]) != kOfxStatOK ||
      parametric->parametricParamGetNControlPoints(curve, 1, time, &count) != kOfxStatOK ||
      parametric->parametricParamGetValue(curve, 2, time, -0.25, &values[2]) != kOfxStatOK) {
    return false;
  }
  values[1] = count;
  return true;
}

bool parametricTimelineValues(OfxParamSetHandle params, double time, double (&values)[3]) {
  OfxParamHandle curve = nullptr;
  unsigned int keys = 0;
  if (parameters->paramGetHandle(params, "transfer", &curve, nullptr) != kOfxStatOK || !curve ||
      parameters->paramGetNumKeys(curve, &keys) != kOfxStatOK || (keys != 0 && keys != 2)) {
    return false;
  }
  if (keys == 2) {
    OfxTime last = 0;
    int exact = -1, previous = -1;
    if (parameters->paramGetKeyTime(curve, 1, &last) != kOfxStatOK ||
        parameters->paramGetKeyIndex(curve, last, 0, &exact) != kOfxStatOK || exact != 1 ||
        parameters->paramGetKeyIndex(curve, last, -1, &previous) != kOfxStatOK || previous != 0) {
      return false;
    }
  }
  for (int i = 0; i < 3; ++i) {
    const double sample = time + (i - 1);
    int count = -1;
    if (parametric->parametricParamGetValue(curve, 0, sample, 0.5, &values[i]) != kOfxStatOK ||
        parametric->parametricParamGetNControlPoints(curve, 1, sample, &count) != kOfxStatOK ||
        (count != 0 && count != 1)) return false;
    if (count == 1) {
      double x = 0, y = 0;
      if (parametric->parametricParamGetNthControlPoint(curve, 1, sample, 0, &x, &y) != kOfxStatOK ||
          x != 0.5 || y != 3.0) return false;
    }
    values[i] += 0.125 * count;
  }
  return true;
}

bool defineParametricDefaults(OfxParamSetHandle params) {
  OfxPropertySetHandle props = nullptr;
  OfxParamHandle curve = nullptr;
  const double domain[] = {-1.0, 2.0};
  if (parameters->paramDefine(params, kOfxParamTypeParametric, "transfer", &props) != kOfxStatOK ||
      properties->propSetInt(props, kOfxParamPropParametricDimension, 0, 3) != kOfxStatOK ||
      properties->propSetDoubleN(props, kOfxParamPropParametricRange, 2, domain) != kOfxStatOK ||
      parameters->paramGetHandle(params, "transfer", &curve, nullptr) != kOfxStatOK || !curve ||
      parametric->parametricParamDeleteAllControlPoints(curve, 0) != kOfxStatOK ||
      parametric->parametricParamAddControlPoint(curve, 0, 0.0, -0.5, -0.25, false) != kOfxStatOK ||
      parametric->parametricParamAddControlPoint(curve, 0, 0.0, 1.5, 0.75, false) != kOfxStatOK ||
      parametric->parametricParamDeleteAllControlPoints(curve, 1) != kOfxStatOK) {
    return false;
  }
  double values[3]{};
  return parametricValues(params, 0.0, values) &&
      values[0] == 0.25 && values[1] == 0.0 && values[2] == -0.25;
}

OfxStatus describe(OfxImageEffectHandle effect) {
  OfxPropertySetHandle props = nullptr;
  if (images->getPropertySet(effect, &props) != kOfxStatOK || !props) { return kOfxStatFailed; }
  const bool valid =
      properties->propSetString(props, kOfxPropLabel, 0, "Mondrian Generator Probe") == kOfxStatOK &&
      properties->propSetString(props, kOfxImageEffectPropSupportedContexts, 0,
                                kOfxImageEffectContextGenerator) == kOfxStatOK &&
      properties->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0,
                                kOfxBitDepthFloat) == kOfxStatOK &&
      properties->propSetString(props, kOfxImageEffectPluginRenderThreadSafety, 0,
                                kOfxImageEffectRenderUnsafe) == kOfxStatOK &&
      properties->propSetInt(props, kOfxImageEffectPluginPropHostFrameThreading, 0, 0) == kOfxStatOK &&
      properties->propSetInt(props, kOfxImageEffectPropSupportsMultiResolution, 0,
                            (spatialDefaultsMode() || imageDomainMode() ||
                             modeIs("clip_par_defaults") || modeIs("clip_rate_defaults")) ? 1 : 0) == kOfxStatOK &&
      properties->propSetInt(props, kOfxImageEffectPropSupportsTiles, 0,
                             imageDomainMode() && !modeIs("untiled_image_domain") ? 1 : 0) == kOfxStatOK &&
      properties->propSetInt(props, kOfxImageEffectPropTemporalClipAccess, 0, 0) == kOfxStatOK;
  return valid ? kOfxStatOK : kOfxStatFailed;
}

OfxStatus describeInContext(OfxImageEffectHandle effect, OfxPropertySetHandle in) {
  if (!in || !stringIs(in, kOfxImageEffectPropContext, kOfxImageEffectContextGenerator)) {
    return kOfxStatErrUnsupported;
  }
  if (declaresInputs()) {
    for (const char* name : {kOfxImageEffectSimpleSourceClipName, "Aux"}) {
      OfxPropertySetHandle clip = nullptr;
      const bool required = (modeIs("required_source") && std::strcmp(name, "Source") == 0) ||
          (modeIs("required_aux") && std::strcmp(name, "Aux") == 0);
      if (images->clipDefine(effect, name, &clip) != kOfxStatOK || !clip ||
          properties->propSetString(clip, kOfxImageEffectPropSupportedComponents, 0,
                                    kOfxImageComponentRGBA) != kOfxStatOK ||
          properties->propSetInt(clip, kOfxImageClipPropOptional, 0, required ? 0 : 1) != kOfxStatOK ||
          properties->propSetInt(clip, kOfxImageEffectPropTemporalClipAccess, 0, 0) != kOfxStatOK) { return kOfxStatFailed; }
    }
  }
  OfxPropertySetHandle output = nullptr;
  OfxParamSetHandle params = nullptr;
  OfxPropertySetHandle gain = nullptr;
  const bool valid =
      images->clipDefine(effect, kOfxImageEffectOutputClipName, &output) == kOfxStatOK && output &&
      properties->propSetString(output, kOfxImageEffectPropSupportedComponents, 0,
                                outputComponents()) == kOfxStatOK &&
      properties->propSetInt(output, kOfxImageEffectPropSupportsTiles, 0, tiledOutputMode() ? 1 : 0) == kOfxStatOK &&
      images->getParamSet(effect, &params) == kOfxStatOK && params &&
      parameters->paramDefine(params, kOfxParamTypeDouble, "gain", &gain) == kOfxStatOK && gain &&
      properties->propSetString(gain, kOfxPropLabel, 0, "Gain") == kOfxStatOK &&
      properties->propSetString(gain, kOfxParamPropDoubleType, 0, kOfxParamDoubleTypePlain) == kOfxStatOK &&
      properties->propSetDouble(gain, kOfxParamPropDefault, 0, 0.5) == kOfxStatOK &&
      properties->propSetDouble(gain, kOfxParamPropMin, 0, 0.0) == kOfxStatOK &&
      properties->propSetDouble(gain, kOfxParamPropMax, 0, 1.0) == kOfxStatOK &&
      properties->propSetDouble(gain, kOfxParamPropDisplayMin, 0, 0.0) == kOfxStatOK &&
      properties->propSetDouble(gain, kOfxParamPropDisplayMax, 0, 1.0) == kOfxStatOK;
  if (!valid) { return kOfxStatFailed; }
  if (spatialDefaultsMode()) {
    const char* names[] = {"position", "size", "canonical"};
    const double defaults[][2] = {{0.5,0.25},{1.0,1.0},{4.0,5.0}};
    for (int index=0; index<3; ++index) {
      OfxPropertySetHandle p = nullptr;
      const double minimum[2] = {index==0 ? 1.0 : 0.0, 0.0};
      const double maximum[2] = {100.0,100.0};
      if (parameters->paramDefine(params,kOfxParamTypeDouble2D,names[index],&p) != kOfxStatOK ||
          properties->propSetString(p,kOfxPropLabel,0,names[index]) != kOfxStatOK ||
          properties->propSetString(p,kOfxParamPropDoubleType,0,index==0 ? kOfxParamDoubleTypeXYAbsolute : kOfxParamDoubleTypeXY) != kOfxStatOK ||
          properties->propSetString(p,kOfxParamPropDefaultCoordinateSystem,0,index==2 ? kOfxParamCoordinatesCanonical : kOfxParamCoordinatesNormalised) != kOfxStatOK ||
          properties->propSetDoubleN(p,kOfxParamPropDefault,2,defaults[index]) != kOfxStatOK ||
          properties->propSetDoubleN(p,kOfxParamPropMin,2,minimum) != kOfxStatOK ||
          properties->propSetDoubleN(p,kOfxParamPropDisplayMin,2,minimum) != kOfxStatOK ||
          properties->propSetDoubleN(p,kOfxParamPropMax,2,maximum) != kOfxStatOK ||
          properties->propSetDoubleN(p,kOfxParamPropDisplayMax,2,maximum) != kOfxStatOK) { return kOfxStatFailed; }
    }
  }
  if (scalarSpatialDefaultsMode()) {
    for (const auto& param : scalarSpatialParams) {
      OfxPropertySetHandle p = nullptr;
      // The raw normalised seed of each size is smaller than the canonical
      // minimum. Admission must check the projected value instead.
      const double minimum = !std::strcmp(param.name, "x_size") || !std::strcmp(param.name, "y_size")
          ? 0.75 : 0.0;
      if (parameters->paramDefine(params,kOfxParamTypeDouble,param.name,&p) != kOfxStatOK ||
          properties->propSetString(p,kOfxPropLabel,0,param.name) != kOfxStatOK ||
          properties->propSetString(p,kOfxParamPropDoubleType,0,param.meaning) != kOfxStatOK ||
          properties->propSetString(p,kOfxParamPropDefaultCoordinateSystem,0,
              param.canonical ? kOfxParamCoordinatesCanonical : kOfxParamCoordinatesNormalised) != kOfxStatOK ||
          properties->propSetDouble(p,kOfxParamPropDefault,0,param.seed) != kOfxStatOK ||
          properties->propSetDouble(p,kOfxParamPropMin,0,minimum) != kOfxStatOK ||
          properties->propSetDouble(p,kOfxParamPropDisplayMin,0,minimum) != kOfxStatOK ||
          properties->propSetDouble(p,kOfxParamPropMax,0,100.0) != kOfxStatOK ||
          properties->propSetDouble(p,kOfxParamPropDisplayMax,0,100.0) != kOfxStatOK) return kOfxStatFailed;
    }
    for (const auto& param : legacySpatialParams) {
      OfxPropertySetHandle p = nullptr;
      const double minimum[2] = {-1.0, -1.0}, maximum[2] = {1.0, 1.0};
      const char* type = param.dimensions == 1 ? kOfxParamTypeDouble : kOfxParamTypeDouble2D;
      if (parameters->paramDefine(params, type, param.name, &p) != kOfxStatOK ||
          properties->propSetString(p, kOfxPropLabel, 0, param.name) != kOfxStatOK ||
          properties->propSetString(p, kOfxParamPropDoubleType, 0, param.subtype) != kOfxStatOK ||
          properties->propSetDoubleN(p, kOfxParamPropDefault, param.dimensions, param.defaults) != kOfxStatOK ||
          properties->propSetDoubleN(p, kOfxParamPropMin, param.dimensions, minimum) != kOfxStatOK ||
          properties->propSetDoubleN(p, kOfxParamPropDisplayMin, param.dimensions, minimum) != kOfxStatOK ||
          properties->propSetDoubleN(p, kOfxParamPropMax, param.dimensions, maximum) != kOfxStatOK ||
          properties->propSetDoubleN(p, kOfxParamPropDisplayMax, param.dimensions, maximum) != kOfxStatOK) return kOfxStatFailed;
    }
  }
  if (usesParametric() && !defineParametricDefaults(params)) {
    return kOfxStatFailed;
  }
  if (frameTimeParametersMode()) {
    const char* names[] = {"duration", "reference"};
    const char* meanings[] = {kOfxParamDoubleTypeTime, kOfxParamDoubleTypeAbsoluteTime};
    const double defaults[] = {1.25, 2.5};
    for (int index=0; index<2; ++index) {
      OfxPropertySetHandle p = nullptr;
      if (parameters->paramDefine(params, kOfxParamTypeDouble, names[index], &p) != kOfxStatOK ||
          properties->propSetString(p, kOfxPropLabel, 0, names[index]) != kOfxStatOK ||
          properties->propSetString(p, kOfxParamPropDoubleType, 0, meanings[index]) != kOfxStatOK ||
          properties->propSetInt(p, kOfxParamPropAnimates, 0, 1) != kOfxStatOK ||
          properties->propSetDouble(p, kOfxParamPropDefault, 0, defaults[index]) != kOfxStatOK)
        return kOfxStatFailed;
      if (index == 1 && properties->propSetInt(p, kOfxParamPropShowTimeMarker, 0, 1) != kOfxStatOK)
        return kOfxStatFailed;
    }
  }
  return kOfxStatOK;
}

OfxStatus clipPreferences(OfxPropertySetHandle out) {
  if (!out) { return kOfxStatFailed; }
  if (modeIs("packed_rgb") || modeIs("packed_alpha")) {
    // The generator declares its layout; only the host selects it.
    return stringIs(out, "OfxImageClipPropComponents_Output", outputComponents()) &&
        properties->propSetInt(out, kOfxImageEffectFrameVarying, 0, 1) == kOfxStatOK
        ? kOfxStatOK : kOfxStatFailed;
  }
  return properties->propSetString(out, kOfxImageEffectPropPreMultiplication, 0,
                                   imageDomainMode() ? kOfxImageOpaque : kOfxImageUnPreMultiplied) == kOfxStatOK &&
      properties->propSetInt(out, kOfxImageEffectFrameVarying, 0, 1) == kOfxStatOK
      ? kOfxStatOK : kOfxStatFailed;
}

bool clipParDefaultsMode() {
  const char* mode = std::getenv("MONDRIAN_OPENFX_GENERATOR_MODE");
  return mode && std::strcmp(mode, "clip_par_defaults") == 0;
}

bool clipRateDefaultsMode() {
  const char* mode = std::getenv("MONDRIAN_OPENFX_GENERATOR_MODE");
  return mode && std::strcmp(mode, "clip_rate_defaults") == 0;
}

bool generatorRateFacts(OfxImageEffectHandle effect, double& rate) {
  OfxPropertySetHandle effectProps = nullptr, outputProps = nullptr;
  OfxImageClipHandle output = nullptr;
  int setable = -1, continuous = -1;
  if (!generatorInstance(effect) ||
      properties->propGetInt(host->host, kOfxImageEffectPropSetableFrameRate, 0, &setable) != kOfxStatOK || setable != 0 ||
      images->getPropertySet(effect, &effectProps) != kOfxStatOK ||
      properties->propGetDouble(effectProps, kOfxImageEffectPropFrameRate, 0, &rate) != kOfxStatOK || !std::isfinite(rate) || rate <= 0.0 ||
      images->clipGetHandle(effect, kOfxImageEffectOutputClipName, &output, &outputProps) != kOfxStatOK ||
      properties->propGetInt(outputProps, kOfxImageClipPropContinuousSamples, 0, &continuous) != kOfxStatOK || continuous != 0) { return false; }
  for (const char* name : {kOfxImageEffectPropFrameRate, kOfxImageEffectPropUnmappedFrameRate}) {
    double value = 0.0;
    if (properties->propGetDouble(outputProps, name, 0, &value) != kOfxStatOK || value != rate) { return false; }
  }
  return true;
}

bool clipDefaultsReceipt(const char* point, bool valid) {
  const char* directory = std::getenv("MONDRIAN_OPENFX_DESCRIBE_ACTION_RECEIPT_DIRECTORY");
  if (!directory || !*directory) { return false; }
#ifdef _WIN32
  const auto pid = _getpid();
#else
  const auto pid = getpid();
#endif
  const auto path = std::filesystem::u8path(directory) / (std::string(clipRateDefaultsMode() ? "generator-rate-" : "generator-par-") + std::to_string(pid) + ".txt");
  std::ofstream file(path, std::ios::binary | std::ios::app);
  file << point << " valid=" << valid << '\n';
  file.flush();
  return file.good();
}

OfxStatus clipDefaults(OfxImageEffectHandle effect, OfxPropertySetHandle out) {
  OfxImageClipHandle output = nullptr;
  OfxPropertySetHandle props = nullptr;
  double actual = 0.0, initial = 0.0;
  const bool valid = generatorInstance(effect) && out &&
      images->clipGetHandle(effect, kOfxImageEffectOutputClipName, &output, &props) == kOfxStatOK &&
      properties->propGetDouble(props, kOfxImagePropPixelAspectRatio, 0, &actual) == kOfxStatOK &&
      std::isfinite(actual) && actual > 0.0 &&
      properties->propGetDouble(out, "OfxImageClipPropPAR_Output", 0, &initial) == kOfxStatOK && initial == actual;
  bool rateValid = true;
  if (clipRateDefaultsMode()) {
    double rate = 0.0, initialRate = 0.0;
    int dimension = 0;
    rateValid = generatorRateFacts(effect, rate) &&
        properties->propGetDimension(out, kOfxImageEffectPropFrameRate, &dimension) == kOfxStatOK && dimension == 1 &&
        properties->propGetDouble(out, kOfxImageEffectPropFrameRate, 0, &initialRate) == kOfxStatOK && initialRate == rate;
  }
  return clipDefaultsReceipt("preferences", valid && rateValid) && valid && rateValid ? clipPreferences(out) : kOfxStatFailed;
}

// Own only the action-scoped image handle, never the host's pixel allocation.
class ImageLease {
 public:
  explicit ImageLease(OfxPropertySetHandle value) : value_(value) {}
  ~ImageLease() { if (value_) { images->clipReleaseImage(value_); } }
  ImageLease(const ImageLease&) = delete;
  ImageLease& operator=(const ImageLease&) = delete;
  OfxStatus release() {
    const auto value = value_;
    value_ = nullptr;
    return images->clipReleaseImage(value);
  }
 private:
  OfxPropertySetHandle value_;
};

bool frameTimeValues(OfxParamSetHandle params, double time, double (&values)[3]) {
  OfxParamHandle duration = nullptr, reference = nullptr;
  OfxPropertySetHandle referenceProps = nullptr;
  if (parameters->paramGetHandle(params, "duration", &duration, nullptr) != kOfxStatOK ||
      parameters->paramGetHandle(params, "reference", &reference, &referenceProps) != kOfxStatOK ||
      properties->propSetInt(referenceProps, kOfxParamPropShowTimeMarker, 0, time == 8.0 ? 0 : 1) != kOfxStatOK ||
      parameters->paramGetValueAtTime(duration, time, &values[0]) != kOfxStatOK ||
      parameters->paramGetValueAtTime(reference, time, &values[1]) != kOfxStatOK) return false;
  values[2] = values[1];
  unsigned keys = 0;
  const auto status = parameters->paramGetNumKeys(reference, &keys);
  if (status == kOfxStatErrMissingHostFeature) return true;
  if (status != kOfxStatOK) return false;
  return keys == 0 ||
      parameters->paramGetValueAtTime(reference, time + 1.0, &values[2]) == kOfxStatOK;
}

OfxStatus render(OfxImageEffectHandle effect, OfxPropertySetHandle in) {
  double time = 0.0, scale[2] = {}, gain = 0.0;
  double projectSize[2] = {}, projectOffset[2] = {}, projectExtent[2] = {}, projectPar = 0.0;
  int window[4] = {};
  OfxPropertySetHandle effectProps = nullptr;
  OfxParamSetHandle params = nullptr;
  OfxParamHandle gainParam = nullptr;
  OfxImageClipHandle output = nullptr;
  if (!in || !generatorInstance(effect) ||
      properties->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK || !std::isfinite(time) ||
      properties->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
      scale[0] != 1.0 || scale[1] != 1.0 ||
      !stringIs(in, kOfxImageEffectPropFieldToRender, kOfxImageFieldNone) ||
      properties->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK ||
      window[0] != 0 || window[1] != 0 || window[2] <= 0 || window[3] <= 0 ||
      images->getPropertySet(effect, &effectProps) != kOfxStatOK || !effectProps ||
      properties->propGetDoubleN(effectProps, kOfxImageEffectPropProjectSize, 2, projectSize) != kOfxStatOK ||
      properties->propGetDoubleN(effectProps, kOfxImageEffectPropProjectOffset, 2, projectOffset) != kOfxStatOK ||
      properties->propGetDoubleN(effectProps, kOfxImageEffectPropProjectExtent, 2, projectExtent) != kOfxStatOK ||
      properties->propGetDouble(effectProps, kOfxImageEffectPropProjectPixelAspectRatio, 0, &projectPar) != kOfxStatOK ||
      !std::isfinite(projectPar) || projectPar <= 0.0 ||
      projectOffset[0] != 0.0 || projectOffset[1] != 0.0 ||
      projectExtent[0] != projectSize[0] || projectExtent[1] != projectSize[1] ||
      images->getParamSet(effect, &params) != kOfxStatOK || !params ||
      parameters->paramGetHandle(params, "gain", &gainParam, nullptr) != kOfxStatOK || !gainParam ||
      parameters->paramGetValueAtTime(gainParam, time, &gain) != kOfxStatOK ||
      !std::isfinite(gain) || gain < 0.0 || gain > 1.0 ||
      images->clipGetHandle(effect, kOfxImageEffectOutputClipName, &output, nullptr) != kOfxStatOK || !output) {
    return kOfxStatFailed;
  }

  // The project remains canonical 6x2 at project PAR=2. Its full default
  // output domain uses the actual Output PAR, independently of the 3x2
  // publication viewport. Preference modes deliberately exercise that split.
  if (!spatialDefaultsMode()) {
    OfxPropertySetHandle outputProps = nullptr;
    double outputPar = 0.0;
    if (images->clipGetPropertySet(output, &outputProps) != kOfxStatOK ||
        properties->propGetDouble(outputProps, kOfxImagePropPixelAspectRatio, 0, &outputPar) != kOfxStatOK ||
        !std::isfinite(outputPar) || outputPar <= 0.0 ||
        std::ceil(projectSize[0] / outputPar) != window[2] ||
        std::ceil(projectSize[1]) != window[3]) { return kOfxStatFailed; }
  }

  // Deliberate fixture fault: return success without ever fetching Output.
  // The host must refuse publication, including after a successful prior frame.
  // This environment is test infrastructure, not a parameter or product policy.
  const char* mode = std::getenv("MONDRIAN_OPENFX_GENERATOR_MODE");
  const bool rgb = modeIs("packed_rgb"), alpha = modeIs("packed_alpha");
  const bool parametricCurves = usesParametric();
  if (mode && std::strcmp(mode, "no_output_fetch") == 0) { return kOfxStatOK; }
  if (mode && *mode && !(rgb || alpha || clipParDefaultsMode() || clipRateDefaultsMode() ||
      declaresInputs() || spatialDefaultsMode() || frameTimeParametersMode() || parametricCurves)) {
    return kOfxStatErrValue;
  }
  if (declaresInputs() && !disconnectedInputs(effect, true, time)) { return kOfxStatFailed; }
  const bool frameTime = frameTimeParametersMode();
  double timeValues[3]{};
  if (frameTime && !frameTimeValues(params, time, timeValues)) return kOfxStatFailed;
  double curveValues[3]{};
  if (parametricDefaultsMode() && !parametricValues(params, time, curveValues)) return kOfxStatFailed;
  if (parametricTimelineMode() && !parametricTimelineValues(params, time, curveValues)) return kOfxStatFailed;
  double spatial[3][2]{};
  if (spatialDefaultsMode() && !spatialValues(effect, time, spatial)) { return kOfxStatFailed; }
  const bool scalarSpatial = scalarSpatialDefaultsMode();
  const bool showLegacy = scalarSpatial && time >= 8.0;
  double axial[5]{};
  double legacy[8]{};
  if (scalarSpatial && !scalarSpatialValues(effect, time, axial)) return kOfxStatFailed;
  if (showLegacy && !legacySpatialValues(params, time, legacy)) return kOfxStatFailed;
  if (scalarSpatial && time == 6.0) {
    OfxParamHandle parameter = nullptr;
    OfxPropertySetHandle props = nullptr;
    if (parameters->paramGetHandle(params, "canonical_x", &parameter, &props) != kOfxStatOK ||
        properties->propSetDouble(props, kOfxParamPropDefault, 0, 7.0) != kOfxStatOK) return kOfxStatFailed;
  }
  if (spatialDefaultsMode() && time == 6.0) {
    // A canonical instance default remains a literal property. Changing that
    // property does not change the current value until the next omitted binding.
    OfxParamHandle parameter = nullptr;
    OfxPropertySetHandle props = nullptr;
    const double changed[2] = {8.0, 9.0};
    if (parameters->paramGetHandle(params, "canonical", &parameter, &props) != kOfxStatOK ||
        properties->propSetDoubleN(props, kOfxParamPropDefault, 2, changed) != kOfxStatOK) { return kOfxStatFailed; }
  }

  OfxPropertySetHandle image = nullptr;
  if (images->clipGetImage(output, time, nullptr, &image) != kOfxStatOK || !image) {
    return kOfxStatFailed;
  }
  ImageLease lease(image);
  void* data = nullptr;
  int bounds[4] = {}, rod[4] = {}, rowBytes = 0;
  double imageScale[2] = {}, imagePar = 0.0;
  if (properties->propGetPointer(image, kOfxImagePropData, 0, &data) != kOfxStatOK || !data ||
      properties->propGetIntN(image, kOfxImagePropBounds, 4, bounds) != kOfxStatOK ||
      properties->propGetIntN(image, kOfxImagePropRegionOfDefinition, 4, rod) != kOfxStatOK ||
      properties->propGetInt(image, kOfxImagePropRowBytes, 0, &rowBytes) != kOfxStatOK ||
      properties->propGetDoubleN(image, kOfxImageEffectPropRenderScale, 2, imageScale) != kOfxStatOK ||
      imageScale[0] != 1.0 || imageScale[1] != 1.0 ||
      properties->propGetDouble(image, kOfxImagePropPixelAspectRatio, 0, &imagePar) != kOfxStatOK ||
      (!(clipParDefaultsMode() || clipRateDefaultsMode()) && imagePar != projectPar) ||
      !stringIs(image, kOfxImageEffectPropPixelDepth, kOfxBitDepthFloat) ||
      !stringIs(image, kOfxImageEffectPropComponents, outputComponents()) ||
      !stringIs(image, kOfxImageEffectPropPreMultiplication, rgb ? kOfxImageOpaque : kOfxImageUnPreMultiplied) ||
      !stringIs(image, kOfxImagePropField, kOfxImageFieldNone)) { return kOfxStatFailed; }
  if (clipParDefaultsMode() || clipRateDefaultsMode()) {
    OfxPropertySetHandle outputProps = nullptr;
    double clipPar = 0.0;
    const bool valid = images->clipGetPropertySet(output, &outputProps) == kOfxStatOK &&
        properties->propGetDouble(outputProps, kOfxImagePropPixelAspectRatio, 0, &clipPar) == kOfxStatOK && clipPar == imagePar &&
        (time == 0.0 || time == 6.0 || time == 3.0) && imagePar == (time == 6.0 ? 1.2 : 1.0);
    bool rateValid = true;
    if (clipRateDefaultsMode()) {
      double rate = 0.0;
      rateValid = generatorRateFacts(effect, rate) && rate == (time == 6.0 ? 30000.0 / 1001.0 : 24.0);
    }
    if (!clipDefaultsReceipt("image", valid && rateValid) || !valid || !rateValid) { return kOfxStatFailed; }
  }
  for (int index = 0; index < 4; ++index) {
    if (bounds[index] != window[index] || rod[index] != window[index]) { return kOfxStatFailed; }
  }
  const std::int64_t width = static_cast<std::int64_t>(bounds[2]) - bounds[0];
  const std::int64_t height = static_cast<std::int64_t>(bounds[3]) - bounds[1];
  const std::int64_t stride = rowBytes;
  const std::int64_t absoluteStride = stride < 0 ? -stride : stride;
  const auto maxOffset = std::numeric_limits<std::ptrdiff_t>::max();
  const std::int64_t pixelBytes = (rgb ? 3 : alpha ? 1 : 4) * sizeof(float);
  if (width <= 0 || height <= 0 ||
      width > maxOffset / pixelBytes ||
      absoluteStride < width * pixelBytes ||
      ((rgb || alpha) && stride != -width * pixelBytes) ||
      absoluteStride > maxOffset / height) { return kOfxStatFailed; }
  const float frame = static_cast<float>(time);
  if (!std::isfinite(frame)) { return kOfxStatFailed; }
  for (int y = bounds[1]; y < bounds[3]; ++y) {
    auto* row = static_cast<char*>(data) +
        static_cast<std::ptrdiff_t>((static_cast<std::int64_t>(y) - bounds[1]) * stride);
    for (int x = bounds[0]; x < bounds[2]; ++x) {
      const double* legacyPixel = legacy + 4 * ((x - bounds[0]) % 2);
      const OfxRGBAColourF pixel = parametricCurves ? OfxRGBAColourF{
          static_cast<float>(curveValues[0]), static_cast<float>(curveValues[1]),
          static_cast<float>(curveValues[2]), 0.75f} : showLegacy ? OfxRGBAColourF{
          static_cast<float>(legacyPixel[0]), static_cast<float>(legacyPixel[1]),
          static_cast<float>(legacyPixel[2]), static_cast<float>(legacyPixel[3])} : frameTime ? OfxRGBAColourF{
          static_cast<float>(timeValues[0]), static_cast<float>(timeValues[1]),
          static_cast<float>(timeValues[2]), 0.75f} : scalarSpatial ? OfxRGBAColourF{
          static_cast<float>(axial[0]), static_cast<float>(axial[2]),
          static_cast<float>(axial[1] + axial[3]/16.0 + axial[4]/256.0), 0.75f} :
          spatialDefaultsMode() ? OfxRGBAColourF{
          static_cast<float>(spatial[1][0]), static_cast<float>(spatial[1][1]),
          static_cast<float>(spatial[0][0]+spatial[0][1]/16.0+spatial[2][0]/128.0+spatial[2][1]/1024.0), 0.75f} : OfxRGBAColourF{
          static_cast<float>(gain),
          static_cast<float>(static_cast<std::int64_t>(x) + 1) / 16.0f,
          static_cast<float>(static_cast<std::int64_t>(y) + 1) / 8.0f + frame / 64.0f,
          0.75f};
      const auto column = static_cast<std::ptrdiff_t>((static_cast<std::int64_t>(x) - bounds[0]) * pixelBytes);
      if (alpha) {
        const float coverage = pixel.r + pixel.g;
        std::memcpy(row + column, &coverage, sizeof(coverage));
      } else {
        std::memcpy(row + column, &pixel, size_t(pixelBytes));
      }
    }
  }
  return lease.release() == kOfxStatOK ? kOfxStatOK : kOfxStatFailed;
}

OfxStatus domainDefinition(OfxPropertySetHandle in, OfxPropertySetHandle out) {
  double time = -1, initial[4]{};
  if (!in || !out || properties->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      properties->propGetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, initial) != kOfxStatOK ||
      initial[0] != 0 || initial[1] != 0 || initial[2] != 6 || initial[3] != 2) { return kOfxStatFailed; }
  if (modeIs("sparse_output")) {
    const double rod[] = {-4096, -32, 8192, 512};
    return properties->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, rod);
  }
  if (modeIs("rounding_domain")) {
    const double edge = std::nextafter(1.0 / 3.0, 1.0);
    double rod[4] = {0, 0, edge, 1};
    if (time == 1) { rod[2] = 2; rod[3] = edge; }
    if (time == 2) { rod[0] = -edge; }
    if (time == 3) { rod[1] = -edge; rod[2] = 2; rod[3] = edge; }
    if (time == 4) { rod[0] = 2.0 / .75; rod[2] = 6.0 / .75; rod[3] = 2.0 / .5; }
    return properties->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, rod);
  }
  double rod[4] = {2, 0.25, 5.5, 1.75};
  if (time == 1 || time == 12) { rod[0] = -2; rod[1] = -1; rod[2] = 8; rod[3] = 3; }
  if (time == 2) {
    if (modeIs("viewport_window")) { rod[0] = -8; rod[2] = -2; }
    else { rod[0] = rod[2] = 1.25; }
  }
  if (time == 3) { return kOfxStatReplyDefault; }
  if (time == 4) {
    return properties->propSetDouble(out, kOfxImageEffectPropRegionOfDefinition, 0, 2);
  }
  if (time == 5 || time == 6) { rod[0] = std::numeric_limits<double>::quiet_NaN(); }
  if (time == 7) { rod[0] = 8; }
  if (time == 8) { rod[2] = 40000; }
  if (time == 9) { return kOfxStatFailed; }
  if (time == 10) { rod[0] = -std::numeric_limits<double>::infinity(); }
  // With tiling disabled, this 128 MiB image exceeds the Graph's remaining
  // working grant after the static owners. Preflight must refuse before DSP.
  if (time == 11) { rod[0] = rod[1] = 0; rod[2] = 16384; rod[3] = 1024; }
  if (properties->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, rod) != kOfxStatOK) { return kOfxStatFailed; }
  return time == 5 ? kOfxStatReplyDefault : kOfxStatOK;
}

constexpr int kRoundedOutputBounds[][4] = {
    {0,0,2,1}, {0,0,1,2}, {-2,0,2,1}, {0,-2,1,2}, {1,0,3,2},
};

OfxStatus outputRegion(OfxPropertySetHandle in, OfxPropertySetHandle out) {
  double time = -1, scale[2]{}, region[4]{}, initial[4]{};
  if (!in || !out ||
      properties->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      properties->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
      !(scale[0] > 0 && scale[1] > 0) ||
      properties->propGetDoubleN(in, kOfxImageEffectPropRegionOfInterest, 4, region) != kOfxStatOK ||
      properties->propGetDoubleN(out, "OfxImageClipPropRoI_Output", 4, initial) != kOfxStatOK) {
    return kOfxStatFailed;
  }
  // Fixture geometry explicitly selects PAR 2. The expected pixel bounds
  // are independent of the floating RoD reported by domainDefinition.
  const int partial[] = {1,0,3,2}, viewport[] = {0,0,3,2}, regional[] = {1,-1,4,1};
  const int* pixels = nullptr;
  if (modeIs("region_transport")) {
    pixels = time == 1 ? regional : viewport;
  } else if (modeIs("viewport_window")) {
    if (time == 2) { return kOfxStatFailed; }
    pixels = time == 0 || time == 4 ? partial : viewport;
  } else {
    if (!(time >= 0 && time < std::size(kRoundedOutputBounds) && std::floor(time) == time)) { return kOfxStatFailed; }
    pixels = kRoundedOutputBounds[int(time)];
  }
  const double expected[]{pixels[0]*2.0/scale[0], pixels[1]/scale[1],
                          pixels[2]*2.0/scale[0], pixels[3]/scale[1]};
  for (int index=0; index<4; ++index) {
    if (region[index] != expected[index] || initial[index] != expected[index]) { return kOfxStatFailed; }
  }
  return kOfxStatReplyDefault;
}

OfxStatus sparseOutputRender(OfxImageEffectHandle effect, OfxPropertySetHandle in) {
  double time = 0;
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  int window[4]{};
  const int expectedWindow[] = {0, 0, 3, 2};
  if (properties->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      properties->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK ||
      !std::equal(window, window + 4, expectedWindow) ||
      images->clipGetHandle(effect, kOfxImageEffectOutputClipName, &clip, nullptr) != kOfxStatOK ||
      images->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return kOfxStatFailed; }
  struct Lease {
    OfxPropertySetHandle image;
    ~Lease() { if (image) { images->clipReleaseImage(image); } }
  } viewport{image};
  int stride = 0;
  void* data = nullptr;
  if (properties->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) != kOfxStatOK ||
      stride != -6144 * int(sizeof(OfxRGBAColourF)) ||
      properties->propGetPointer(image, kOfxImagePropData, 0, &data) != kOfxStatOK || !data) {
    return kOfxStatFailed;
  }
  const OfxRGBAColourF marker{0.25f, 0.5f, 0.75f, 1.0f};
  for (int y = 0; y < 2; ++y) {
    auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
    std::fill_n(row, 3, marker);
  }
  if (time == 0) { return kOfxStatOK; }
  auto fetch = [&](const OfxRectD& request, int left, int right) -> OfxStatus {
    OfxPropertySetHandle expanded = nullptr;
    const auto status = images->clipGetImage(clip, time, &request, &expanded);
    Lease loan{expanded};
    if (status != kOfxStatOK) { return status; }
    int bounds[4]{}, rod[4]{}, expandedStride = 0;
    void* expandedData = nullptr;
    if (!expanded ||
        properties->propGetIntN(expanded, kOfxImagePropBounds, 4, bounds) != kOfxStatOK ||
        properties->propGetIntN(expanded, kOfxImagePropRegionOfDefinition, 4, rod) != kOfxStatOK ||
        properties->propGetInt(expanded, kOfxImagePropRowBytes, 0, &expandedStride) != kOfxStatOK ||
        properties->propGetPointer(expanded, kOfxImagePropData, 0, &expandedData) != kOfxStatOK ||
        !expandedData || bounds[0] != left || bounds[2] != right ||
        bounds[1] != 0 || bounds[3] != 2 || expandedStride != stride ||
        rod[0] != -2048 || rod[1] != -32 || rod[2] != 4096 || rod[3] != 512) {
      return kOfxStatFailed;
    }
    const auto* pixels = static_cast<const OfxRGBAColourF*>(expandedData);
    const auto* shared = pixels - left;
    const auto& unwritten = pixels[left < 0 ? 0 : right - left - 1];
    return shared == data && std::memcmp(shared, &marker, sizeof(marker)) == 0 &&
        unwritten.r == 0.f && unwritten.a == 0.f ? kOfxStatOK : kOfxStatFailed;
  };
  OfxStatus left = kOfxStatFailed;
  std::thread concurrent([&] { left = fetch({-3072, 0, 6, 2}, -1536, 3); });
  const OfxStatus right = fetch({0, 0, 3072, 2}, 0, 1536);
  concurrent.join();
  // Model a plug-in that leaves its earlier viewport writes intact and reports
  // success despite a refused later fetch. The host still must drop the frame.
  if (left == kOfxStatErrMemory || right == kOfxStatErrMemory) { return kOfxStatOK; }
  return left == kOfxStatOK && right == kOfxStatOK ? kOfxStatOK : kOfxStatFailed;
}

OfxStatus domainRender(OfxImageEffectHandle effect, OfxPropertySetHandle in) {
  double time = -1;
  OfxRectD canonicalRod{};
  int window[4]{}, bounds[4]{}, pixelRod[4]{}, rowBytes = 0;
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  void* data = nullptr;
  if (!in || properties->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      properties->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK ||
      images->clipGetHandle(effect, kOfxImageEffectOutputClipName, &clip, nullptr) != kOfxStatOK ||
      images->clipGetRegionOfDefinition(clip, time, &canonicalRod) != kOfxStatOK ||
      images->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK || !image) { return kOfxStatFailed; }
  // All exits release the independent action-scoped image handle.
  struct Lease { OfxPropertySetHandle image; ~Lease() { images->clipReleaseImage(image); } } lease{image};
  if (properties->propGetIntN(image, kOfxImagePropBounds, 4, bounds) != kOfxStatOK ||
      properties->propGetIntN(image, kOfxImagePropRegionOfDefinition, 4, pixelRod) != kOfxStatOK ||
      properties->propGetInt(image, kOfxImagePropRowBytes, 0, &rowBytes) != kOfxStatOK ||
      properties->propGetPointer(image, kOfxImagePropData, 0, &data) != kOfxStatOK || !data ||
      !stringIs(image, kOfxImageEffectPropPreMultiplication, kOfxImageOpaque)) { return kOfxStatFailed; }
  const int partial[] = {1,0,3,2}, expanded[] = {-1,-1,4,3}, full[] = {0,0,3,2};
  const bool expands = time == 1 || time == 12;
  const int* expected = expands ? expanded : ((time == 0 || time == 4) ? partial : full);
  const double partialRod[] = {2,0.25,5.5,1.75}, expandedRod[] = {-2,-1,8,3}, fullRod[] = {0,0,6,2}, handledRod[] = {2,0,6,2};
  const double* expectedRod = time == 0 ? partialRod : (expands ? expandedRod : (time == 4 ? handledRod : fullRod));
  double roundedRod[4]{};
  if (modeIs("rounding_domain")) {
    if (time < 0 || time > 4 || std::floor(time) != time) { return kOfxStatFailed; }
    const double edge = std::nextafter(1.0 / 3.0, 1.0);
    roundedRod[2] = edge; roundedRod[3] = 1;
    if (time == 1) { roundedRod[2] = 2; roundedRod[3] = edge; }
    if (time == 2) { roundedRod[0] = -edge; }
    if (time == 3) { roundedRod[1] = -edge; roundedRod[2] = 2; roundedRod[3] = edge; }
    if (time == 4) { roundedRod[0] = 2.0 / .75; roundedRod[2] = 6.0 / .75; roundedRod[3] = 2.0 / .5; }
    expected = kRoundedOutputBounds[int(time)]; expectedRod = roundedRod;
  }
  const double rod[] = {canonicalRod.x1, canonicalRod.y1, canonicalRod.x2, canonicalRod.y2};
  // The shared image-domain fixture also runs as a complete-image producer.
  const bool fullWindow = std::equal(window, window + 4, expected);
  const bool viewportWindow = std::equal(window, window + 4, expands ? full : expected);
  const int regional[] = {1,-1,4,1};
  const bool expectedWindow = modeIs("region_transport")
      ? std::equal(window, window + 4, time == 1 ? regional : expected)
      : modeIs("viewport_window") ? viewportWindow : fullWindow || (tiledOutputMode() && viewportWindow);
  if (!expectedWindow) {
    return kOfxStatFailed;
  }
  for (int index=0; index<4; ++index) {
    if (bounds[index] != window[index] || pixelRod[index] != expected[index] || rod[index] != expectedRod[index]) { return kOfxStatFailed; }
  }
  if (rowBytes != -(pixelRod[2]-pixelRod[0])*int(sizeof(OfxRGBAColourF))) { return kOfxStatFailed; }
  if ((tiledOutputMode() && time == 1) || (modeIs("rounding_domain") && time == 0)) {
    const bool tiled = tiledOutputMode();
    const OfxRectD demand = tiled ? OfxRectD{-3,0,3.25,2} : OfxRectD{0,0,0.125,1};
    if (tiled) {
      const OfxRectD outside{-4,0,-3,1};
      OfxPropertySetHandle unavailable = nullptr;
      const auto status = images->clipGetImage(clip, time, &outside, &unavailable);
      if (unavailable) { images->clipReleaseImage(unavailable); }
      if (status != kOfxStatFailed || unavailable) { return kOfxStatFailed; }
    }
    const OfxRGBAColourF marker{0.25f, 0.5f, 1.0f, 0.75f};
    std::memcpy(data, &marker, sizeof(marker));
    OfxPropertySetHandle view = nullptr;
    if (images->clipGetImage(clip,time,&demand,&view) != kOfxStatOK || !view) { return kOfxStatFailed; }
    Lease viewLease{view};
    int viewBounds[4]{}, viewRod[4]{}, viewStride = 0;
    void* viewData = nullptr;
    char *imageId = nullptr, *viewId = nullptr;
    const int enclosed[] = {-1,0,2,2};
    if (view == image ||
        properties->propGetIntN(view,kOfxImagePropBounds,4,viewBounds) != kOfxStatOK ||
        properties->propGetIntN(view,kOfxImagePropRegionOfDefinition,4,viewRod) != kOfxStatOK ||
        properties->propGetInt(view,kOfxImagePropRowBytes,0,&viewStride) != kOfxStatOK ||
        properties->propGetPointer(view,kOfxImagePropData,0,&viewData) != kOfxStatOK ||
        properties->propGetString(image,kOfxImagePropUniqueIdentifier,0,&imageId) != kOfxStatOK || !imageId ||
        properties->propGetString(view,kOfxImagePropUniqueIdentifier,0,&viewId) != kOfxStatOK || !viewId ||
        std::strcmp(imageId,viewId) || viewStride != rowBytes ||
        std::memcmp(data, &marker, sizeof(marker))) { return kOfxStatFailed; }
    const ptrdiff_t offset = ptrdiff_t(viewBounds[1] - bounds[1]) * rowBytes
        + ptrdiff_t(viewBounds[0] - bounds[0]) * ptrdiff_t(sizeof(OfxRGBAColourF));
    if (viewData != static_cast<char*>(data) + offset) { return kOfxStatFailed; }
    if (tiled && !fullWindow) {
      const OfxRGBAColourF transparent{};
      if (std::memcmp(viewData, &transparent, sizeof(transparent))) { return kOfxStatFailed; }
    }
    const int* viewExpected = tiled ? enclosed : bounds;
    for (int index=0; index<4; ++index) {
      if (viewBounds[index] != viewExpected[index] || viewRod[index] != pixelRod[index]) { return kOfxStatFailed; }
    }
  }
  for (int y=window[1]; y<window[3]; ++y) {
    auto* row = static_cast<char*>(data) + ptrdiff_t(y-bounds[1])*rowBytes;
    for (int x=window[0]; x<window[2]; ++x) {
      const OfxRGBAColourF value{float(x+4)/16, float(y+3)/8, float(time)/16, 0.25f};
      std::memcpy(row + ptrdiff_t(x-bounds[0])*sizeof(value), &value, sizeof(value));
    }
  }
  return kOfxStatOK;
}

OfxStatus dispatch(const char* action, const void* handle,
                    OfxPropertySetHandle in, OfxPropertySetHandle out) {
  if (!action) { return kOfxStatErrValue; }
  if (modeIs("required_source") || modeIs("required_aux") || spatialDefaultsMode() || imageDomainMode()) {
    const char* path = std::getenv("MONDRIAN_OPENFX_GENERATOR_ACTION_LOG");
    if (!path || !*path) { return kOfxStatErrValue; }
    std::ofstream file(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
    file << action << '\n';
    file.flush();
    if (!file.good()) { return kOfxStatFailed; }
  }
  if (std::strcmp(action, kOfxActionLoad) == 0) { return load(); }
  if (!properties || !images || !parameters) { return kOfxStatErrMissingHostFeature; }
  const auto effect = static_cast<OfxImageEffectHandle>(const_cast<void*>(handle));
  if (std::strcmp(action, kOfxActionDescribe) == 0) { return describe(effect); }
  if (std::strcmp(action, kOfxImageEffectActionDescribeInContext) == 0) {
    return describeInContext(effect, in);
  }
  if (std::strcmp(action, kOfxActionCreateInstance) == 0) {
    if (parametricDefaultsMode()) {
      OfxParamSetHandle params = nullptr;
      double values[3]{};
      if (images->getParamSet(effect, &params) != kOfxStatOK ||
          !parametricValues(params, 0.0, values) ||
          values[0] != 0.25 || values[1] != 0.0 || values[2] != -0.25) {
        return kOfxStatFailed;
      }
    }
    return generatorInstance(effect) && (!spatialDefaultsMode() || spatialInitialDefaults(effect)) ? kOfxStatOK : kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0) {
    return clipParDefaultsMode() || clipRateDefaultsMode() ? clipDefaults(effect, out) : clipPreferences(out);
  }
  if (imageDomainMode() && std::strcmp(action, kOfxImageEffectActionGetRegionOfDefinition) == 0) { return domainDefinition(in, out); }
  if ((modeIs("rounding_domain") || modeIs("viewport_window") || modeIs("region_transport")) &&
      std::strcmp(action, kOfxImageEffectActionGetRegionsOfInterest) == 0) {
    return outputRegion(in, out);
  }
  if (std::strcmp(action, kOfxImageEffectActionRender) == 0) {
    if (modeIs("sparse_output")) { return sparseOutputRender(effect, in); }
    return imageDomainMode() ? domainRender(effect, in) : render(effect, in);
  }
  if (std::strcmp(action, kOfxActionDestroyInstance) == 0) { return kOfxStatOK; }
  if (std::strcmp(action, kOfxActionUnload) == 0) {
    parametric = nullptr;
    properties = nullptr;
    images = nullptr;
    parameters = nullptr;
    return kOfxStatOK;
  }
  return kOfxStatReplyDefault;
}

// No C++ exception may escape the plug-in entry point into the host.
OfxStatus mainEntry(const char* action, const void* handle,
                    OfxPropertySetHandle in, OfxPropertySetHandle out) {
  try { return dispatch(action, handle, in, out); }
  catch (...) { return kOfxStatErrUnknown; }
}

void setHost(OfxHost* value) { host = value; }
OfxPlugin plugin = {kOfxImageEffectPluginApi, kOfxImageEffectPluginApiVersion,
    "org.mondrian.fixture.ofx-generator", 1, 0, setHost, mainEntry};
} // namespace

extern "C" {
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &plugin : nullptr; }
OfxExport int OfxGetNumberOfPlugins() { return 1; }
}
