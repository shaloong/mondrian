#include <fstream>
#include <filesystem>
#ifdef _WIN32
#include <process.h>
#else
#include <unistd.h>
#endif
// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Test-only contract probe around the externally checked-out official example.
#define OfxGetPlugin MondrianReferenceGetPlugin
#define OfxGetNumberOfPlugins MondrianReferenceGetNumberOfPlugins
#include "Examples/Basic/basic.cpp"
#undef OfxGetPlugin
#undef OfxGetNumberOfPlugins
#include <cstdlib>
#include <atomic>
#include "ofxDrawSuite.h"
#include "ofxInteract.h"
#include "ofxMultiThread.h"
#include <algorithm>
#include <chrono>
#include <thread>
#include <map>
#include <string>
#include <limits>
#include <cmath>
#include <array>
#include <iterator>
#include <initializer_list>
#include <mutex>
#include <cstring>
#include <cstdint>
#include <utility>
#include <type_traits>
#include "ofxGPURender.h"
#include "ofxProgress.h"
#include "ofxMessage.h"
#include "ofxTimeLine.h"

namespace {
int bootstrapPhase = 0;
bool cpuDisabled = false;

// Both supported profiles must agree with their advertised and fetchable
// suites. A direct no-Viewer ABI test still has the original OFX 1.4 profile.
int expectedHostMinor(const OfxHost* host, const OfxPropertySuiteV1* properties) {
  int overlays = -1, major = -1, minor = -1;
  if (properties->propGetInt(host->host, kOfxImageEffectPropSupportsOverlays, 0, &overlays) != kOfxStatOK ||
      (overlays != 0 && overlays != 1) ||
      properties->propGetInt(host->host, kOfxPropAPIVersion, 0, &major) != kOfxStatOK || major != 1 ||
      properties->propGetInt(host->host, kOfxPropAPIVersion, 1, &minor) != kOfxStatOK ||
      minor != (overlays ? 5 : 4) ||
      (host->fetchSuite(host->host, kOfxInteractSuite, 1) != nullptr) != (overlays != 0) ||
      (host->fetchSuite(host->host, kOfxDrawSuite, 1) != nullptr) != (overlays != 0) ||
      host->fetchSuite(host->host, kOfxDrawSuite, 2)) {
    return -1;
  }
  return minor;
}

bool honestHostCapabilities(const OfxHost* host) {
  if (!host || !host->host || !host->fetchSuite) { return false; }
  const auto* properties = static_cast<const OfxPropertySuiteV1*>(
      host->fetchSuite(host->host, kOfxPropertySuite, 1));
  if (!properties) { return false; }
  const auto advertises = [&](const char* name, std::initializer_list<const char*> expected) {
    int dimension = -1;
    if (properties->propGetDimension(host->host, name, &dimension) != kOfxStatOK ||
        dimension != static_cast<int>(expected.size())) { return false; }
    int index = 0;
    for (const char* token : expected) {
      char* value = nullptr;
      if (properties->propGetString(host->host, name, index++, &value) != kOfxStatOK ||
          !value || std::strcmp(value, token) != 0) { return false; }
    }
    return true;
  };
  if (!advertises(kOfxImageEffectPropSupportedPixelDepths, {kOfxBitDepthFloat, kOfxBitDepthShort, kOfxBitDepthByte, kOfxBitDepthHalf}) ||
      !advertises(kOfxImageEffectPropSupportedComponents,
                  {kOfxImageComponentRGBA, kOfxImageComponentAlpha, kOfxImageComponentRGB}) ||
      !advertises(kOfxImageEffectPropSupportedContexts,
                  {kOfxImageEffectContextFilter, kOfxImageEffectContextGenerator, kOfxImageEffectContextRetimer}) ||
      !advertises(kOfxImageEffectPropCPURenderSupported, {"true"})) {
    return false;
  }
  // Native full-RoD images may differ in size/origin (ADR0015). This flag
  // does not grant tiles, upstream RoI scheduling or non-unit render scales.
  int multiResolution = -1;
  if (properties->propGetInt(host->host, kOfxImageEffectPropSupportsMultiResolution,
          0, &multiResolution) != kOfxStatOK || multiResolution != 1) { return false; }
  int temporal = -1;
  if (properties->propGetInt(host->host, kOfxImageEffectPropTemporalClipAccess,
          0, &temporal) != kOfxStatOK || temporal != 1) { return false; }
  int tiles = -1;
  if (properties->propGetInt(host->host, kOfxImageEffectPropSupportsTiles,
          0, &tiles) != kOfxStatOK || tiles != 1) { return false; }
  if (expectedHostMinor(host, properties) < 0) { return false; }
  int multipleDepths = -1;
  if (properties->propGetInt(host->host, kOfxImageEffectPropSupportsMultipleClipDepths,
          0, &multipleDepths) != kOfxStatOK || multipleDepths != 1) { return false; }
  for (const char* name : {kOfxImageEffectPropSupportsMultipleClipPARs,
                           kOfxParamHostPropSupportsCustomInteract}) {
    int value = -1;
    if (properties->propGetInt(host->host, name, 0, &value) != kOfxStatOK || value != 0) {
      return false;
    }
  }
  return true;
}

// Host-only property contracts. Always use the cached suite while probing the
// private Host pointer: a legacy reset clears it, so restore before any fetchSuite.
bool readonlyHostIntegers(const OfxPropertySuiteV1* properties, OfxPropertySetHandle host,
                          const char* name, const std::array<int, 2>& expected) {
  int dimension = 0;
  std::array<int, 2> before{};
  if (properties->propGetDimension(host, name, &dimension) != kOfxStatOK || dimension != 2 ||
      properties->propGetIntN(host, name, 2, before.data()) != kOfxStatOK || before != expected) { return false; }
  const auto check = [&](OfxStatus status) {
    std::array<int, 2> after{};
    int size = 0;
    const bool unchanged = properties->propGetDimension(host, name, &size) == kOfxStatOK && size == 2 &&
        properties->propGetIntN(host, name, 2, after.data()) == kOfxStatOK && after == before;
    if (!unchanged && properties->propSetIntN(host, name, 2, before.data()) != kOfxStatOK) { return false; }
    return status == kOfxStatErrValue && unchanged;
  };
  const int replacement[2] = {91, 92};
  bool valid = check(properties->propSetInt(host, name, 0, replacement[0]));
  valid = check(properties->propSetIntN(host, name, 2, replacement)) && valid;
  valid = check(properties->propReset(host, name)) && valid;
  return valid;
}

bool readonlyHostString(const OfxPropertySuiteV1* properties, OfxPropertySetHandle host,
                        const char* name, const char* expected) {
  char* value = nullptr;
  int dimension = 0;
  if (properties->propGetDimension(host, name, &dimension) != kOfxStatOK || dimension != 1 ||
      properties->propGetString(host, name, 0, &value) != kOfxStatOK || !value || std::string(value) != expected) { return false; }
  const std::string before(value);
  const auto check = [&](OfxStatus status) {
    char* after = nullptr;
    int size = 0;
    const bool unchanged = properties->propGetDimension(host, name, &size) == kOfxStatOK && size == 1 &&
        properties->propGetString(host, name, 0, &after) == kOfxStatOK && after && before == after;
    const char* original[] = {before.c_str()};
    if (!unchanged && properties->propSetStringN(host, name, 1, original) != kOfxStatOK) { return false; }
    return status == kOfxStatErrValue && unchanged;
  };
  const char* replacement[] = {"B06 must not replace a Host property"};
  bool valid = check(properties->propSetString(host, name, 0, replacement[0]));
  valid = check(properties->propSetStringN(host, name, 1, replacement)) && valid;
  valid = check(properties->propReset(host, name)) && valid;
  return valid;
}

bool readonlyHostPointer(const OfxPropertySuiteV1* properties, OfxPropertySetHandle host) {
  constexpr const char* name = "sf.openfx.net.OfxHostSupportHostPointer";
  void* before = nullptr;
  int dimension = 0;
  if (properties->propGetDimension(host, name, &dimension) != kOfxStatOK || dimension != 1 ||
      properties->propGetPointer(host, name, 0, &before) != kOfxStatOK || !before) { return false; }
  const auto check = [&](OfxStatus status) {
    void* after = nullptr;
    int size = 0;
    const bool unchanged = properties->propGetDimension(host, name, &size) == kOfxStatOK && size == 1 &&
        properties->propGetPointer(host, name, 0, &after) == kOfxStatOK && after == before;
    if (!unchanged) {
      // Never call host->fetchSuite between reset and this same-suite restore.
      if (properties->propSetPointer(host, name, 0, before) != kOfxStatOK ||
          properties->propGetPointer(host, name, 0, &after) != kOfxStatOK || after != before) { std::abort(); }
    }
    return status == kOfxStatErrValue && unchanged;
  };
  void* original[] = {before};
  bool valid = check(properties->propSetPointer(host, name, 0, before));
  valid = check(properties->propSetPointerN(host, name, 1, original)) && valid;
  valid = check(properties->propReset(host, name)) && valid;
  return valid;
}

bool readonlyHostProperties(const OfxHost* host) {
  const auto* properties = host ? static_cast<const OfxPropertySuiteV1*>(
      host->fetchSuite(host->host, kOfxPropertySuite, 1)) : nullptr;
  if (!properties) { return false; }
  bool valid = readonlyHostPointer(properties, host->host);
  valid = (host->fetchSuite(host->host, kOfxPropertySuite, 1) == properties) && valid;
  const int minor = expectedHostMinor(host, properties);
  valid = minor >= 0 && readonlyHostIntegers(properties, host->host, kOfxPropAPIVersion, {1, minor}) && valid;
  valid = readonlyHostIntegers(properties, host->host, kOfxPropVersion, {1, 0}) && valid;
  valid = readonlyHostString(properties, host->host, kOfxPropType, kOfxTypeImageEffectHost) && valid;
  valid = readonlyHostString(properties, host->host, kOfxPropName, "Mondrian") && valid;
  valid = readonlyHostString(properties, host->host, kOfxPropLabel, "Mondrian") && valid;
  valid = readonlyHostString(properties, host->host, kOfxPropVersionLabel, "1.0") && valid;
  return valid;
}

bool hostParameterLimit(const OfxHost* host) {
  const auto* properties = host ? static_cast<const OfxPropertySuiteV1*>(
      host->fetchSuite(host->host, kOfxPropertySuite, 1)) : nullptr;
  int limit = -2;
  return properties && properties->propGetInt(host->host, kOfxParamHostPropMaxParameters, 0, &limit) == kOfxStatOK && limit == 4096;
}

bool addHostParameterCountProbe(const void* handle, bool overflow) {
  OfxParamSetHandle parameters = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) != kOfxStatOK) { return false; }
  // The untouched pinned Basic defines six value parameters, one Group, one Page.
  // All eight are descriptor parameters, even though only six enter author values.
  for (const char* name : {"scale", "scaleComponents", "componentScales", "scaleR", "scaleG", "scaleB", "scaleA", "Main"}) {
    OfxParamHandle parameter = nullptr;
    if (gParamHost->paramGetHandle(parameters, name, &parameter, nullptr) != kOfxStatOK || !parameter) { return false; }
  }
  const int total = overflow ? 4097 : 4096;
  for (int index = 8; index < total; ++index) {
    const std::string name = "host_limit_group_" + std::to_string(index);
    OfxPropertySetHandle properties = nullptr;
    if (gParamHost->paramDefine(parameters, kOfxParamTypeGroup, name.c_str(), &properties) != kOfxStatOK || !properties) { return false; }
  }
  return true;
}

// Describe-only boundary: the untouched Basic context also contains Group/Page,
// so define this context independently to exercise all 4096 exported values.
bool defineHostNumericParameterCountProbe(const void* handle, bool overflow) {
  const auto effect = (OfxImageEffectHandle)handle;
  for (const char* name : {kOfxImageEffectSimpleSourceClipName, kOfxImageEffectOutputClipName}) {
    OfxPropertySetHandle properties = nullptr;
    if (gEffectHost->clipDefine(effect, name, &properties) != kOfxStatOK || !properties ||
        gPropHost->propSetString(properties, kOfxImageEffectPropSupportedComponents, 0,
                                kOfxImageComponentRGBA) != kOfxStatOK) { return false; }
  }
  OfxParamSetHandle parameters = nullptr;
  if (gEffectHost->getParamSet(effect, &parameters) != kOfxStatOK) { return false; }
  for (int index = 0; index < 4096; ++index) {
    const std::string name = "host_value_" + std::to_string(index);
    OfxPropertySetHandle properties = nullptr;
    if (gParamHost->paramDefine(parameters, kOfxParamTypeDouble, name.c_str(), &properties) != kOfxStatOK || !properties ||
        gPropHost->propSetString(properties, kOfxPropLabel, 0, name.c_str()) != kOfxStatOK ||
        gPropHost->propSetString(properties, kOfxParamPropDoubleType, 0, kOfxParamDoubleTypePlain) != kOfxStatOK ||
        gPropHost->propSetDouble(properties, kOfxParamPropDefault, 0, 0.5) != kOfxStatOK ||
        gPropHost->propSetDouble(properties, kOfxParamPropMin, 0, 0.0) != kOfxStatOK ||
        gPropHost->propSetDouble(properties, kOfxParamPropMax, 0, 1.0) != kOfxStatOK ||
        gPropHost->propSetDouble(properties, kOfxParamPropDisplayMin, 0, 0.0) != kOfxStatOK ||
        gPropHost->propSetDouble(properties, kOfxParamPropDisplayMax, 0, 1.0) != kOfxStatOK) { return false; }
  }
  if (overflow) {
    OfxPropertySetHandle properties = nullptr;
    if (gParamHost->paramDefine(parameters, kOfxParamTypeGroup, "host_extra_group", &properties) != kOfxStatOK || !properties) { return false; }
  }
  return true;
}

// Describe-only temporal admission controls. Define an independent zero-parameter
// context through legal descriptor APIs; never fetch an instance Clip handle here.
bool temporalClipAdmissionMode(const std::string& selected) {
  return selected == "clip_temporal_source" || selected == "clip_temporal_output" ||
      selected == "clip_temporal_optional";
}
bool defineTemporalClipAdmissionProbe(const void* handle, const std::string& selected) {
  const auto effect = (OfxImageEffectHandle)handle;
  OfxPropertySetHandle properties = nullptr;
  int temporal = -1;
  if (gEffectHost->getPropertySet(effect, &properties) != kOfxStatOK || !properties ||
      gPropHost->propGetInt(properties, kOfxImageEffectPropTemporalClipAccess, 0, &temporal) != kOfxStatOK ||
      temporal != 0 ||
      gPropHost->propGetInt(gHost->host, kOfxImageEffectPropTemporalClipAccess, 0, &temporal) != kOfxStatOK ||
      temporal != 1) { return false; }
  for (const char* name : {kOfxImageEffectSimpleSourceClipName, kOfxImageEffectOutputClipName,
                           "TemporalOptional"}) {
    const bool optional = std::strcmp(name, "TemporalOptional") == 0;
    if (optional && selected != "clip_temporal_optional") { continue; }
    const int expected = optional ||
        (selected == "clip_temporal_source" && std::strcmp(name, kOfxImageEffectSimpleSourceClipName) == 0) ||
        (selected == "clip_temporal_output" && std::strcmp(name, kOfxImageEffectOutputClipName) == 0);
    properties = nullptr;
    int observed = -1, dimension = 0;
    if (gEffectHost->clipDefine(effect, name, &properties) != kOfxStatOK || !properties ||
        gPropHost->propSetString(properties, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA) != kOfxStatOK ||
        gPropHost->propSetInt(properties, kOfxImageClipPropOptional, 0, optional ? 1 : 0) != kOfxStatOK ||
        gPropHost->propSetInt(properties, kOfxImageEffectPropTemporalClipAccess, 0, expected) != kOfxStatOK ||
        gPropHost->propGetDimension(properties, kOfxImageEffectPropTemporalClipAccess, &dimension) != kOfxStatOK || dimension != 1 ||
        gPropHost->propGetInt(properties, kOfxImageEffectPropTemporalClipAccess, 0, &observed) != kOfxStatOK || observed != expected ||
        gPropHost->propGetInt(properties, kOfxImageClipPropOptional, 0, &observed) != kOfxStatOK || observed != (optional ? 1 : 0)) { return false; }
  }
  return true;
}

bool writablePluginLabels(const void* handle, bool parameter) {
  OfxPropertySetHandle properties = nullptr;
  if (parameter) {
    OfxParamSetHandle parameters = nullptr;
    OfxParamHandle scale = nullptr;
    if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) != kOfxStatOK ||
        gParamHost->paramGetHandle(parameters, "scale", &scale, &properties) != kOfxStatOK) { return false; }
  } else if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &properties) != kOfxStatOK) { return false; }
  const char* label = parameter ? "Writable parameter label" : "Writable plugin descriptor label";
  char* observed = nullptr;
  return gPropHost->propSetString(properties, kOfxPropLabel, 0, label) == kOfxStatOK &&
      gPropHost->propGetString(properties, kOfxPropLabel, 0, &observed) == kOfxStatOK && observed && std::string(observed) == label;
}

// Owner project facts remain fixed while image/clip PAR may change.
std::map<const void*, std::array<double, 3>> canonicalProjects;
bool canonicalProgressiveContract(const void* handle, OfxPropertySetHandle in) {
  OfxPropertySetHandle properties = nullptr;
  OfxImageClipHandle source = nullptr;
  OfxRectD rod{};
  double par = 0.0, imagePar = 0.0, size[2]{}, extent[2]{}, offset[2]{}, time = 0.0;
  OfxPropertySetHandle sourceProperties = nullptr;
  const auto* timeline = static_cast<const OfxTimeLineSuiteV1*>(
      gHost->fetchSuite(gHost->host, kOfxTimeLineSuite, 1));
  if (!timeline || timeline->getTime(const_cast<void*>(handle), &time) != kOfxStatOK ||
      gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &properties) != kOfxStatOK ||
      gPropHost->propGetDouble(properties, kOfxImageEffectPropProjectPixelAspectRatio, 0, &par) != kOfxStatOK ||
      gPropHost->propGetDoubleN(properties, kOfxImageEffectPropProjectSize, 2, size) != kOfxStatOK ||
      gPropHost->propGetDoubleN(properties, kOfxImageEffectPropProjectExtent, 2, extent) != kOfxStatOK ||
      gPropHost->propGetDoubleN(properties, kOfxImageEffectPropProjectOffset, 2, offset) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, &sourceProperties) != kOfxStatOK ||
      gPropHost->propGetDouble(sourceProperties, kOfxImagePropPixelAspectRatio, 0, &imagePar) != kOfxStatOK ||
      gEffectHost->clipGetRegionOfDefinition(source, time, &rod) != kOfxStatOK ||
      !std::isfinite(size[0]) || !std::isfinite(extent[0]) || par <= 0.0 ||
      size[0] != extent[0] || size[1] != extent[1] ||
      offset[0] != 0.0 || offset[1] != 0.0 ||
      rod.x1 != 0.0 || rod.y1 != 0.0) { return false; }
  const std::array<double, 3> project{size[0], size[1], par};
  const auto admitted = canonicalProjects.emplace(handle, project);
  if (admitted.second) {
    // Existing full-canvas controls bind their initial image geometry as the
    // project. Later image PAR changes cannot redefine that owner window.
    if (size[0] != rod.x2 || size[1] != rod.y2 || par != imagePar) { return false; }
  } else if (admitted.first->second != project) { return false; }
  if (in) {
    char* field = nullptr;
    int window[4]{};
    if (gPropHost->propGetString(in, kOfxImageEffectPropFieldToRender, 0, &field) != kOfxStatOK ||
        !field || std::string(field) != kOfxImageFieldNone ||
        gPropHost->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK ||
        window[0] != 0 || window[1] != 0 ||
        window[2] * imagePar != rod.x2 || window[3] != rod.y2) { return false; }
  }
  return true;
}

// Independent two-window oracle, separate from the 3x5 Source/Output raster.
std::map<const void*, std::array<double, 3>> ownerProjects;
bool ownerProjectContract(const void* handle, OfxPropertySetHandle in, OfxPointD scale = {1, 1}) {
  OfxPropertySetHandle props = nullptr, sourceProps = nullptr;
  OfxImageClipHandle source = nullptr;
  const auto* timeline = static_cast<const OfxTimeLineSuiteV1*>(gHost->fetchSuite(gHost->host, kOfxTimeLineSuite, 1));
  double time = 0.0, par = 0.0, imagePar = 0.0, size[2]{}, extent[2]{}, offset[2]{};
  OfxRectD rod{};
  if (!timeline || timeline->getTime(const_cast<void*>(handle), &time) != kOfxStatOK ||
      gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK ||
      gPropHost->propGetDoubleN(props, kOfxImageEffectPropProjectSize, 2, size) != kOfxStatOK ||
      gPropHost->propGetDoubleN(props, kOfxImageEffectPropProjectExtent, 2, extent) != kOfxStatOK ||
      gPropHost->propGetDoubleN(props, kOfxImageEffectPropProjectOffset, 2, offset) != kOfxStatOK ||
      gPropHost->propGetDouble(props, kOfxImageEffectPropProjectPixelAspectRatio, 0, &par) != kOfxStatOK ||
      par != 2.0 || offset[0] != 0.0 || offset[1] != 0.0 ||
      size[0] != extent[0] || size[1] != extent[1] ||
      !((size[0] == 20.0 && size[1] == 7.0) || (size[0] == 24.0 && size[1] == 9.0)) ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, &sourceProps) != kOfxStatOK ||
      gPropHost->propGetDouble(sourceProps, kOfxImagePropPixelAspectRatio, 0, &imagePar) != kOfxStatOK ||
      gEffectHost->clipGetRegionOfDefinition(source, time, &rod) != kOfxStatOK ||
      rod.x1 != 0.0 || rod.y1 != 0.0 || rod.x2 != 3.0 * imagePar / scale.x || rod.y2 != 5.0 / scale.y) { return false; }
  const std::array<double, 3> project{size[0], size[1], par};
  const auto admitted = ownerProjects.emplace(handle, project);
  if (!admitted.second && admitted.first->second != project) { return false; }
  if (in) {
    int window[4]{};
    if (gPropHost->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK ||
        window[0] != 0 || window[1] != 0 || window[2] != 3 || window[3] != 5) { return false; }
  }
  return true;
}
bool ownerProjectOutput(const void* handle, OfxPropertySetHandle in) {
  OfxImageClipHandle output = nullptr;
  OfxPropertySetHandle image = nullptr;
  double time = 0.0, par = 0.0, scale[2]{}, imageScale[2]{};
  if (gPropHost->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
      !ownerProjectContract(handle, in, {scale[0], scale[1]}) ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &output, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(output, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  int bounds[4]{}, stride = 0;
  bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
      gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK &&
      gPropHost->propGetDouble(image, kOfxImagePropPixelAspectRatio, 0, &par) == kOfxStatOK &&
      gPropHost->propGetDoubleN(image, kOfxImageEffectPropRenderScale, 2, imageScale) == kOfxStatOK &&
      imageScale[0] == scale[0] && imageScale[1] == scale[1] &&
      bounds[0] == 0 && bounds[1] == 0 && bounds[2] == 3 && bounds[3] == 5;
  if (valid) {
    const auto& project = ownerProjects.at(handle);
    for (int y = 0; y < 5; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
      for (int x = 0; x < 3; ++x) {
        row[x].r += static_cast<float>(project[0] / 64.0);
        row[x].g += static_cast<float>(project[1] / 64.0);
        row[x].b += static_cast<float>(par / 16.0);
      }
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}

bool canonicalCoordinateOutput(const void* handle, OfxPropertySetHandle in) {
  OfxImageClipHandle output = nullptr;
  OfxPropertySetHandle image = nullptr;
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &output, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(output, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  int bounds[4]{}, stride = 0;
  double par = 0.0;
  bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
      gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK &&
      gPropHost->propGetDouble(image, kOfxImagePropPixelAspectRatio, 0, &par) == kOfxStatOK &&
      bounds[0] == 0 && bounds[1] == 0 && bounds[2] > 0 && bounds[3] > 0;
  if (valid) {
    for (int y = bounds[1]; y < bounds[3]; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
      for (int x = bounds[0]; x < bounds[2]; ++x) {
        row[x].r += static_cast<float>((x + 0.5) * par / 32.0);
        row[x].g += static_cast<float>((y + 0.5) / 64.0);
      }
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}

struct ActionState {
  bool changing = false;
  int changes = 0;
  int renders = 0;
  int scaleChanges = 0;
  int pendingSwapMode = -1;
  enum class Sequence { Pending, Rendering, Closed };
  Sequence sequence = Sequence::Pending;
  std::array<double, 2> range{};
  float accumulatedRed = 0.0f;
  OfxImageMemoryHandle orderedMemory = nullptr;
  int bracketReason = 0;
  std::array<int, 2> parameterReasons{};
  size_t parameterReasonCount = 0;
};
std::map<const void*, ActionState> actions;

int parameterChangeReason(OfxPropertySetHandle in) {
  char* reason = nullptr;
  if (gPropHost->propGetString(in, kOfxPropChangeReason, 0, &reason) != kOfxStatOK || !reason) { return 0; }
  if (std::strcmp(reason, kOfxChangeUserEdited) == 0) { return 1; }
  if (std::strcmp(reason, kOfxChangeTime) == 0) { return 2; }
  return 0;
}

bool accumulateOutput(const void* handle, OfxPropertySetHandle in, ActionState& state,
                      bool withHistory, bool regionalHistory) {
  OfxImageClipHandle output = nullptr;
  OfxPropertySetHandle image = nullptr;
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &output, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(output, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  int bounds[4]{}, stride = 0;
  const bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
      gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK &&
      bounds[0] < bounds[2] && bounds[1] < bounds[3];
  if (valid) {
    if (withHistory && time > state.range[0]) {
      OfxImageClipHandle source = nullptr;
      OfxPropertySetHandle previous = nullptr;
      const OfxRectD region{1., 1., 2., 2.};
      if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle,
                                     kOfxImageEffectSimpleSourceClipName, &source, nullptr) != kOfxStatOK ||
          gEffectHost->clipGetImage(source, time - 1.0, regionalHistory ? &region : nullptr, &previous) != kOfxStatOK || !previous) {
        gEffectHost->clipReleaseImage(image);
        return false;
      }
      void* previousData = nullptr;
      int previousBounds[4]{};
      const bool havePixel =
          gPropHost->propGetPointer(previous, kOfxImagePropData, 0, &previousData) == kOfxStatOK && previousData &&
          (!regionalHistory ||
           (gPropHost->propGetIntN(previous, kOfxImagePropBounds, 4, previousBounds) == kOfxStatOK &&
            previousBounds[0] == 1 && previousBounds[1] == 1 &&
            previousBounds[2] == 2 && previousBounds[3] == 2));
      if (havePixel) { state.accumulatedRed += static_cast<const OfxRGBAColourF*>(previousData)->r; }
      if (gEffectHost->clipReleaseImage(previous) != kOfxStatOK || !havePixel) {
        gEffectHost->clipReleaseImage(image);
        return false;
      }
    }
    state.accumulatedRed += static_cast<OfxRGBAColourF*>(data)->r;
    for (int y = 0; y < bounds[3] - bounds[1]; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
      for (int x = 0; x < bounds[2] - bounds[0]; ++x) { row[x].r = state.accumulatedRed; }
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}
std::string mode() {
  const char* value = std::getenv("MONDRIAN_OPENFX_SESSION_PROBE_MODE");
  return value ? value : "normal";
}
struct CompoundParameter {
  const char* name;
  const char* type;
  int dimensions;
  bool integer;
  std::array<double, 4> defaults;
};
const CompoundParameter compounds[] = {
  {"point2", kOfxParamTypeDouble2D, 2, false, {0.12500000000000003, 10.000000000000002}},
  {"point3", kOfxParamTypeDouble3D, 3, false, {-0.5000000000000001, 1.0000000000000002, 2.0000000000000004}},
  {"rgb", kOfxParamTypeRGB, 3, false, {0.10000000000000002, 0.20000000000000004, 0.30000000000000004}},
  {"rgba", kOfxParamTypeRGBA, 4, false, {0.12500000000000003, 0.25000000000000006, 0.5000000000000001, 0.7500000000000001}},
  {"integer2", kOfxParamTypeInteger2D, 2, true, {-123456789, 123456789}},
  {"integer3", kOfxParamTypeInteger3D, 3, true, {-2147483648.0, 0, 2147483647.0}}
};
bool defineCompounds(const void* handle) {
  const auto selected = mode();
  const bool canonicalCurves = selected == "canonical_curves";
  const bool animates = canonicalCurves || selected == "compound_constant_animatable" ||
      selected == "compound_frame_sample";
  OfxParamSetHandle params = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK) { return false; }
  for (const auto& parameter : compounds) {
    OfxPropertySetHandle props = nullptr;
    if (gParamHost->paramDefine(params, parameter.type, parameter.name, &props) != kOfxStatOK ||
        gPropHost->propSetString(props, kOfxPropLabel, 0, parameter.name) != kOfxStatOK ||
        gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, animates ? 1 : 0) != kOfxStatOK) { return false; }
    if ((parameter.type == std::string(kOfxParamTypeDouble2D) || parameter.type == std::string(kOfxParamTypeDouble3D)) &&
        gPropHost->propSetString(props, kOfxParamPropDoubleType, 0,
            canonicalCurves ? kOfxParamDoubleTypeAngle : kOfxParamDoubleTypePlain) != kOfxStatOK) { return false; }
    for (int index = 0; index < parameter.dimensions; ++index) {
      if (parameter.integer) {
        const int value = static_cast<int>(parameter.defaults[index]);
        const int minimum = parameter.dimensions == 2 ? (index == 0 ? -200000000 : 0)
            : index == 0 ? std::numeric_limits<int>::min() : index == 1 ? 0 : std::numeric_limits<int>::max() - 32;
        const int maximum = parameter.dimensions == 2 ? (index == 0 ? -100000000 : 200000000)
            : index == 0 ? std::numeric_limits<int>::min() + 32 : index == 1 ? 4 : std::numeric_limits<int>::max();
        if (gPropHost->propSetInt(props, kOfxParamPropDefault, index, value) != kOfxStatOK ||
            gPropHost->propSetInt(props, kOfxParamPropMin, index, minimum) != kOfxStatOK ||
            gPropHost->propSetInt(props, kOfxParamPropMax, index, maximum) != kOfxStatOK ||
            gPropHost->propSetInt(props, kOfxParamPropDisplayMin, index, minimum) != kOfxStatOK ||
            gPropHost->propSetInt(props, kOfxParamPropDisplayMax, index, maximum) != kOfxStatOK) { return false; }
      } else {
        const double low = parameter.defaults[index] - index - 1;
        const double high = parameter.defaults[index] + index + 1;
        if (gPropHost->propSetDouble(props, kOfxParamPropDefault, index, parameter.defaults[index]) != kOfxStatOK ||
            gPropHost->propSetDouble(props, kOfxParamPropMin, index, low) != kOfxStatOK ||
            gPropHost->propSetDouble(props, kOfxParamPropMax, index, high) != kOfxStatOK ||
            gPropHost->propSetDouble(props, kOfxParamPropDisplayMin, index, low) != kOfxStatOK ||
            gPropHost->propSetDouble(props, kOfxParamPropDisplayMax, index, high) != kOfxStatOK) { return false; }
      }
    }
  }
  return true;
}
template<class T, int N>
OfxStatus readCompound(OfxParamHandle parameter, bool timed, double time, std::array<double, 4>& output) {
  std::array<T, N> values{};
  for (int index = 0; index < N; ++index) { values[index] = static_cast<T>(output[index]); }
  OfxStatus status;
  if constexpr (N == 2) {
    status = timed ? gParamHost->paramGetValueAtTime(parameter, time, &values[0], &values[1])
                   : gParamHost->paramGetValue(parameter, &values[0], &values[1]);
  } else if constexpr (N == 3) {
    status = timed ? gParamHost->paramGetValueAtTime(parameter, time, &values[0], &values[1], &values[2])
                   : gParamHost->paramGetValue(parameter, &values[0], &values[1], &values[2]);
  } else {
    status = timed ? gParamHost->paramGetValueAtTime(parameter, time, &values[0], &values[1], &values[2], &values[3])
                   : gParamHost->paramGetValue(parameter, &values[0], &values[1], &values[2], &values[3]);
  }
  for (int index = 0; index < N; ++index) { output[index] = values[index]; }
  return status;
}
template<class T, int N>
OfxStatus writeCompound(OfxParamHandle parameter, bool timed, double time, const std::array<double, 4>& value) {
  std::array<T, N> values{};
  for (int index = 0; index < N; ++index) { values[index] = static_cast<T>(value[index]); }
  if constexpr (N == 2) {
    return timed ? gParamHost->paramSetValueAtTime(parameter, time, values[0], values[1])
                 : gParamHost->paramSetValue(parameter, values[0], values[1]);
  } else if constexpr (N == 3) {
    return timed ? gParamHost->paramSetValueAtTime(parameter, time, values[0], values[1], values[2])
                 : gParamHost->paramSetValue(parameter, values[0], values[1], values[2]);
  } else {
    return timed ? gParamHost->paramSetValueAtTime(parameter, time, values[0], values[1], values[2], values[3])
                 : gParamHost->paramSetValue(parameter, values[0], values[1], values[2], values[3]);
  }
}
template<int N>
OfxStatus compoundCalculus(OfxParamHandle parameter, bool integral, double start, double end, std::array<double, 4>& output) {
  if constexpr (N == 2) {
    return integral ? gParamHost->paramGetIntegral(parameter, start, end, &output[0], &output[1])
                    : gParamHost->paramGetDerivative(parameter, start, &output[0], &output[1]);
  } else if constexpr (N == 3) {
    return integral ? gParamHost->paramGetIntegral(parameter, start, end, &output[0], &output[1], &output[2])
                    : gParamHost->paramGetDerivative(parameter, start, &output[0], &output[1], &output[2]);
  } else {
    return integral ? gParamHost->paramGetIntegral(parameter, start, end, &output[0], &output[1], &output[2], &output[3])
                    : gParamHost->paramGetDerivative(parameter, start, &output[0], &output[1], &output[2], &output[3]);
  }
}
template<class T, int N>
bool compoundSuite(OfxParamHandle parameter, const CompoundParameter& definition, bool creating, bool rendering, double time) {
  if (mode() == "compound_constant_animatable" || mode() == "compound_frame_sample") {
    const bool sampled = mode() == "compound_frame_sample";
    unsigned int keys = 999;
    const auto countStatus = gParamHost->paramGetNumKeys(parameter, &keys);
    if (sampled ? countStatus != kOfxStatErrMissingHostFeature || keys != 999
                : countStatus != kOfxStatOK || keys != 0) { return false; }
    for (unsigned int key : {0U, 1U, std::numeric_limits<unsigned int>::max()}) {
      double keyTime = -999;
      if (gParamHost->paramGetKeyTime(parameter, key, &keyTime) !=
          (sampled ? kOfxStatErrMissingHostFeature : kOfxStatErrBadIndex) || keyTime != -999) { return false; }
    }
    for (int direction : {-2, -1, 0, 1, 2}) {
      int keyIndex = 999;
      const auto status = gParamHost->paramGetKeyIndex(parameter, time, direction, &keyIndex);
      if (sampled ? status != kOfxStatErrMissingHostFeature || keyIndex != 999
                  : status != kOfxStatFailed || keyIndex != -1) { return false; }
    }
    for (double invalid : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity()}) {
      int keyIndex = 999;
      if (gParamHost->paramGetKeyIndex(parameter, invalid, 0, &keyIndex) != kOfxStatErrValue || keyIndex != 999) { return false; }
    }
  }
  std::array<double, 4> saved{};
  if (readCompound<T, N>(parameter, rendering, time, saved) != kOfxStatOK ||
      (creating && saved != definition.defaults)) { return false; }
  for (double query : {-3.25, 0.0, 9.5}) {
    std::array<double, 4> actual{};
    if (mode() == "compound_frame_sample" && query != time) { actual = {-999, -999, -999, -999}; }
    const auto sentinel = actual;
    const auto status = readCompound<T, N>(parameter, true, query, actual);
    if (mode() == "compound_frame_sample" && query != time) {
      if (status != kOfxStatErrMissingHostFeature || actual != sentinel) { return false; }
    } else if (status != kOfxStatOK || actual != saved) { return false; }
  }
  for (double query : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity()}) {
    std::array<double, 4> actual{-999, -999, -999, -999};
    const auto sentinel = actual;
    if (readCompound<T, N>(parameter, true, query, actual) != kOfxStatErrValue || actual != sentinel) { return false; }
    if (!rendering && writeCompound<T, N>(parameter, true, query, saved) != kOfxStatErrValue) { return false; }
  }
  if constexpr (std::is_same_v<T, double>) {
    for (double boundary : {0.0, std::numeric_limits<double>::max(), -std::numeric_limits<double>::max()}) {
      std::array<double, 4> zero{};
      if (compoundCalculus<N>(parameter, true, boundary, boundary, zero) != kOfxStatOK ||
          zero != std::array<double, 4>{}) { return false; }
    }
    if (mode() == "compound_frame_sample") {
      for (bool integral : {false, true}) {
        std::array<double, 4> actual{-999, -999, -999, -999};
        const auto sentinel = actual;
        if (compoundCalculus<N>(parameter, integral, -3.25, 9.5, actual) != kOfxStatErrMissingHostFeature ||
            actual != sentinel) { return false; }
      }
    } else {
      std::array<double, 4> derivative{};
      if (compoundCalculus<N>(parameter, false, -3.25, 0.0, derivative) != kOfxStatOK ||
          derivative != std::array<double, 4>{}) { return false; }
      for (double interval : {5.0, -5.0}) {
        std::array<double, 4> actual{}, expected{};
        for (int index = 0; index < N; ++index) { expected[index] = saved[index] * interval; }
        if (compoundCalculus<N>(parameter, true, 0.0, interval, actual) != kOfxStatOK || actual != expected) { return false; }
      }
      std::array<double, 4> zero{};
      const double largest = std::numeric_limits<double>::max();
      if (compoundCalculus<N>(parameter, true, largest, largest, zero) != kOfxStatOK ||
          zero != std::array<double, 4>{}) { return false; }
      for (bool integral : {false, true}) {
        std::array<double, 4> actual{-999, -999, -999, -999};
        const auto sentinel = actual;
        if (compoundCalculus<N>(parameter, integral, std::numeric_limits<double>::quiet_NaN(), 1.0, actual) != kOfxStatErrValue ||
            actual != sentinel) { return false; }
      }
      std::array<double, 4> huge{-999, -999, -999, -999};
      const auto sentinel = huge;
      const bool representable = definition.type == std::string(kOfxParamTypeRGB);
      const auto status = compoundCalculus<N>(parameter, true, -largest, largest, huge);
      if (representable) {
        if (status != kOfxStatOK) { return false; }
        for (int index = 0; index < N; ++index) {
          if (!std::isfinite(huge[index]) || huge[index] != (saved[index] * largest) * 2.0) { return false; }
        }
      } else if (status != kOfxStatErrValue || huge != sentinel) { return false; }
    }
  }
  if (!rendering) {
    OfxPropertySetHandle props = nullptr;
    if (gParamHost->paramGetPropertySet(parameter, &props) != kOfxStatOK) { return false; }
    auto rejected = saved;
    rejected[0] = std::is_same_v<T, int> ? saved[0] + 1 : std::nextafter(saved[0], std::numeric_limits<double>::infinity());
    if constexpr (std::is_same_v<T, int>) {
      int minimum = 0;
      if (gPropHost->propGetInt(props, kOfxParamPropMin, 1, &minimum) != kOfxStatOK) { return false; }
      rejected[1] = minimum - 1.0;
    } else {
      double minimum = 0;
      if (gPropHost->propGetDouble(props, kOfxParamPropMin, 1, &minimum) != kOfxStatOK) { return false; }
      rejected[1] = minimum - 1.0;
    }
    std::array<double, 4> after{};
    if (writeCompound<T, N>(parameter, false, 0.0, rejected) != kOfxStatErrValue ||
        readCompound<T, N>(parameter, false, 0.0, after) != kOfxStatOK || after != saved) { return false; }
    if (creating && writeCompound<T, N>(parameter, false, 0.0, saved) != kOfxStatOK) { return false; }
  }
  return true;
}
bool compoundValues(const void* handle, OfxPropertySetHandle in, bool creating, bool rendering) {
  OfxParamSetHandle params = nullptr;
  double time = 0.0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK) { return false; }
  if (rendering && gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  for (const auto& definition : compounds) {
    OfxParamHandle parameter = nullptr;
    if (gParamHost->paramGetHandle(params, definition.name, &parameter, nullptr) != kOfxStatOK) { return false; }
    bool valid;
    if (definition.integer) {
      valid = definition.dimensions == 2 ? compoundSuite<int, 2>(parameter, definition, creating, rendering, time)
                                        : compoundSuite<int, 3>(parameter, definition, creating, rendering, time);
    } else if (definition.dimensions == 2) {
      valid = compoundSuite<double, 2>(parameter, definition, creating, rendering, time);
    } else if (definition.dimensions == 3) {
      valid = compoundSuite<double, 3>(parameter, definition, creating, rendering, time);
    } else {
      valid = compoundSuite<double, 4>(parameter, definition, creating, rendering, time);
    }
    if (!valid) { return false; }
  }
  return true;
}

// Author-workflow probe: every tuple component contributes independently to
// the output. The untouched first component also checks exact SDK precision.
bool compoundAuthorOutput(const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  double time = 0.0, gain = 1.0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  int tuple = 0;
  for (const auto& definition : compounds) {
    OfxParamHandle parameter = nullptr;
    std::array<double, 4> values{};
    if (gParamHost->paramGetHandle(params, definition.name, &parameter, nullptr) != kOfxStatOK) { return false; }
    OfxStatus status;
    if (definition.integer) {
      status = definition.dimensions == 2 ? readCompound<int, 2>(parameter, true, time, values)
                                          : readCompound<int, 3>(parameter, true, time, values);
    } else if (definition.dimensions == 2) {
      status = readCompound<double, 2>(parameter, true, time, values);
    } else if (definition.dimensions == 3) {
      status = readCompound<double, 3>(parameter, true, time, values);
    } else {
      status = readCompound<double, 4>(parameter, true, time, values);
    }
    if (status != kOfxStatOK || values[0] != definition.defaults[0]) { return false; }
    for (int channel = 0; channel < definition.dimensions; ++channel) {
      gain += (values[channel] - definition.defaults[channel]) * (tuple + 1) * (channel + 1) / 128.0;
    }
    ++tuple;
  }
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &clip, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  int bounds[4]{}, stride = 0;
  bool valid = std::isfinite(gain) &&
    gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
    gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
    gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK;
  if (valid) {
    const float multiplier = static_cast<float>(gain);
    for (int y = 0; y < bounds[3] - bounds[1]; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
      for (int x = 0; x < bounds[2] - bounds[0]; ++x) {
        row[x].r *= multiplier; row[x].g *= multiplier;
        row[x].b *= multiplier; row[x].a *= multiplier;
      }
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}


bool curveKeys(OfxParamHandle parameter) {
  unsigned int count = 999;
  if (gParamHost->paramGetNumKeys(parameter, &count) != kOfxStatOK || count != 2) { return false; }
  for (int index = 0; index < 2; ++index) {
    double time = -999;
    if (gParamHost->paramGetKeyTime(parameter, index, &time) != kOfxStatOK || time != index * 24.0) { return false; }
  }
  for (int index : {-1, 2}) {
    double time = -999;
    if (gParamHost->paramGetKeyTime(parameter, index, &time) != kOfxStatErrBadIndex || time != -999) { return false; }
  }
  for (double time : {-1.0, -0.0, 0.0, 6.0, 24.0, 25.0}) {
    for (int direction : {-1, 0, 1}) {
      const int expected = direction < 0 ? (time > 24 ? 1 : time > 0 ? 0 : -1)
          : direction > 0 ? (time < 0 ? 0 : time < 24 ? 1 : -1)
          : time == 0 ? 0 : time == 24 ? 1 : -1;
      int index = -999;
      const auto status = gParamHost->paramGetKeyIndex(parameter, time, direction, &index);
      if (status != (expected == -1 ? kOfxStatFailed : kOfxStatOK) || index != expected) { return false; }
    }
  }
  int index = -999;
  return gParamHost->paramGetKeyIndex(parameter, std::numeric_limits<double>::quiet_NaN(), 1, &index)
      == kOfxStatErrValue && index == -999;
}

template<class T, int N>
bool canonicalTuple(OfxParamHandle parameter, const CompoundParameter& definition) {
  if (!curveKeys(parameter)) { return false; }
  for (double frame : {-6.0, 0.0, 6.0, 18.0, 24.0, 30.0}) {
    const double t = std::max(0.0, std::min(1.0, frame / 24.0));
    const double increment = definition.integer ? (frame >= 24 ? 1 : 0) : 3*t*t - 2*t*t*t;
    std::array<double, 4> values{};
    if (readCompound<T, N>(parameter, true, frame, values) != kOfxStatOK) { return false; }
    for (int channel = 0; channel < N; ++channel) {
      const double expected = definition.defaults[channel] + (channel == 1 ? increment : 0);
      if (std::abs(values[channel] - expected) > 2e-12) { return false; }
    }
    if constexpr (std::is_same_v<T, double>) {
      std::array<double, 4> slopes{};
      if (compoundCalculus<N>(parameter, false, frame, 0, slopes) != kOfxStatOK) { return false; }
      for (int channel = 0; channel < N; ++channel) {
        const double expected = channel == 1 ? (6*t - 6*t*t)/24.0 : 0;
        if (std::abs(slopes[channel] - expected) > 2e-12) { return false; }
      }
    }
  }
  std::array<double, 4> invalid{-999,-999,-999,-999};
  if (readCompound<T, N>(parameter, true, std::numeric_limits<double>::infinity(), invalid) != kOfxStatErrValue ||
      invalid != std::array<double,4>{-999,-999,-999,-999}) { return false; }
  if constexpr (std::is_same_v<T, double>) {
    for (bool reverse : {false,true}) {
      std::array<double,4> areas{};
      if (compoundCalculus<N>(parameter, true, reverse ? 24 : 0, reverse ? 0 : 24, areas) != kOfxStatOK) { return false; }
      for (int channel = 0; channel < N; ++channel) {
        const double expected = (24*definition.defaults[channel] + (channel == 1 ? 12 : 0)) * (reverse ? -1 : 1);
        if (std::abs(areas[channel] - expected) > 2e-11) { return false; }
      }
    }
  }
  return writeCompound<T,N>(parameter, false, 0, definition.defaults) == kOfxStatErrUnsupported;
}

bool canonicalCurves(const void* handle) {
  OfxParamSetHandle params = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK) { return false; }
  OfxParamHandle scale = nullptr;
  if (gParamHost->paramGetHandle(params, "scale", &scale, nullptr) != kOfxStatOK || !curveKeys(scale)) { return false; }
  for (double frame : {-6.0, 0.0, 6.0, 18.0, 24.0, 30.0}) {
    const double t = std::max(0.0, std::min(1.0, frame/24));
    double value = -999, slope = -999;
    if (gParamHost->paramGetValueAtTime(scale, frame, &value) != kOfxStatOK ||
        std::abs(value - (1+3*t*t-2*t*t*t)) > 2e-12 ||
        gParamHost->paramGetDerivative(scale, frame, &slope) != kOfxStatOK ||
        std::abs(slope - (6*t-6*t*t)/24) > 2e-12) { return false; }
  }
  double area = -999;
  if (gParamHost->paramGetIntegral(scale, 0, 24, &area) != kOfxStatOK || std::abs(area-36) > 2e-12) { return false; }
  for (const auto& definition : compounds) {
    OfxParamHandle parameter = nullptr;
    if (gParamHost->paramGetHandle(params, definition.name, &parameter, nullptr) != kOfxStatOK) { return false; }
    const bool valid = definition.integer
        ? definition.dimensions == 2 ? canonicalTuple<int,2>(parameter, definition) : canonicalTuple<int,3>(parameter, definition)
        : definition.dimensions == 2 ? canonicalTuple<double,2>(parameter, definition)
        : definition.dimensions == 3 ? canonicalTuple<double,3>(parameter, definition) : canonicalTuple<double,4>(parameter, definition);
    if (!valid) { return false; }
  }
  return true;
}

void property(const void* handle, const char* name, int value) {
  OfxPropertySetHandle props = nullptr;
  gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props);
  gPropHost->propSetInt(props, name, 0, value);
}
// Hold two legal Source image handles simultaneously, release one, then read
// and release the other. Repeated fetch/release must not consume session pixels
// or invalidate an independent handle before the Render action completes.
bool imageLifetimes(const void* handle, OfxPropertySetHandle in, const char* clip, const OfxRectD* region = nullptr) {
  OfxImageClipHandle source = nullptr;
  if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, clip, &source, nullptr) != kOfxStatOK) {
    return false;
  }
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  OfxPropertySetHandle first = nullptr, second = nullptr;
  if (gEffectHost->clipGetImage(source, time, region, &first) != kOfxStatOK) { return false; }
  if (gEffectHost->clipGetImage(source, time, region, &second) != kOfxStatOK) {
    gEffectHost->clipReleaseImage(first);
    return false;
  }
  void* firstData = nullptr;
  void* secondData = nullptr;
  bool valid = first != second && gPropHost->propGetPointer(first, kOfxImagePropData, 0, &firstData) == kOfxStatOK &&
               gPropHost->propGetPointer(second, kOfxImagePropData, 0, &secondData) == kOfxStatOK &&
               firstData && secondData;
  OfxRGBAColourF saved{};
  if (valid) { saved = *static_cast<OfxRGBAColourF*>(firstData); }
  if (region) { valid = valid && saved.r == 1.f && saved.b == -2.f && saved.a == 1.5f; }
  valid = gEffectHost->clipReleaseImage(first) == kOfxStatOK && valid;
  if (valid) {
    const auto& pixel = *static_cast<const OfxRGBAColourF*>(secondData);
    valid = pixel.r == saved.r && pixel.g == saved.g && pixel.b == saved.b && pixel.a == saved.a;
  }
  valid = gEffectHost->clipReleaseImage(second) == kOfxStatOK && valid;
  return valid;
}
bool imageUnavailable(const void* handle, OfxPropertySetHandle in) {
  OfxImageClipHandle clip = nullptr;
  if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &clip, nullptr) != kOfxStatOK) { return false; }
  double time = 0.0;
  if (in) { gPropHost->propGetDouble(in, kOfxPropTime, 0, &time); }
  OfxPropertySetHandle image = nullptr;
  const auto status = gEffectHost->clipGetImage(clip, time, nullptr, &image);
  if (status == kOfxStatOK) {
    gEffectHost->clipReleaseImage(image);
    return false;
  }
  return status == kOfxStatFailed;
}
// A legal UserEdited image loan remains alive while Output's RoD query reenters
// the plugin. The metadata action itself must not inherit permission to fetch.
bool nestedImageAction(const void* handle, OfxPropertySetHandle in) {
  OfxImageClipHandle source = nullptr, output = nullptr;
  OfxPropertySetHandle image = nullptr;
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &output, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(source, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* before = nullptr;
  void* after = nullptr;
  OfxRectD rod{};
  const bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &before) == kOfxStatOK && before &&
      gEffectHost->clipGetRegionOfDefinition(output, time, &rod) == kOfxStatOK &&
      gPropHost->propGetPointer(image, kOfxImagePropData, 0, &after) == kOfxStatOK && before == after &&
      imageLifetimes(handle, in, "Source");
  bool workerValid = false;
  std::thread worker([&] { workerValid = imageLifetimes(handle, in, "Source"); });
  worker.join();
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid && workerValid;
}
bool strChoiceDependencyMode(const std::string& selected) {
  return selected == "strchoice_changed_domain" || selected == "strchoice_automated_dependency";
}

bool applyDiscreteGain(const void* handle, OfxPropertySetHandle in, const char* name = "count", bool choice = false) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle count = nullptr;
  OfxPropertySetHandle properties = nullptr;
  double time = 0.0;
  int value = 0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, name, &count, &properties) != kOfxStatOK ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  if (mode().find("strchoice") == 0 && choice) {
    char* key = nullptr;
    if (gParamHost->paramGetValueAtTime(count, time, &key) != kOfxStatOK || !key) { return false; }
    const std::string selected(key);
    if (selected == "vendor.red") { value = 0; }
    else if (selected == "vendor.green") { value = 1; }
    else if (selected == "vendor.blue" || selected == "vendor.\xCE\xB2") { value = 2; }
    else if (selected == "vendor.runtime") { value = 3; }
    else { return false; }
    if (mode() == "strchoice_automated_dependency") {
      OfxParamHandle driver = nullptr;
      int enabled = 0;
      if (gParamHost->paramGetHandle(params, "swapMode", &driver, nullptr) != kOfxStatOK ||
          gParamHost->paramGetValueAtTime(driver, time, &enabled) != kOfxStatOK ||
          selected != (enabled ? "vendor.runtime" : "vendor.green")) { return false; }
    }
    if (mode() == "strchoice_hold") {
      char* firstOption = nullptr;
      char* firstCaption = nullptr;
      int firstRank = -1;
      if (gPropHost->propGetString(properties, kOfxParamPropChoiceEnum, 0, &firstOption) != kOfxStatOK ||
          !firstOption || std::strcmp(firstOption, "vendor.\xCE\xB2") != 0 ||
          gPropHost->propGetString(properties, kOfxParamPropChoiceOption, 0, &firstCaption) != kOfxStatOK ||
          !firstCaption || std::strcmp(firstCaption, "Live beta") != 0 ||
          gPropHost->propGetInt(properties, kOfxParamPropChoiceOrder, 0, &firstRank) != kOfxStatOK ||
          firstRank != 0) { return false; }
      unsigned keyCount = 0;
      double first = -1.0, last = -1.0;
      int index = -1;
      if (gParamHost->paramGetNumKeys(count, &keyCount) != kOfxStatOK || keyCount != 2 ||
          gParamHost->paramGetKeyTime(count, 0, &first) != kOfxStatOK || first != 0.0 ||
          gParamHost->paramGetKeyTime(count, 1, &last) != kOfxStatOK || last != 24.0 ||
          gParamHost->paramGetKeyIndex(count, last, 0, &index) != kOfxStatOK || index != 1 ||
          gParamHost->paramGetValueAtTime(count, last, &key) != kOfxStatOK || !key ||
          std::strcmp(key, "vendor.\xCE\xB2") != 0) { return false; }
      bool otherThreadRead = false;
      std::thread other([&] {
        char* otherKey = nullptr;
        otherThreadRead = gParamHost->paramGetValueAtTime(count, first, &otherKey) == kOfxStatOK &&
            otherKey && std::strcmp(otherKey, "vendor.green") == 0;
      });
      other.join();
      if (!otherThreadRead || std::strcmp(key, "vendor.\xCE\xB2") != 0) { return false; }
    }
  } else if (gParamHost->paramGetValueAtTime(count, time, &value) != kOfxStatOK) { return false; }
  // Render reads use the requested time; getValue/setValue belong to change
  // or interact actions, not Render (OfxParameterSuiteV1 contract).
  if (choice) { ++value; }
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &clip, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  int bounds[4]{}, stride = 0;
  bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
      gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK;
  if (valid) {
    const auto selected = mode();
    const bool inspector = selected == "strchoice_inspector_domain" ||
        selected == "strchoice_automated_dependency" || selected == "choice_instance_inspector_domain";
    for (int y = 0; y < bounds[3] - bounds[1]; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
      for (int x = 0; x < bounds[2] - bounds[0]; ++x) {
        if (inspector) {
          row[x] = {value * 0.125f, 0.25f, 0.5f, 1.0f};
        } else {
          row[x].r *= value; row[x].g *= value; row[x].b *= value; row[x].a *= value;
        }
      }
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}
// Preserve UTF-8 bytes and SDK-owned pointer lifetimes through the actual suite.
bool stringValues(const void* handle, OfxPropertySetHandle in, bool render) {
  OfxParamSetHandle params = nullptr;
  double time = 0.0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  const char* names[] = {"single", "multi", "existingFile", "newFile",
    "existingDirectory", "newDirectory", "status", "rich"};
  size_t bytes = 0;
  const int count = mode() == "strings_text" ? 2 : mode() == "strings_paths" ? 6 : 8;
  for (int index = 0; index < count; ++index) {
    OfxParamHandle parameter = nullptr;
    char* value = nullptr;
    if (gParamHost->paramGetHandle(params, names[index], &parameter, nullptr) != kOfxStatOK ||
        gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatOK || !value) { return false; }
    const std::string saved(value);
    bytes += saved.size();
    for (double query : {time - 3.25, time + 9.5}) {
      if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatOK || !value || saved != value) { return false; }
    }
    char sentinel[] = "unchanged";
    for (double query : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity()}) {
      value = sentinel;
      if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatErrValue || value != sentinel) { return false; }
      if (!render && gParamHost->paramSetValueAtTime(parameter, query, saved.c_str()) != kOfxStatErrValue) { return false; }
    }
    if (!render) {
      const std::string oversized(64 * 1024 + 1, 'x');
      if (gParamHost->paramSetValue(parameter, static_cast<const char*>(nullptr)) != kOfxStatErrValue ||
          gParamHost->paramSetValue(parameter, oversized.c_str()) != kOfxStatErrValue ||
          gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value || saved != value) { return false; }
    }
  }
  if (!render) { return true; }
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &clip, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  int bounds[4]{}, stride = 0;
  bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
    gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
    gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK;
  const float gain = 1.0f + static_cast<float>(bytes % 11) / 10.0f;
  if (valid) {
    for (int y = 0; y < bounds[3] - bounds[1]; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
      for (int x = 0; x < bounds[2] - bounds[0]; ++x) {
        row[x].r *= gain; row[x].g *= gain; row[x].b *= gain; row[x].a *= gain;
      }
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}

// Exercise the actual varargs suite, including interval overflow whose product
// is still representable. Outputs must survive every rejected request.
bool staticCalculus(const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr;
  double current = 0.0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "calculus", &parameter, nullptr) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(parameter, 0.0, &current) != kOfxStatOK) { return false; }
  const double limit = std::numeric_limits<double>::max();
  for (double time : {-limit, -3.25, 0.0, 9.5, limit}) {
    double result = -999.0;
    if (gParamHost->paramGetDerivative(parameter, time, &result) != kOfxStatOK || result != 0.0) { return false; }
  }
  for (const auto& interval : {std::pair<double, double>{-1.0, 1.0}, {1.0, -1.0}, {9.5, 9.5}, {-limit, limit}, {limit, -limit}}) {
    double expected = 0.0;
    if (interval.first != interval.second) {
      expected = current * (interval.second == limit || interval.first == limit ? limit : 1.0);
      expected *= interval.second > interval.first ? 2.0 : -2.0;
    }
    double result = -999.0;
    const auto status = gParamHost->paramGetIntegral(parameter, interval.first, interval.second, &result);
    if (std::isfinite(expected)) {
      if (status != kOfxStatOK || result != expected) { return false; }
    } else if (status != kOfxStatErrValue || result != -999.0) { return false; }
  }
  for (double invalid : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity(), -std::numeric_limits<double>::infinity()}) {
    double result = -999.0;
    if (gParamHost->paramGetDerivative(parameter, invalid, &result) != kOfxStatErrValue || result != -999.0 ||
        gParamHost->paramGetIntegral(parameter, invalid, 0.0, &result) != kOfxStatErrValue || result != -999.0 ||
        gParamHost->paramGetIntegral(parameter, 0.0, invalid, &result) != kOfxStatErrValue || result != -999.0) { return false; }
  }
  OfxPropertySetHandle properties = nullptr;
  double time = 0.0, value = -999.0;
  int animating = -1;
  if (gParamHost->paramGetHandle(params, "scaleR", &parameter, &properties) != kOfxStatOK ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatOK ||
      gPropHost->propGetInt(properties, kOfxParamPropIsAnimating, 0, &animating) != kOfxStatOK ||
      (animating != 0 && animating != 1)) { return false; }
  // Direct requests explicitly supply CurrentFrame; the canonical Graph
  // supplies Constant. Verify the reported state against both time queries
  // and calculus, rather than accepting either status for one source.
  double offTime = -999.0, derivative = -999.0, integral = -999.0;
  const double otherTime = time == 0.0 ? 1.0 : 0.0;
  if (animating == 0) {
    return gParamHost->paramGetValueAtTime(parameter, otherTime, &offTime) == kOfxStatOK && offTime == value &&
        gParamHost->paramGetDerivative(parameter, 0.0, &derivative) == kOfxStatOK && derivative == 0.0 &&
        gParamHost->paramGetIntegral(parameter, 0.0, 1.0, &integral) == kOfxStatOK && integral == value;
  }
  return gParamHost->paramGetValueAtTime(parameter, otherTime, &offTime) == kOfxStatErrMissingHostFeature && offTime == -999.0 &&
      gParamHost->paramGetDerivative(parameter, 0.0, &derivative) == kOfxStatErrMissingHostFeature && derivative == -999.0 &&
      gParamHost->paramGetIntegral(parameter, 0.0, 1.0, &integral) == kOfxStatErrMissingHostFeature && integral == -999.0;
}
// These controls are declared non-animatable in the owned Choice fixtures.
// Other finite times must see the same immutable authored snapshot.
bool staticQueries(const void* handle, OfxPropertySetHandle in, bool stringChoice) {
  OfxParamSetHandle params = nullptr;
  double time = 0.0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  for (const char* name : { "scale", "scaleComponents", "staticCount", "mode" }) {
    OfxParamHandle parameter = nullptr;
    if (gParamHost->paramGetHandle(params, name, &parameter, nullptr) != kOfxStatOK) { return false; }
    if (std::string(name) == "scale") {
      double current = 0.0;
      if (gParamHost->paramGetValueAtTime(parameter, time, &current) != kOfxStatOK) { return false; }
      for (double query : {time - 3.25, time + 9.5}) {
        double value = -999.0;
        if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatOK || value != current) { return false; }
      }
      for (double query : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity()}) {
        double value = -999.0;
        if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatErrValue || value != -999.0) { return false; }
      }
    } else if (std::string(name) == "mode" && stringChoice) {
      char* value = nullptr;
      if (gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatOK || !value) { return false; }
      const std::string current(value);
      for (double query : {time - 3.25, time + 9.5}) {
        if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatOK || !value || current != value) { return false; }
      }
      for (double query : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity()}) {
        value = nullptr;
        if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatErrValue || value) { return false; }
      }
    } else {
      int current = 0;
      if (gParamHost->paramGetValueAtTime(parameter, time, &current) != kOfxStatOK) { return false; }
      for (double query : {time - 3.25, time + 9.5}) {
        int value = -999;
        if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatOK || value != current) { return false; }
      }
      for (double query : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity()}) {
        int value = -999;
        if (gParamHost->paramGetValueAtTime(parameter, query, &value) != kOfxStatErrValue || value != -999) { return false; }
      }
    }
  }
  return true;
}

// A deterministic sequence replaces the source while the published current
// value remains exactly 1. SDK notifications and queries must see one snapshot.
bool isCurveLifecycleMode(const std::string& selected) {
  return selected == "curve_lifecycle" || selected == "curve_animation_state";
}

// A host-derived identity source has no artificial author keys. Read it through
// the actual varargs suite throughout creation, changes, Render and destruction.
bool identityTimeQueries(const std::string& operation, const void* handle) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr;
  OfxPropertySetHandle properties = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &parameter, &properties) != kOfxStatOK) { return false; }
  const double frames[] = {0.0, 2.5, -1.25, 2.5, 0.0};
  const auto found = actions.find(handle);
  if (operation != kOfxActionCreateInstance && found == actions.end()) { return false; }
  const size_t phase = operation == kOfxActionCreateInstance ? 0 :
      std::min<size_t>(found->second.renders, std::size(frames) - 1);
  double current = -999.0;
  int animating = -1;
  if (gParamHost->paramGetValue(parameter, &current) != kOfxStatOK || current != frames[phase] ||
      gPropHost->propGetInt(properties, kOfxParamPropIsAnimating, 0, &animating) != kOfxStatOK || animating != 1) { return false; }
  for (double time : {-std::numeric_limits<double>::max(), -3.25, 0.0, 6.5, std::numeric_limits<double>::max()}) {
    double value = -999.0, slope = -999.0;
    if (gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatOK || value != time ||
        gParamHost->paramGetDerivative(parameter, time, &slope) != kOfxStatOK || slope != 1.0) { return false; }
  }
  for (const auto& interval : {std::array<double, 3>{0, 2, 2}, {2, 0, -2}, {-3, -1, -4}, {-2, 2, 0}}) {
    double value = -999.0;
    if (gParamHost->paramGetIntegral(parameter, interval[0], interval[1], &value) != kOfxStatOK || value != interval[2]) { return false; }
  }
  unsigned count = 999;
  double keyTime = -999.0;
  if (gParamHost->paramGetNumKeys(parameter, &count) != kOfxStatOK || count != 0 ||
      gParamHost->paramGetKeyTime(parameter, 0, &keyTime) != kOfxStatErrBadIndex || keyTime != -999.0) { return false; }
  for (int direction : {-1, 0, 1}) {
    int index = -999;
    if (gParamHost->paramGetKeyIndex(parameter, 0.0, direction, &index) != kOfxStatFailed || index != -1) { return false; }
  }
  for (double time : {std::numeric_limits<double>::quiet_NaN(), std::numeric_limits<double>::infinity()}) {
    double value = -999.0;
    if (gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatErrValue || value != -999.0 ||
        gParamHost->paramGetDerivative(parameter, time, &value) != kOfxStatErrValue || value != -999.0) { return false; }
  }
  // Test read-only assignment at the actual current frame. Off-frame writes
  // have a separate unsupported-time contract, independent of source ownership.
  return gParamHost->paramSetValue(parameter, current) == kOfxStatErrUnsupported &&
      gParamHost->paramSetValueAtTime(parameter, frames[phase], current) == kOfxStatErrUnsupported;
}
void describeActionReceipt(const char* action, const char* point,
                           unsigned attempted, unsigned accepted, int status) noexcept;

bool curveSourceLifecycle(const std::string& operation, const void* handle, OfxPropertySetHandle in) {
  const bool creating = operation == kOfxActionCreateInstance;
  auto found = actions.find(handle);
  if (!creating && found == actions.end()) { return false; }
  const int phase = creating ? 0 : std::min(found->second.renders, 8);
  if (operation == kOfxActionInstanceChanged) {
    char* name = nullptr;
    if (gPropHost->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name) { return false; }
    if (std::string(name) == "scale") { ++found->second.scaleChanges; }
  }
  if (operation == kOfxImageEffectActionRender) {
    const int expectedChanges = phase < 2 ? 0 : phase < 4 ? 1 : phase < 6 ? 2 : phase < 8 ? 3 : 4;
    if (found->second.scaleChanges != expectedChanges) { return false; }
  }
  OfxParamSetHandle params = nullptr;
  OfxParamHandle scale = nullptr;
  double current = -999;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &scale, nullptr) != kOfxStatOK ||
      gParamHost->paramGetValue(scale, &current) != kOfxStatOK || current != 1.0) { return false; }
  const bool sampled = phase == 6 || phase == 7;
  const bool constant = phase == 4 || phase == 5;
  if (mode() == "curve_animation_state") {
    OfxPropertySetHandle properties = nullptr;
    int animating = -1;
    if (gParamHost->paramGetPropertySet(scale, &properties) != kOfxStatOK || !properties) { return false; }
    const auto status = gPropHost->propGetInt(properties, kOfxParamPropIsAnimating, 0, &animating);
    const unsigned expected = constant ? 0 : 1;
    if (status != kOfxStatOK || animating != static_cast<int>(expected)) {
      // Only a mismatch adds a row: keep the ordinary lifecycle action receipt
      // bounded while identifying a real property error rather than a timeout.
      describeActionReceipt(operation.c_str(), "is-animating", expected,
                            static_cast<unsigned>(animating), status);
      return false;
    }
  }
  const double endpoint = phase == 2 || phase == 3 ? 3.0 : constant || sampled ? 1.0 : 2.0;
  double value = -999;
  unsigned int count = 999;
  double derivative = -999;
  const OfxStatus expected = sampled ? kOfxStatErrMissingHostFeature : kOfxStatOK;
  if (gParamHost->paramGetValueAtTime(scale, 24.0, &value) != expected ||
      value != (sampled ? -999.0 : endpoint) ||
      gParamHost->paramGetNumKeys(scale, &count) != expected ||
      count != (sampled ? 999U : constant ? 0U : 2U) ||
      gParamHost->paramGetDerivative(scale, 6.0, &derivative) != expected ||
      (sampled ? derivative != -999.0 : std::abs(derivative - (endpoint - 1.0)/24.0) > 1e-14)) { return false; }
  return true;
}
// Scalar Angle test values stay in degrees, including negative/multiple turns.
// angleSource is only an expected-source oracle, not temporal query authority.
// 0: Constant; 1..4: direct lifecycle; 5: canonical Graph Curve 350 -> 370.
bool angleMode(const std::string& selected) {
  return selected == "angle" || selected == "angle_time";
}
bool defineAngle(const void* handle, const std::string& selected) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr;
  OfxPropertySetHandle props = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &parameter, &props) != kOfxStatOK) { return false; }
  // Time is supported on scalar Double. Exercise its mandatory rejection
  // on a tuple without changing the supported scalar Angle control.
  const bool compound = selected == "angle_time";
  if (compound &&
      gParamHost->paramDefine(params, kOfxParamTypeDouble2D, "anglePair", &props) != kOfxStatOK) { return false; }
  if (gPropHost->propSetString(props, kOfxParamPropDoubleType, 0,
        selected == "angle_time" ? kOfxParamDoubleTypeTime : kOfxParamDoubleTypeAngle) != kOfxStatOK ||
      gPropHost->propSetString(props, kOfxPropLabel, 0, "Angle") != kOfxStatOK ||
      gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 1) != kOfxStatOK) { return false; }
  for (int channel = 0; channel < (compound ? 2 : 1); ++channel) {
    if (gPropHost->propSetDouble(props, kOfxParamPropDefault, channel, 350.0) != kOfxStatOK ||
        gPropHost->propSetDouble(props, kOfxParamPropMin, channel, -1440.0) != kOfxStatOK ||
        gPropHost->propSetDouble(props, kOfxParamPropMax, channel, 1440.0) != kOfxStatOK ||
        gPropHost->propSetDouble(props, kOfxParamPropDisplayMin, channel, -720.0) != kOfxStatOK ||
        gPropHost->propSetDouble(props, kOfxParamPropDisplayMax, channel, 720.0) != kOfxStatOK) { return false; }
  }
  if (selected != "angle") { return true; }
  return gParamHost->paramDefine(params, kOfxParamTypeInteger, "angleSource", &props) == kOfxStatOK &&
      gPropHost->propSetString(props, kOfxPropLabel, 0, "Angle source oracle") == kOfxStatOK &&
      gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 0) == kOfxStatOK &&
      gPropHost->propSetInt(props, kOfxParamPropMin, 0, 0) == kOfxStatOK &&
      gPropHost->propSetInt(props, kOfxParamPropMax, 0, 5) == kOfxStatOK &&
      gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 0) == kOfxStatOK;
}
bool angleSource(const void* handle, int& source) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr;
  return gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) == kOfxStatOK &&
      gParamHost->paramGetHandle(params, "angleSource", &parameter, nullptr) == kOfxStatOK &&
      gParamHost->paramGetValueAtTime(parameter, 0.0, &source) == kOfxStatOK && source >= 0 && source <= 5;
}
bool angleQueries(const std::string& operation, const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle angle = nullptr;
  OfxPropertySetHandle props = nullptr;
  int source = -1;
  if (!angleSource(handle, source) || gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &angle, &props) != kOfxStatOK) { return false; }
  auto found = actions.find(handle);
  if (operation == kOfxActionInstanceChanged) {
    char* name = nullptr;
    if (found == actions.end() || gPropHost->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name) { return false; }
    if (std::strcmp(name, "scale") == 0) { ++found->second.scaleChanges; }
    return true; // Query only the fully published source after EndInstanceChanged.
  }
  double now = 0.0, current = -999;
  if (operation == kOfxImageEffectActionRender && gPropHost->propGetDouble(in, kOfxPropTime, 0, &now) != kOfxStatOK) { return false; }
  const bool curve = source == 2 || source == 3 || source == 5, sampled = source == 1;
  int animating = -1;
  if (gPropHost->propGetInt(props, kOfxParamPropIsAnimating, 0, &animating) != kOfxStatOK ||
      animating != (curve || sampled ? 1 : 0) || gParamHost->paramGetValueAtTime(angle, now, &current) != kOfxStatOK) { return false; }
  if (operation == kOfxImageEffectActionRender && source >= 1 && source <= 4 && found != actions.end() && found->second.renders < 9) {
    const int phase = found->second.renders;
    const int expected = phase < 2 ? 0 : phase < 4 ? 1 : phase < 6 ? 2 : phase < 8 ? 3 : 4;
    if (found->second.scaleChanges != expected) { return false; }
  }
  for (double frame : {-12.0, 0.0, 6.0, 12.0, 24.0, 36.0}) {
    double value = -999;
    const bool unavailable = sampled && frame != now;
    const double expected = curve ? 350.0 + (source == 3 ? 40.0 : 20.0) * std::clamp(frame / 24.0, 0.0, 1.0) : current;
    if (gParamHost->paramGetValueAtTime(angle, frame, &value) != (unavailable ? kOfxStatErrMissingHostFeature : kOfxStatOK) ||
        (unavailable ? value != -999 : !std::isfinite(value) || std::abs(value - expected) > 1e-10)) { return false; }
  }
  unsigned count = 999;
  if (gParamHost->paramGetNumKeys(angle, &count) != (sampled ? kOfxStatErrMissingHostFeature : kOfxStatOK) ||
      count != (sampled ? 999U : curve ? 2U : 0U) || (curve && !curveKeys(angle))) { return false; }
  double value = -999, slope = -999, area = -999, reverse = -999;
  if (gParamHost->paramGetValueAtTime(angle, std::numeric_limits<double>::quiet_NaN(), &value) != kOfxStatErrValue || value != -999) { return false; }
  const auto status = sampled ? kOfxStatErrMissingHostFeature : kOfxStatOK;
  if (gParamHost->paramGetDerivative(angle, 6.0, &slope) != status ||
      gParamHost->paramGetIntegral(angle, 0.0, 24.0, &area) != status ||
      gParamHost->paramGetIntegral(angle, 24.0, 0.0, &reverse) != status) { return false; }
  if (sampled) {
    if (slope != -999 || area != -999 || reverse != -999) { return false; }
  } else {
    const double expectedSlope = curve ? (source == 3 ? 40.0 : 20.0) / 24.0 : 0.0;
    const double expectedArea = curve ? (source == 3 ? 8880.0 : 8640.0) : 24.0 * current;
    if (!std::isfinite(slope) || !std::isfinite(area) || !std::isfinite(reverse) ||
        std::abs(slope - expectedSlope) > 1e-12 || std::abs(area - expectedArea) > 1e-9 || std::abs(reverse + expectedArea) > 1e-9) { return false; }
  }
  if (operation != kOfxImageEffectActionRender) { return true; }
  double after = -999;
  return gParamHost->paramSetValue(angle, 17.0) == kOfxStatErrUnsupported &&
      gParamHost->paramSetValueAtTime(angle, now, 17.0) == kOfxStatErrUnsupported &&
      gParamHost->paramGetValueAtTime(angle, now, &after) == kOfxStatOK && after == current;
}
OfxStatus angleOutput(const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle angle = nullptr;
  double time = 0.0, degrees = 0.0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &angle, nullptr) != kOfxStatOK ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(angle, time, &degrees) != kOfxStatOK) { return kOfxStatFailed; }
  OfxPropertySetHandle images[2]{};
  void* data[2]{};
  int bounds[2][4]{}, stride[2]{};
  bool valid = true;
  const char* names[] = {"Source", "Output"};
  for (int index = 0; index < 2; ++index) {
    OfxImageClipHandle clip = nullptr;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, names[index], &clip, nullptr) != kOfxStatOK ||
        gEffectHost->clipGetImage(clip, time, nullptr, &images[index]) != kOfxStatOK ||
        gPropHost->propGetPointer(images[index], kOfxImagePropData, 0, &data[index]) != kOfxStatOK || !data[index] ||
        gPropHost->propGetIntN(images[index], kOfxImagePropBounds, 4, bounds[index]) != kOfxStatOK ||
        gPropHost->propGetInt(images[index], kOfxImagePropRowBytes, 0, &stride[index]) != kOfxStatOK) { valid = false; break; }
  }
  if (valid && !std::equal(bounds[0], bounds[0] + 4, bounds[1])) { valid = false; }
  if (valid) {
    const float gain = static_cast<float>(degrees / 360.0);
    for (int y = 0; y < bounds[0][3] - bounds[0][1]; ++y) {
      const auto* source = reinterpret_cast<const OfxRGBAColourF*>(static_cast<const char*>(data[0]) + y * stride[0]);
      auto* output = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data[1]) + y * stride[1]);
      for (int x = 0; x < bounds[0][2] - bounds[0][0]; ++x) {
        output[x] = {source[x].r * gain, source[x].g * gain, source[x].b * gain, source[x].a};
      }
    }
  }
  for (auto image : images) {
    if (image && gEffectHost->clipReleaseImage(image) != kOfxStatOK) { valid = false; }
  }
  return valid ? kOfxStatOK : kOfxStatFailed;
}

// Discrete Hold animation is independent of free-form text.
bool discreteAnimationCapabilities() {
  for (const char* name : {kOfxParamHostPropSupportsBooleanAnimation,
       kOfxParamHostPropSupportsChoiceAnimation, kOfxParamHostPropSupportsStrChoiceAnimation,
       kOfxParamHostPropSupportsStringAnimation, kOfxParamHostPropSupportsCustomAnimation}) {
    int value = -1;
    const int expected = std::strcmp(name, kOfxParamHostPropSupportsBooleanAnimation) == 0 ||
        std::strcmp(name, kOfxParamHostPropSupportsChoiceAnimation) == 0 ||
        std::strcmp(name, kOfxParamHostPropSupportsStrChoiceAnimation) == 0 ? 1 : 0;
    if (gPropHost->propGetInt(gHost->host, name, 0, &value) != kOfxStatOK || value != expected) { return false; }
  }
  return true;
}
bool defineBooleanHold(const void* handle) {
  OfxParamSetHandle params = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK) { return false; }
  for (const char* name : {"enabled", "fixed"}) {
    OfxPropertySetHandle props = nullptr;
    if (gParamHost->paramDefine(params, kOfxParamTypeBoolean, name, &props) != kOfxStatOK ||
        gPropHost->propSetString(props, kOfxPropLabel, 0, name) != kOfxStatOK ||
        gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 0) != kOfxStatOK ||
        gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, std::strcmp(name, "enabled") == 0) != kOfxStatOK) { return false; }
  }
  return true;
}
bool booleanHoldQueries(const std::string& operation, const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle enabled = nullptr, fixed = nullptr;
  OfxPropertySetHandle props = nullptr;
  int lifecycle = -1;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "enabled", &enabled, &props) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "fixed", &fixed, nullptr) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(fixed, 0.0, &lifecycle) != kOfxStatOK) { return false; }
  const bool creating = operation == kOfxActionCreateInstance;
  auto found = actions.find(handle);
  if (!creating && found == actions.end()) { return false; }
  const int phase = creating ? 0 : std::min(found->second.renders, 8);
  if (operation == kOfxActionInstanceChanged) {
    char* name = nullptr;
    if (gPropHost->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name) { return false; }
    if (std::strcmp(name, "enabled") == 0) { ++found->second.scaleChanges; }
  }
  if (lifecycle && operation == kOfxImageEffectActionRender) {
    const int expectedChanges = phase < 2 ? 0 : phase < 4 ? 1 : phase < 6 ? 2 : phase < 8 ? 3 : 4;
    if (found->second.scaleChanges != expectedChanges) { return false; }
  }
  const bool constant = lifecycle && (phase == 4 || phase == 5);
  const bool sampled = lifecycle && (phase == 6 || phase == 7);
  const bool endpoint = !lifecycle || phase < 2 || phase == 8;
  int animating = -1;
  if (gPropHost->propGetInt(props, kOfxParamPropIsAnimating, 0, &animating) != kOfxStatOK ||
      animating != (constant ? 0 : 1)) { return false; }
  for (double frame : {-6.0, -0.0, 0.0, 23.0, 24.0, 30.0}) {
    int value = -999;
    const bool unavailable = sampled && frame != 0.0;
    if (gParamHost->paramGetValueAtTime(enabled, frame, &value) !=
          (unavailable ? kOfxStatErrMissingHostFeature : kOfxStatOK) ||
        value != (unavailable ? -999 : endpoint && frame >= 24.0 ? 1 : 0)) { return false; }
  }
  unsigned int count = 999;
  if (gParamHost->paramGetNumKeys(enabled, &count) !=
        (sampled ? kOfxStatErrMissingHostFeature : kOfxStatOK) ||
      count != (sampled ? 999U : constant ? 0U : 2U) ||
      (!constant && !sampled && !curveKeys(enabled))) { return false; }
  int value = -999;
  if (gParamHost->paramGetValueAtTime(enabled, std::numeric_limits<double>::quiet_NaN(), &value)
        != kOfxStatErrValue || value != -999) { return false; }
  // There is no Boolean derivative/integral contract. Failure must preserve output.
  double calculus = -999;
  if (gParamHost->paramGetDerivative(enabled, 6.0, &calculus) != kOfxStatErrUnsupported || calculus != -999 ||
      gParamHost->paramGetIntegral(enabled, 0.0, 24.0, &calculus) != kOfxStatErrUnsupported || calculus != -999) { return false; }
  if (operation != kOfxImageEffectActionRender) { return true; }
  double current = 0.0;
  return gPropHost->propGetDouble(in, kOfxPropTime, 0, &current) == kOfxStatOK &&
      gParamHost->paramSetValue(enabled, 1) == kOfxStatErrUnsupported &&
      gParamHost->paramSetValueAtTime(enabled, current, 1) == kOfxStatErrUnsupported;
}
bool choiceHoldMode(const std::string& selected) {
  return selected == "choice_hold" || selected == "choice_hold_create_domain_drift" ||
      selected == "choice_hold_render_domain_drift";
}
// Static options: labels/ranks never replace the original numeric identity.
bool defineChoiceHold(const void* handle) {
  OfxParamSetHandle params = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK) { return false; }
  const char* labels[] = {"Same", "Same", "Third"};
  const int ranks[] = {2147483647, -2147483647 - 1, 0};
  for (const char* name : {"mode", "fixed"}) {
    OfxPropertySetHandle props = nullptr;
    const bool animated = std::strcmp(name, "mode") == 0;
    if (gParamHost->paramDefine(params, kOfxParamTypeChoice, name, &props) != kOfxStatOK ||
        gPropHost->propSetString(props, kOfxPropLabel, 0, name) != kOfxStatOK ||
        gPropHost->propSetInt(props, kOfxParamPropDefault, 0, animated ? 1 : 0) != kOfxStatOK ||
        gPropHost->propSetStringN(props, kOfxParamPropChoiceOption, 3, labels) != kOfxStatOK ||
        gPropHost->propSetIntN(props, kOfxParamPropChoiceOrder, 3, ranks) != kOfxStatOK ||
        gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, animated) != kOfxStatOK) { return false; }
  }
  return true;
}
bool changeChoicePresentation(const void* handle, bool stringChoice = false) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr;
  OfxPropertySetHandle props = nullptr;
  const char* labels[] = {stringChoice ? "Live beta" : "Third", "Same", "Same"};
  const char* keys[] = {"vendor.\xCE\xB2", "vendor.red", "vendor.green"};
  const int ranks[] = {0, 2147483647, -2147483647 - 1};
  return gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) == kOfxStatOK &&
      gParamHost->paramGetHandle(params, "mode", &parameter, &props) == kOfxStatOK &&
      gPropHost->propSetStringN(props, kOfxParamPropChoiceOption, 3, labels) == kOfxStatOK &&
      gPropHost->propSetIntN(props, kOfxParamPropChoiceOrder, 3, ranks) == kOfxStatOK &&
      (!stringChoice || gPropHost->propSetStringN(props, kOfxParamPropChoiceEnum, 3, keys) == kOfxStatOK);
}
bool changeAndRestoreChoiceDomain(const void* handle) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr;
  OfxPropertySetHandle props = nullptr;
  const char* labels[] = {"Same", "Same", "Third"};
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "mode", &parameter, &props) != kOfxStatOK) { return false; }
  // Do not query the value during the transient domain change. Even a plugin
  // ignoring every getter error must not publish pixels from this invocation.
  return gPropHost->propSetStringN(props, kOfxParamPropChoiceOption, 2, labels) == kOfxStatOK &&
      gPropHost->propSetStringN(props, kOfxParamPropChoiceOption, 3, labels) == kOfxStatOK;
}
bool defineOrdinalInspectorDriver(const void* handle) {
  OfxParamSetHandle params = nullptr;
  OfxPropertySetHandle props = nullptr;
  return gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) == kOfxStatOK &&
      gParamHost->paramDefine(params, kOfxParamTypeBoolean, "expandOrdinal", &props) == kOfxStatOK &&
      gPropHost->propSetString(props, kOfxPropLabel, 0, "Expand ordinal menu") == kOfxStatOK &&
      gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 1) == kOfxStatOK &&
      gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 0) == kOfxStatOK;
}
bool updateOrdinalMenu(const void* handle, const char* driverName) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle driver = nullptr, choice = nullptr;
  OfxPropertySetHandle menu = nullptr;
  int expanded = 0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, driverName, &driver, nullptr) != kOfxStatOK ||
      gParamHost->paramGetValue(driver, &expanded) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "mode", &choice, &menu) != kOfxStatOK) { return false; }
  const char* labels[] = {"First ordinal", "Initial ordinal", "Third", "Runtime ordinal"};
  const int ranks[] = {30, 10, 20, 0};
  const int count = expanded ? 4 : 3;
  return gPropHost->propSetStringN(menu, kOfxParamPropChoiceOption, count, labels) == kOfxStatOK &&
      gPropHost->propSetIntN(menu, kOfxParamPropChoiceOrder, count, ranks) == kOfxStatOK;
}
bool choiceHoldQueries(const std::string& operation, const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr, fixed = nullptr;
  OfxPropertySetHandle props = nullptr;
  int lifecycle = -1;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "mode", &parameter, &props) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "fixed", &fixed, nullptr) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(fixed, 0.0, &lifecycle) != kOfxStatOK) { return false; }
  const bool creating = operation == kOfxActionCreateInstance;
  auto found = actions.find(handle);
  if (!creating && found == actions.end()) { return false; }
  const int phase = creating ? 0 : std::min(found->second.renders, 8);
  if (operation == kOfxActionInstanceChanged) {
    char* name = nullptr;
    if (gPropHost->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name) { return false; }
    if (std::strcmp(name, "mode") == 0) { ++found->second.scaleChanges; }
  }
  if (lifecycle && operation == kOfxImageEffectActionRender) {
    const int expectedChanges = phase < 2 ? 0 : phase < 4 ? 1 : phase < 6 ? 2 : phase < 8 ? 3 : 4;
    if (found->second.scaleChanges != expectedChanges) { return false; }
  }
  const bool constant = lifecycle && (phase == 4 || phase == 5);
  const bool sampled = (lifecycle && (phase == 6 || phase == 7)) || mode() == "choice_hold_render_domain_drift";
  const int endpoint = !lifecycle || phase < 2 || phase == 8 ? 2 : 0;
  int animating = -1;
  if (gPropHost->propGetInt(props, kOfxParamPropIsAnimating, 0, &animating) != kOfxStatOK ||
      animating != (constant ? 0 : 1)) { return false; }
  for (double frame : {-6.0, -0.0, 0.0, 23.0, 24.0, 30.0}) {
    int value = -999;
    const bool unavailable = sampled && frame != 0.0;
    const int expected = constant || sampled || frame < 24.0 ? 1 : endpoint;
    if (gParamHost->paramGetValueAtTime(parameter, frame, &value) !=
          (unavailable ? kOfxStatErrMissingHostFeature : kOfxStatOK) ||
        value != (unavailable ? -999 : expected)) { return false; }
  }
  unsigned int count = 999;
  if (gParamHost->paramGetNumKeys(parameter, &count) !=
        (sampled ? kOfxStatErrMissingHostFeature : kOfxStatOK) ||
      count != (sampled ? 999U : constant ? 0U : 2U) ||
      (!constant && !sampled && !curveKeys(parameter))) { return false; }
  int value = -999;
  if (gParamHost->paramGetValueAtTime(parameter, std::numeric_limits<double>::quiet_NaN(), &value)
        != kOfxStatErrValue || value != -999) { return false; }
  double calculus = -999;
  if (gParamHost->paramGetDerivative(parameter, 6.0, &calculus) != kOfxStatErrUnsupported || calculus != -999 ||
      gParamHost->paramGetIntegral(parameter, 0.0, 24.0, &calculus) != kOfxStatErrUnsupported || calculus != -999) { return false; }
  if (operation != kOfxImageEffectActionRender) { return true; }
  double current = 0.0;
  return gPropHost->propGetDouble(in, kOfxPropTime, 0, &current) == kOfxStatOK &&
      gParamHost->paramSetValue(parameter, 0) == kOfxStatErrUnsupported &&
      gParamHost->paramSetValueAtTime(parameter, current, 0) == kOfxStatErrUnsupported;
}
bool authorCurveQueries(const void* handle) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle scale = nullptr;
  double current = -999, endpoint = -999, derivative = -999, integral = -999;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &scale, nullptr) != kOfxStatOK || !curveKeys(scale) ||
      gParamHost->paramGetValue(scale, &current) != kOfxStatOK || current != 1.0 ||
      gParamHost->paramGetValueAtTime(scale, 24.0, &endpoint) != kOfxStatOK || (endpoint != 2.0 && endpoint != 3.0) ||
      gParamHost->paramGetDerivative(scale, 6.0, &derivative) != kOfxStatOK ||
      std::abs(derivative - (endpoint - 1.0)/24.0) > 1e-14 ||
      gParamHost->paramGetIntegral(scale, 0.0, 24.0, &integral) != kOfxStatOK ||
      std::abs(integral - 12.0*(1.0 + endpoint)) > 1e-12) { return false; }
  return true;
}
enum class AuthorHistoryEdit { Time, Value, Transform, Interpolation, Reset };

bool isAuthorHistoryMode(const std::string& selected) {
  return selected == "curve_group_authoring" || selected == "curve_group_value_authoring" ||
         selected == "curve_group_transform_authoring" ||
         selected == "curve_group_interpolation_authoring" || selected == "curve_reset_authoring";
}

bool authorHistoryCurveQueries(const void* handle, AuthorHistoryEdit edit) {
  const bool valueEdit = edit == AuthorHistoryEdit::Value || edit == AuthorHistoryEdit::Transform;
  const bool timeEdit = edit == AuthorHistoryEdit::Time || edit == AuthorHistoryEdit::Transform;
  const bool interpolationEdit = edit == AuthorHistoryEdit::Interpolation;
  OfxParamSetHandle params = nullptr;
  OfxParamHandle scale = nullptr;
  unsigned count = 999;
  double current = -999, middle = -999, end = -999;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &scale, nullptr) != kOfxStatOK ||
      gParamHost->paramGetNumKeys(scale, &count) != kOfxStatOK) { return false; }
  if (edit == AuthorHistoryEdit::Reset && count == 0) {
    double value = -999, derivative = -999, integral = -999, keyTime = -999;
    int keyIndex = -999;
    if (gParamHost->paramGetValue(scale, &value) != kOfxStatOK || value != 1.0 ||
        gParamHost->paramGetKeyTime(scale, 0, &keyTime) != kOfxStatErrBadIndex || keyTime != -999 ||
        gParamHost->paramGetDerivative(scale, 3.0, &derivative) != kOfxStatOK || derivative != 0.0 ||
        gParamHost->paramGetIntegral(scale, 0.0, 18.0, &integral) != kOfxStatOK || integral != 18.0) { return false; }
    for (int direction : {-1, 0, 1}) {
      keyIndex = -999;
      if (gParamHost->paramGetKeyIndex(scale, 3.0, direction, &keyIndex) != kOfxStatFailed || keyIndex != -1) { return false; }
    }
    for (double time : {-3.0, 0.0, 3.0, 6.0, 12.0, 18.0, 24.0}) {
      if (gParamHost->paramGetValueAtTime(scale, time, &value) != kOfxStatOK || value != 1.0) { return false; }
    }
    return true;
  }
  if (count != 3 ||
      gParamHost->paramGetKeyTime(scale, 1, &middle) != kOfxStatOK ||
      gParamHost->paramGetKeyTime(scale, 2, &end) != kOfxStatOK ||
      !((middle == 6.0 && end == 12.0) || (timeEdit && middle == 12.0 && end == 18.0)) ||
      gParamHost->paramGetValue(scale, &current) != kOfxStatOK || current != 1.0) { return false; }
  double offset = 0.0;
  if (valueEdit) {
    double middleValue = -999;
    if (gParamHost->paramGetValueAtTime(scale, middle, &middleValue) != kOfxStatOK ||
        (middleValue != 2.0 && middleValue != 2.5)) { return false; }
    offset = middleValue - 2.0;
  }
  // Joint edits publish both axes together. Reject a partially translated snapshot.
  if (edit == AuthorHistoryEdit::Transform &&
      ((middle == 6.0 && offset != 0.0) || (middle == 12.0 && offset != 0.5))) { return false; }
  const double times[] = {0.0, middle, end};
  for (unsigned index = 0; index < 3; ++index) {
    double time = -999, value = -999;
    int keyIndex = -999;
    if (gParamHost->paramGetKeyTime(scale, index, &time) != kOfxStatOK || time != times[index] ||
        gParamHost->paramGetKeyIndex(scale, time, 0, &keyIndex) != kOfxStatOK || keyIndex != static_cast<int>(index) ||
        gParamHost->paramGetValueAtTime(scale, time, &value) != kOfxStatOK || value != (interpolationEdit && index == 1 ? 2.5 : 1.0 + index + (index > 0 ? offset : 0.0))) { return false; }
  }
  double sentinel = -999;
  if (gParamHost->paramGetKeyTime(scale, 3, &sentinel) != kOfxStatErrBadIndex || sentinel != -999) { return false; }
  // Check the derivative independently by a symmetric value query inside a segment.
  double lower = -999, upper = -999, derivative = -999;
  const double epsilon = 1e-3;
  if (gParamHost->paramGetValueAtTime(scale, 3.0 - epsilon, &lower) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(scale, 3.0 + epsilon, &upper) != kOfxStatOK ||
      gParamHost->paramGetDerivative(scale, 3.0, &derivative) != kOfxStatOK ||
      !std::isfinite(derivative) || std::abs(derivative - (upper - lower)/(2.0*epsilon)) > 1e-6) { return false; }
  // Independent Simpson quadrature, split at exact keys to include clamped tails.
  double expectedIntegral = 0.0;
  const double boundaries[] = {0.0, middle, end, 18.0};
  constexpr int subdivisions = 384;
  for (int segment = 0; segment < 3; ++segment) {
    const double width = boundaries[segment + 1] - boundaries[segment];
    if (width == 0.0) { continue; }
    double sum = 0.0;
    for (int sample = 0; sample <= subdivisions; ++sample) {
      const double time = boundaries[segment] + width*sample/subdivisions;
      double value = -999;
      if (gParamHost->paramGetValueAtTime(scale, time, &value) != kOfxStatOK || !std::isfinite(value)) { return false; }
      sum += value*((sample == 0 || sample == subdivisions) ? 1.0 : sample % 2 ? 4.0 : 2.0);
    }
    expectedIntegral += width*sum/(3.0*subdivisions);
  }
  double integral = -999;
  return gParamHost->paramGetIntegral(scale, 0.0, 18.0, &integral) == kOfxStatOK &&
         std::isfinite(integral) && std::abs(integral - expectedIntegral) < 1e-6;
}
bool lifecycleOutput(const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle scale = nullptr;
  const int phase = actions.at(handle).renders - 1;
  double gain = -999;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "scale", &scale, nullptr) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(scale, isAuthorHistoryMode(mode()) ? 3.0 : isCurveLifecycleMode(mode()) && (phase == 6 || phase == 7) ? 0.0 : 24.0, &gain) != kOfxStatOK) { return false; }
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  double time = 0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &clip, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  int bounds[4] = {}, rowBytes = 0;
  const bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
      gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &rowBytes) == kOfxStatOK;
  if (valid) {
    for (int y = bounds[1]; y < bounds[3]; ++y) {
      auto* row = reinterpret_cast<float*>(static_cast<char*>(data) + (y - bounds[1])*rowBytes);
      for (int x = 0; x < (bounds[2] - bounds[0])*4; ++x) { row[x] *= static_cast<float>(gain); }
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}

bool defineOutputAlpha(const void* handle) {
  OfxParamSetHandle params = nullptr;
  OfxPropertySetHandle props = nullptr, effect = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramDefine(params, kOfxParamTypeChoice, "alphaMode", &props) != kOfxStatOK ||
      gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &effect) != kOfxStatOK ||
      gPropHost->propSetString(effect, kOfxImageEffectPropClipPreferencesSlaveParam, 0, "alphaMode") != kOfxStatOK ||
      gPropHost->propSetString(props, kOfxPropLabel, 0, "Output alpha") != kOfxStatOK ||
      gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 0) != kOfxStatOK ||
      gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 0) != kOfxStatOK) { return false; }
  const char* captions[] = {"Straight", "Premultiplied", "Opaque", "Invalid metadata",
      "Nonfinite", "Division overflow", "Signed alpha", "Alpha above one", "Zero-alpha emission"};
  for (int index = 0; index < 9; ++index) {
    if (gPropHost->propSetString(props, kOfxParamPropChoiceOption, index, captions[index]) != kOfxStatOK) { return false; }
  }
  return true;
}

int outputAlphaMode(const void* handle, OfxPropertySetHandle in) {
  OfxParamSetHandle params = nullptr;
  OfxParamHandle parameter = nullptr;
  int value = -1;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
      gParamHost->paramGetHandle(params, "alphaMode", &parameter, nullptr) != kOfxStatOK) { return -1; }
  if (in) {
    double time = 0.0;
    if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
        gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatOK) { return -1; }
  } else if (gParamHost->paramGetValue(parameter, &value) != kOfxStatOK) { return -1; }
  return value;
}

const char* outputAlphaRepresentation(int choice) {
  if (choice == 0) { return kOfxImageUnPreMultiplied; }
  if (choice == 2) { return kOfxImageOpaque; }
  if (choice == 3) { return "org.mondrian.test.InvalidAlpha"; }
  return kOfxImagePreMultiplied;
}

bool negotiatedAlphaOutput(const void* handle, OfxPropertySetHandle in, bool write) {
  const int choice = outputAlphaMode(handle, in);
  if (choice < 0 || choice > 8) { return false; }
  // An invalid preference must be rejected before any Render action.
  if (choice == 3) { std::abort(); }
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  for (const char* name : {"Source", "Output"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle clipProps = nullptr, image = nullptr;
    char* clipAlpha = nullptr;
    char* imageAlpha = nullptr;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, &clipProps) != kOfxStatOK ||
        gPropHost->propGetString(clipProps, kOfxImageEffectPropPreMultiplication, 0, &clipAlpha) != kOfxStatOK ||
        gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return false; }
    const char* expected = std::string(name) == "Source" ? kOfxImageUnPreMultiplied : outputAlphaRepresentation(choice);
    bool valid = clipAlpha && std::string(clipAlpha) == expected &&
        gPropHost->propGetString(image, kOfxImageEffectPropPreMultiplication, 0, &imageAlpha) == kOfxStatOK &&
        imageAlpha && std::string(imageAlpha) == expected;
    if (valid && write && std::string(name) == "Output") {
      void* data = nullptr;
      int bounds[4]{}, stride = 0;
      valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
          gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
          gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK;
      if (valid) {
        for (int y = bounds[1]; y < bounds[3]; ++y) {
          auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + (y - bounds[1]) * stride);
          for (int x = 0; x < bounds[2] - bounds[0]; ++x) {
            auto& pixel = row[x];
            if (choice == 2) { pixel.a = 123.0f; }
            else if (choice != 0) {
              pixel.r *= pixel.a; pixel.g *= pixel.a; pixel.b *= pixel.a;
              if (choice == 8 && pixel.a == 0.0f) { pixel.r = 7.0f; pixel.g = -3.0f; pixel.b = 11.0f; }
            }
          }
        }
        auto& first = *static_cast<OfxRGBAColourF*>(data);
        if (choice == 4) { first.r = std::numeric_limits<float>::quiet_NaN(); }
        if (choice == 5) { first.r = std::numeric_limits<float>::max(); first.a = std::numeric_limits<float>::min(); }
        if (choice == 6) { first.a = -0.5f; }
        if (choice == 7) { first.a = 1.5f; }
      }
    }
    if (gEffectHost->clipReleaseImage(image) != kOfxStatOK || !valid) { return false; }
  }
  return true;
}

bool sourceAssociationMatches(const void* handle, OfxPropertySetHandle in) {
  const int choice = outputAlphaMode(handle, in);
  const char* expected = choice == 0 ? kOfxImageUnPreMultiplied : choice == 1 ? kOfxImagePreMultiplied : choice == 2 ? kOfxImageOpaque : nullptr;
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle props = nullptr, image = nullptr;
  double time = 0.0;
  char* clipAlpha = nullptr;
  char* imageAlpha = nullptr;
  if (!expected || gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &clip, &props) != kOfxStatOK ||
      gPropHost->propGetString(props, kOfxImageEffectPropPreMultiplication, 0, &clipAlpha) != kOfxStatOK ||
      gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return false; }
  const bool valid = clipAlpha && std::string(clipAlpha) == expected &&
      gPropHost->propGetString(image, kOfxImageEffectPropPreMultiplication, 0, &imageAlpha) == kOfxStatOK &&
      imageAlpha && std::string(imageAlpha) == expected;
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}

// Owned fixture metadata/analysis oracle; it never hashes image pixels.
std::string capturedSourceIdentifier, capturedOutputIdentifier;
std::map<std::string, std::array<float, 3>> imageAnalysis;

bool imageMetadata(const void* handle, OfxPropertySetHandle in, bool identifier) {
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  std::string labels[2];
  for (int index = 0; index < 2; ++index) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle first = nullptr, second = nullptr;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, index == 0 ? "Source" : "Output", &clip, nullptr) != kOfxStatOK ||
        gEffectHost->clipGetImage(clip, time, nullptr, &first) != kOfxStatOK) { return false; }
    bool valid = gEffectHost->clipGetImage(clip, time, nullptr, &second) == kOfxStatOK;
    for (auto image : {first, second}) {
      if (!image) { valid = false; continue; }
      char* text = nullptr;
      valid = valid && gPropHost->propGetString(image, identifier ? kOfxImagePropUniqueIdentifier : kOfxImagePropField, 0, &text) == kOfxStatOK && text;
      if (valid) {
        const std::string actual(text);
        if (identifier) {
          valid = !actual.empty() && std::all_of(actual.begin(), actual.end(), [](unsigned char byte) { return byte >= 0x20 && byte <= 0x7e; });
          if (labels[index].empty()) { labels[index] = actual; }
          else { valid = valid && labels[index] == actual; }
        } else { valid = actual == kOfxImageFieldNone; }
      }
    }
    if (valid && identifier && index == 0) {
      void* data = nullptr;
      if (gPropHost->propGetPointer(first, kOfxImagePropData, 0, &data) != kOfxStatOK || !data) { valid = false; }
      else {
        const auto& pixel = *static_cast<const OfxRGBAColourF*>(data);
        imageAnalysis.try_emplace(labels[index], std::array<float, 3>{pixel.r, pixel.g, pixel.b});
      }
    }
    const bool releasedSecond = !second || gEffectHost->clipReleaseImage(second) == kOfxStatOK;
    const bool releasedFirst = gEffectHost->clipReleaseImage(first) == kOfxStatOK;
    if (!valid || !releasedFirst || !releasedSecond) { return false; }
  }
  if (identifier) {
    if (labels[0] == labels[1]) { return false; }
    capturedSourceIdentifier = labels[0];
    capturedOutputIdentifier = labels[1];
  }
  return true;
}

// Legal plugin-private analysis cache keyed solely by the host image UID.
// The exact small binary record survives host child/process replacement.
bool restoreImageAnalysis() {
  const char* path = std::getenv("MONDRIAN_OPENFX_IMAGE_ANALYSIS_FILE");
  if (!path || !*path) { return false; }
  std::ifstream file(path, std::ios::binary);
  if (!file) { return true; }
  uint32_t length = 0;
  file.read(reinterpret_cast<char*>(&length), sizeof(length));
  if (!file || length == 0 || length > 256) { return false; }
  std::string identifier(length, '\0');
  std::array<float,3> rgb{};
  file.read(identifier.data(), length);
  file.read(reinterpret_cast<char*>(rgb.data()), sizeof(rgb));
  if (!file || file.peek() != std::char_traits<char>::eof()) { return false; }
  imageAnalysis.try_emplace(identifier, rgb);
  return true;
}
bool saveImageAnalysis() {
  const char* path = std::getenv("MONDRIAN_OPENFX_IMAGE_ANALYSIS_FILE");
  const auto found = imageAnalysis.find(capturedSourceIdentifier);
  if (!path || !*path || found == imageAnalysis.end() || capturedSourceIdentifier.size() > 256) { return false; }
  std::ofstream file(path, std::ios::binary | std::ios::trunc);
  const auto length = static_cast<uint32_t>(capturedSourceIdentifier.size());
  file.write(reinterpret_cast<const char*>(&length), sizeof(length));
  file.write(capturedSourceIdentifier.data(), length);
  file.write(reinterpret_cast<const char*>(found->second.data()), sizeof(found->second));
  file.flush();
  return static_cast<bool>(file);
}

bool imageAnalysisOutput(const void* handle, OfxPropertySetHandle in) {
  const auto cached = imageAnalysis.find(capturedSourceIdentifier);
  if (cached == imageAnalysis.end()) { return false; }
  OfxImageClipHandle output = nullptr;
  OfxPropertySetHandle image = nullptr;
  OfxParamSetHandle parameters = nullptr;
  OfxParamHandle scale = nullptr;
  double time = 0.0, gain = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) != kOfxStatOK ||
      gParamHost->paramGetHandle(parameters, "scale", &scale, nullptr) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(scale, time, &gain) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &output, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(output, time, nullptr, &image) != kOfxStatOK) { return false; }
  void* data = nullptr;
  bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data;
  if (valid) {
    auto& pixel = *static_cast<OfxRGBAColourF*>(data);
    pixel.r = cached->second[0] * static_cast<float>(gain);
    pixel.g = cached->second[1] * static_cast<float>(gain);
    pixel.b = cached->second[2] * static_cast<float>(gain);
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid;
}

// Independent suite oracle: no production implementation is included here.
const OfxMultiThreadSuiteV1* threadSuite() {
  return static_cast<const OfxMultiThreadSuiteV1*>(gHost->fetchSuite(gHost->host, kOfxMultiThreadSuite, 1));
}

bool mutexContract() {
  const auto* suite = threadSuite();
  if (!suite) { return false; }
  OfxMutexHandle first = nullptr, second = nullptr;
  if (suite->mutexCreate(&first, 2) != kOfxStatOK || !first ||
      suite->mutexCreate(&second, 0) != kOfxStatOK || !second || first == second) { return false; }
  auto foreignTry = [&](OfxMutexHandle mutex) {
    OfxStatus result = kOfxStatErrUnknown;
    std::thread thread([&] {
      result = suite->mutexTryLock(mutex);
      if (result == kOfxStatOK && suite->mutexUnLock(mutex) != kOfxStatOK) { result = kOfxStatFailed; }
    });
    thread.join();
    return result;
  };
  if (foreignTry(first) != kOfxStatFailed || foreignTry(second) != kOfxStatOK ||
      suite->mutexLock(first) != kOfxStatOK || suite->mutexTryLock(first) != kOfxStatOK) { return false; }
  // The creator started with two locks; successful recursive lock and trylock
  // add two. Failed foreign trylock cannot change that depth.
  for (int remaining = 3; remaining > 0; --remaining) {
    if (suite->mutexUnLock(first) != kOfxStatOK || foreignTry(first) != kOfxStatFailed) { return false; }
  }
  if (suite->mutexUnLock(first) != kOfxStatOK || foreignTry(first) != kOfxStatOK) { return false; }

  // Self-created plugin threads require real exclusion even when NumCPUs=1.
  std::atomic<int> counter{0};
  std::atomic<bool> valid{true};
  auto increments = [&] {
    for (int index = 0; index < 1000; ++index) {
      if (suite->mutexLock(second) != kOfxStatOK) { valid = false; return; }
      const int before = counter.load(std::memory_order_relaxed);
      std::this_thread::yield();
      counter.store(before + 1, std::memory_order_relaxed);
      if (suite->mutexUnLock(second) != kOfxStatOK) { valid = false; return; }
    }
  };
  std::thread one(increments), two(increments);
  one.join(); two.join();
  if (!valid || counter.load(std::memory_order_relaxed) != 2000) { return false; }
  const auto retired = first;
  if (suite->mutexDestroy(first) != kOfxStatOK || suite->mutexDestroy(second) != kOfxStatOK ||
      suite->mutexDestroy(retired) != kOfxStatErrBadHandle ||
      suite->mutexLock(retired) != kOfxStatErrBadHandle ||
      suite->mutexTryLock(retired) != kOfxStatErrBadHandle ||
      suite->mutexUnLock(retired) != kOfxStatErrBadHandle) { return false; }
  // Reuse all slot positions repeatedly; a stale generation must never bind to
  // a replacement, and no tombstone heap can grow per create/destroy cycle.
  for (int iteration = 0; iteration < 2048; ++iteration) {
    OfxMutexHandle replacement = nullptr;
    if (suite->mutexCreate(&replacement, 0) != kOfxStatOK || !replacement || replacement == retired ||
        suite->mutexTryLock(retired) != kOfxStatErrBadHandle ||
        suite->mutexDestroy(replacement) != kOfxStatOK) { return false; }
  }
  return true;
}

bool negativeMutexContract() {
  const auto* suite = threadSuite();
  if (!suite) { return false; }
  for (int initial : {-3, std::numeric_limits<int>::min()}) {
    OfxMutexHandle mutex = nullptr;
    if (suite->mutexCreate(&mutex, initial) != kOfxStatOK || !mutex ||
        suite->mutexLock(mutex) != kOfxStatOK) { return false; }
    OfxStatus competing = kOfxStatErrUnknown;
    std::thread thread([&] { competing = suite->mutexTryLock(mutex); });
    thread.join();
    if (competing != kOfxStatFailed || suite->mutexUnLock(mutex) != kOfxStatOK ||
        suite->mutexTryLock(mutex) != kOfxStatOK || suite->mutexUnLock(mutex) != kOfxStatOK ||
        suite->mutexDestroy(mutex) != kOfxStatOK) { return false; }
  }
  // Large positive initial counts must not cause INT_MAX repeated native lock
  // operations or an unbounded allocation before the mutex is usable.
  OfxMutexHandle large = nullptr;
  if (suite->mutexCreate(&large, std::numeric_limits<int>::max()) != kOfxStatOK || !large) { return false; }
  OfxStatus competing = kOfxStatErrUnknown;
  std::thread thread([&] { competing = suite->mutexTryLock(large); });
  thread.join();
  return competing == kOfxStatFailed && suite->mutexDestroy(large) == kOfxStatOK;
}

bool mutexLifecycleContract() {
  const auto* suite = threadSuite();
  if (!suite) { return false; }
  OfxMutexHandle mutex = nullptr;
  if (suite->mutexCreate(&mutex, 1) != kOfxStatOK || !mutex) { return false; }
  std::atomic<bool> submitted{false};
  OfxStatus result = kOfxStatErrUnknown;
  std::thread waiter([&] {
    submitted = true;
    result = suite->mutexLock(mutex);
    if (result == kOfxStatOK) { suite->mutexUnLock(mutex); }
  });
  while (!submitted) { std::this_thread::yield(); }
  const auto destroyed = suite->mutexDestroy(mutex);
  waiter.join();
  return destroyed == kOfxStatOK && result == kOfxStatErrBadHandle;
}

struct ThreadProbe {
  const OfxMultiThreadSuiteV1* suite;
  std::thread::id caller;
  OfxParamHandle parameter;
  double time, value;
  std::atomic<unsigned> calls{0};
  std::atomic<bool> valid{true};
  unsigned expected;
};
void nestedNoop(unsigned, unsigned, void*) {}
void suiteCallback(unsigned index, unsigned maximum, void* opaque) {
  auto& probe = *static_cast<ThreadProbe*>(opaque);
  unsigned reported = std::numeric_limits<unsigned>::max();
  double value = 0.0;
  if (index >= maximum || maximum != probe.expected || std::this_thread::get_id() == probe.caller ||
      probe.suite->multiThreadIndex(&reported) != kOfxStatOK || reported != index ||
      probe.suite->multiThreadIsSpawnedThread() != 1 ||
      gParamHost->paramGetValueAtTime(probe.parameter, probe.time, &value) != kOfxStatOK || value != probe.value ||
      probe.suite->multiThread(nestedNoop, 1, nullptr) != kOfxStatErrExists) { probe.valid = false; }
  // A plugin-created thread is not mislabeled as a suite-spawned thread, even
  // while the callback is active. Thread-local context cannot leak across it.
  std::thread foreign([&] {
    unsigned foreignIndex = 999;
    if (probe.suite->multiThreadIsSpawnedThread() != 0 ||
        probe.suite->multiThreadIndex(&foreignIndex) != kOfxStatOK || foreignIndex != 0) { probe.valid = false; }
  });
  foreign.join();
  ++probe.calls;
}
bool threadContract(const void* handle, OfxPropertySetHandle arguments) {
  const auto* suite = threadSuite();
  if (!suite) { return false; }
  OfxParamSetHandle parameters = nullptr;
  OfxParamHandle parameter = nullptr;
  double time = 0.0, value = 0.0;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) != kOfxStatOK ||
      gParamHost->paramGetHandle(parameters, "scale", &parameter, nullptr) != kOfxStatOK ||
      gPropHost->propGetDouble(arguments, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatOK) { return false; }
  unsigned cpus = 0, index = 999;
  if (suite->multiThreadNumCPUs(&cpus) != kOfxStatOK || cpus != 1 ||
      suite->multiThreadIndex(&index) != kOfxStatOK || index != 0 ||
      suite->multiThreadIsSpawnedThread() != 0) { return false; }
  for (unsigned request : {1U, std::numeric_limits<unsigned>::max()}) {
    ThreadProbe probe{suite, std::this_thread::get_id(), parameter, time, value, 0, true, cpus};
    if (suite->multiThread(suiteCallback, request, &probe) != kOfxStatOK || !probe.valid ||
        probe.calls != cpus || suite->multiThreadIsSpawnedThread() != 0) { return false; }
  }
  return true;
}

struct ConcurrentThreadProbe {
  std::atomic<bool> firstCallbackEnded{false}, firstCallerReturned{false}, abort{false};
  std::atomic<unsigned> secondCalls{0};
};
void firstConcurrentCallback(unsigned, unsigned, void* opaque) {
  auto& probe = *static_cast<ConcurrentThreadProbe*>(opaque);
  probe.firstCallbackEnded.store(true, std::memory_order_release);
}
void secondConcurrentCallback(unsigned, unsigned, void* opaque) {
  auto& probe = *static_cast<ConcurrentThreadProbe*>(opaque);
  // This dependency is legal once the first accepted batch has completed. Its
  // caller must consume its own completion before another accepted batch can
  // overwrite that result. No callback throws and no sleep widens a threshold.
  while (!probe.firstCallerReturned.load(std::memory_order_acquire)) { std::this_thread::yield(); }
  ++probe.secondCalls;
}
bool concurrentThreadContract() {
  const auto* suite = threadSuite();
  if (!suite) { return false; }
  // Scheduling determines whether the old result-publication race triggers in
  // one round. Repetition is a stress control, not a deterministic RED claim.
  for (int round = 0; round < 64; ++round) {
    ConcurrentThreadProbe probe;
    OfxStatus secondResult = kOfxStatErrUnknown;
    std::thread second([&] {
      while (!probe.firstCallbackEnded.load(std::memory_order_acquire) &&
             !probe.abort.load(std::memory_order_acquire)) { std::this_thread::yield(); }
      if (probe.abort.load(std::memory_order_acquire)) { return; }
      do {
        secondResult = suite->multiThread(secondConcurrentCallback, 1, &probe);
        if (secondResult == kOfxStatFailed) { std::this_thread::yield(); }
      } while (secondResult == kOfxStatFailed && !probe.abort.load(std::memory_order_acquire));
    });
    const auto firstResult = suite->multiThread(firstConcurrentCallback, 1, &probe);
    if (firstResult != kOfxStatOK) { probe.abort.store(true, std::memory_order_release); }
    probe.firstCallerReturned.store(true, std::memory_order_release);
    second.join();
    if (firstResult != kOfxStatOK || secondResult != kOfxStatOK || probe.secondCalls != 1) { return false; }
  }
  return true;
}

bool mutexCapacityContract() {
  const auto* suite = threadSuite();
  if (!suite) { return false; }
  std::array<OfxMutexHandle, 1024> handles{};
  for (auto& handle : handles) {
    if (suite->mutexCreate(&handle, 0) != kOfxStatOK || !handle) { return false; }
  }
  OfxMutexHandle overflow = nullptr;
  if (suite->mutexCreate(&overflow, 0) != kOfxStatErrMemory || overflow != nullptr) { return false; }
  for (auto handle : handles) { if (suite->mutexDestroy(handle) != kOfxStatOK) { return false; } }
  return true;
}

// Independent test-only observation of the actual plugin worker and Source image.
bool appendResidentOwnerReceipt(const void* handle, OfxPropertySetHandle in) {
  const char* path = std::getenv("MONDRIAN_OPENFX_PROCESSOR_OWNER_RECEIPT");
  double time = 0.0;
  OfxImageClipHandle source = nullptr;
  OfxPropertySetHandle image = nullptr;
  if (!path || !*path ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(source, time, nullptr, &image) != kOfxStatOK) { return false; }
  char* identifier = nullptr;
  bool valid = gPropHost->propGetString(image, kOfxImagePropUniqueIdentifier, 0, &identifier) == kOfxStatOK &&
      identifier && *identifier;
  if (valid) {
    // u8path supplies the actual UTF-8 fixture path on Windows as well as POSIX.
    std::ofstream file(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
#ifdef _WIN32
    const auto process = _getpid();
#else
    const auto process = getpid();
#endif
    file << process << '\t' << identifier << '\n';
    file.flush();
    valid = process > 0 && file.good();
  }
  const auto released = gEffectHost->clipReleaseImage(image);
  return released == kOfxStatOK && valid;
}

// Independent legal suite/status oracles, called by the owned SessionProbe.
// All callback handles are SDK handles supplied by the actual host.
const OfxMessageSuiteV2* auxMessageSuite() {
  return static_cast<const OfxMessageSuiteV2*>(gHost->fetchSuite(gHost->host, kOfxMessageSuite, 2));
}
const OfxProgressSuiteV2* auxProgressSuite() {
  return static_cast<const OfxProgressSuiteV2*>(gHost->fetchSuite(gHost->host, kOfxProgressSuite, 2));
}
const OfxTimeLineSuiteV1* auxTimelineSuite() {
  return static_cast<const OfxTimeLineSuiteV1*>(gHost->fetchSuite(gHost->host, kOfxTimeLineSuite, 1));
}
// Default-off, fixture-only action receipt. Fixed ASCII rows, <=32 per PID.
// ENV presence identifies the actual helper role, not an emitter/request ID.
void describeActionReceipt(const char* action, const char* point,
                           unsigned attempted = 0, unsigned accepted = 0,
                           int status = 0) noexcept {
  const char* directory = std::getenv("MONDRIAN_OPENFX_DESCRIBE_ACTION_RECEIPT_DIRECTORY");
  if (!directory || !*directory) { return; }
  static std::mutex gate;
  static std::atomic<bool> incomplete{false};
  try {
    std::lock_guard<std::mutex> lock(gate);
#ifdef _WIN32
    const auto pid = _getpid();
#else
    const auto pid = getpid();
#endif
    const auto path = std::filesystem::u8path(directory) / ("actions-" + std::to_string(pid) + ".txt");
    std::ifstream previous(path, std::ios::binary);
    if (std::filesystem::exists(path) && !previous.is_open()) { incomplete = true; }
    unsigned lines = 0, bytes = 0;
    char byte;
    while (previous.get(byte)) {
      if (++bytes > 4096) { incomplete = true; return; }
      if (byte == '\n') { ++lines; }
    }
    if (previous.bad()) { incomplete = true; }
    previous.close();
    if (lines >= 32) { return; }
    if (lines == 31) { incomplete = true; action = "overflow"; point = "incomplete"; }
    std::ofstream file(path, std::ios::binary | std::ios::app);
    file << lines + 1 << " D=" << (std::getenv("MONDRIAN_INTERNAL_OPENFX_DESCRIBE_REQUEST") != nullptr)
         << " I=" << (std::getenv("MONDRIAN_INTERNAL_OPENFX_DISCOVERY_REQUEST") != nullptr)
         << ' ' << action << ' ' << point << " attempted=" << attempted << " accepted=" << accepted
         << " status=" << status << " complete=" << !incomplete << '\n';
    file.flush();
    if (!file) { incomplete = true; }
  } catch (...) { incomplete = true; }
}

// The disconnected clip has no actual source format. Observe through the real
// Property/Image suites during Render, after the ordinary clip-preference action.
bool optionalUnmappedFormat(const void* handle, OfxPropertySetHandle in) {
  OfxImageClipHandle optional = nullptr;
  OfxPropertySetHandle properties = nullptr;
  double time = 0.0;
  if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "DisconnectedOptional", &optional,
                                &properties) != kOfxStatOK || !optional || !properties ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  const auto stringIs = [](OfxPropertySetHandle set, const char* name, const char* expected) {
    char* value = nullptr;
    int dimension = 0;
    return gPropHost->propGetDimension(set, name, &dimension) == kOfxStatOK && dimension == 1 &&
        gPropHost->propGetString(set, name, 0, &value) == kOfxStatOK && value &&
        std::strcmp(value, expected) == 0;
  };
  const auto record = [](const char* point, bool valid, OfxStatus status = kOfxStatOK) {
    describeActionReceipt("optional-unmapped", point, 1, valid ? 1 : 0, status);
    return valid;
  };
  int connected = -1;
  bool valid = record("connected-zero",
      gPropHost->propGetInt(properties, kOfxImageClipPropConnected, 0, &connected) == kOfxStatOK && connected == 0);
  valid = record("unmapped-depth-none",
      stringIs(properties, kOfxImageClipPropUnmappedPixelDepth, kOfxBitDepthNone)) && valid;
  valid = record("unmapped-components-none",
      stringIs(properties, kOfxImageClipPropUnmappedComponents, kOfxImageComponentNone)) && valid;
  OfxPropertySetHandle image = nullptr;
  const auto fetched = gEffectHost->clipGetImage(optional, time, nullptr, &image);
  valid = record("image-unavailable", fetched == kOfxStatFailed && !image, fetched) && valid;
  if (fetched == kOfxStatOK && image && gEffectHost->clipReleaseImage(image) != kOfxStatOK) { return false; }
  for (const char* name : {kOfxImageEffectSimpleSourceClipName, kOfxImageEffectOutputClipName}) {
    OfxImageClipHandle clip = nullptr;
    properties = nullptr;
    connected = -1;
    const bool format = gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip,
                                                  &properties) == kOfxStatOK && clip && properties &&
        gPropHost->propGetInt(properties, kOfxImageClipPropConnected, 0, &connected) == kOfxStatOK && connected == 1 &&
        stringIs(properties, kOfxImageEffectPropPixelDepth, kOfxBitDepthFloat) &&
        stringIs(properties, kOfxImageEffectPropComponents, kOfxImageComponentRGBA) &&
        stringIs(properties, kOfxImageClipPropUnmappedPixelDepth, kOfxBitDepthFloat) &&
        stringIs(properties, kOfxImageClipPropUnmappedComponents, kOfxImageComponentRGBA);
    valid = record(name, format) && valid;
  }
  return valid;
}

// Exercise the actual ClipInstance GetHook through the public suite. Scalar
// metadata alone cannot qualify the equivalent one-element bulk query.
bool clipIntegerQueryCounts(const void* handle) {
  unsigned attempted = 0, accepted = 0;
  const auto failure = [&](const std::string& point, OfxStatus status) {
    describeActionReceipt("clip-int-count", point.c_str(), attempted, accepted, status);
    return false;
  };
  for (const char* name : {"Source", "Output", "DisconnectedOptional"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle properties = nullptr;
    const auto clipStatus = gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, &properties);
    if (clipStatus != kOfxStatOK || !clip || !properties) { return failure(std::string(name) + "-handle", clipStatus); }
    for (const auto& property : {
        std::make_pair("Connected", kOfxImageClipPropConnected),
        std::make_pair("ContinuousSamples", kOfxImageClipPropContinuousSamples)}) {
      const std::string point = std::string(name) + "-" + property.first;
      const int expected = std::strcmp(property.first, "Connected") == 0 &&
          std::strcmp(name, "DisconnectedOptional") != 0 ? 1 : 0;
      int dimension = -1, scalar = -1;
      auto status = gPropHost->propGetDimension(properties, property.second, &dimension);
      if (status != kOfxStatOK || dimension != 1) { return failure(point + "-dimension", status); }
      status = gPropHost->propGetInt(properties, property.second, 0, &scalar);
      if (status != kOfxStatOK || scalar != expected) { return failure(point + "-scalar", status); }
      // count=1 is intentionally first: the old hook refuses it before the
      // zero-count write can run. All destinations remain valid even on RED.
      for (int count : {1, 0, -1, 2}) {
        const std::array<int, 4> untouched{{0x1357, 0x2468, 0x369a, 0x48bc}};
        auto values = untouched;
        ++attempted;
        status = gPropHost->propGetIntN(properties, property.second, count, values.data() + 1);
        auto expectedValues = untouched;
        if (count == 1) { expectedValues[1] = expected; }
        // The host rejects invalid query extents at this hook; this does not
        // extend temporal/continuous sampling or change other suite errors.
        const auto expectedStatus = count < 0 || count > dimension ? kOfxStatErrBadIndex : kOfxStatOK;
        if (status != expectedStatus || values != expectedValues) {
          return failure(point + "-count" + std::to_string(count), status);
        }
        ++accepted;
      }
    }
  }
  describeActionReceipt("clip-int-count", "checks", attempted, accepted, kOfxStatOK);
  return true;
}

// A short prefix is legal even for a two-value range. Four valid slots make
// the old extra write observable without writing beyond the test allocation.
bool clipDoubleQueryCounts(const void* handle) {
  struct Property {
    const char* label;
    const char* name;
    int dimension;
    double values[2];
  };
  // These are the current real FilterClipInstance facts at PAR2/24fps and
  // [0,100]. In particular the disconnected clip has these same timing getters.
  const Property properties[] = {
    {"FrameRange", kOfxImageEffectPropFrameRange, 2, {0.0, 100.0}},
    {"UnmappedFrameRange", kOfxImageEffectPropUnmappedFrameRange, 2, {0.0, 100.0}},
    {"PixelAspectRatio", kOfxImagePropPixelAspectRatio, 1, {2.0, 0.0}},
    {"FrameRate", kOfxImageEffectPropFrameRate, 1, {24.0, 0.0}},
    {"UnmappedFrameRate", kOfxImageEffectPropUnmappedFrameRate, 1, {24.0, 0.0}},
  };
  const char* names[] = {"Source", "Output", "DisconnectedOptional"};
  std::array<OfxPropertySetHandle, 3> clips{};
  unsigned attempted = 0, accepted = 0;
  const auto failure = [&](const std::string& point, OfxStatus status) {
    describeActionReceipt("clip-double-count", point.c_str(), attempted, accepted, status);
    return false;
  };
  for (unsigned index = 0; index < clips.size(); ++index) {
    OfxImageClipHandle clip = nullptr;
    auto status = gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, names[index], &clip, &clips[index]);
    if (status != kOfxStatOK || !clip || !clips[index]) { return failure(std::string(names[index]) + "-handle", status); }
    for (const auto& property : properties) {
      const std::string point = std::string(names[index]) + "-" + property.label;
      int dimension = -1;
      status = gPropHost->propGetDimension(clips[index], property.name, &dimension);
      if (status != kOfxStatOK || dimension != property.dimension) { return failure(point + "-dimension", status); }
      for (int component = 0; component < dimension; ++component) {
        double value = -8192.25;
        status = gPropHost->propGetDouble(clips[index], property.name, component, &value);
        if (status != kOfxStatOK || value != property.values[component]) { return failure(point + "-scalar", status); }
      }
      // Source FrameRange/count1 is deliberately the first bulk query. Never
      // reach any negative scalar index until every bulk case has succeeded.
      const int counts[] = {1, 0, -1, dimension + 1, dimension};
      const int cases = dimension == 2 ? 5 : 4;
      for (int query = 0; query < cases; ++query) {
        const int count = counts[query];
        const std::array<double, 4> untouched{{-8192.25, -16384.5, -32768.75, -65536.125}};
        auto values = untouched;
        auto expectedValues = untouched;
        const bool validCount = count >= 0 && count <= dimension;
        if (validCount) {
          for (int component = 0; component < count; ++component) { expectedValues[component + 1] = property.values[component]; }
        }
        ++attempted;
        status = gPropHost->propGetDoubleN(clips[index], property.name, count, values.data() + 1);
        const auto expectedStatus = validCount ? kOfxStatOK : kOfxStatErrBadIndex;
        const auto queryPoint = point + "-count" + std::to_string(count);
        if (status != expectedStatus) { return failure(queryPoint + "-status", status); }
        if (values != expectedValues) { return failure(queryPoint + "-write", status); }
        ++accepted;
      }
    }
  }
  describeActionReceipt("clip-double-count", "bulk", attempted, accepted, kOfxStatOK);
  attempted = accepted = 0;
  // The old scalar range hook could read range[-1]. This phase is unreachable
  // on the old host: the first safe four-slot count1 check already returns RED.
  for (unsigned index = 0; index < clips.size(); ++index) {
    for (const auto& property : properties) {
      for (int component : {-1, property.dimension}) {
        const std::array<double, 3> untouched{{-8192.25, -16384.5, -32768.75}};
        auto values = untouched;
        ++attempted;
        const auto status = gPropHost->propGetDouble(clips[index], property.name, component, values.data() + 1);
        if (status != kOfxStatErrBadIndex || values != untouched) {
          return failure(std::string(names[index]) + "-" + property.label + "-index" + std::to_string(component), status);
        }
        ++accepted;
      }
    }
  }
  describeActionReceipt("clip-double-count", "scalar", attempted, accepted, kOfxStatOK);
  return true;
}

// Query the real Effect Instance GetHook, rather than the raw descriptor set.
// Literal values follow the Product FrameState contract for the 3x5/PAR2 input.
bool effectDoubleQueryCounts(const void* handle) {
  struct Property {
    const char* label;
    const char* name;
    int dimension;
    double values[2];
  };
  const Property properties[] = {
    {"ProjectSize", kOfxImageEffectPropProjectSize, 2, {6.0, 5.0}},
    {"ProjectOffset", kOfxImageEffectPropProjectOffset, 2, {0.0, 0.0}},
    {"ProjectExtent", kOfxImageEffectPropProjectExtent, 2, {6.0, 5.0}},
    {"ProjectPixelAspectRatio", kOfxImageEffectPropProjectPixelAspectRatio, 1, {2.0, 0.0}},
    {"EffectDuration", kOfxImageEffectInstancePropEffectDuration, 1, {100.0, 0.0}},
    {"FrameRate", kOfxImageEffectPropFrameRate, 1, {24.0, 0.0}},
  };
  unsigned attempted = 0, accepted = 0;
  const auto failure = [&](const std::string& point, OfxStatus status) {
    describeActionReceipt("effect-double-count", point.c_str(), attempted, accepted, status);
    return false;
  };
  OfxPropertySetHandle effect = nullptr;
  auto status = gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &effect);
  if (status != kOfxStatOK || !effect) { return failure("effect-handle", status); }
  for (const auto& property : properties) {
    int dimension = -1;
    status = gPropHost->propGetDimension(effect, property.name, &dimension);
    if (status != kOfxStatOK || dimension != property.dimension) { return failure(std::string(property.label) + "-dimension", status); }
    for (int component = 0; component < dimension; ++component) {
      double value = -8192.25;
      status = gPropHost->propGetDouble(effect, property.name, component, &value);
      if (status != kOfxStatOK || value != property.values[component]) { return failure(std::string(property.label) + "-scalar", status); }
    }
    // ProjectSize/count1 is first. Four valid slots safely reveal the old
    // two-slot write, then return before any negative scalar index is reached.
    const int counts[] = {1, 0, -1, dimension + 1, dimension};
    const int cases = dimension == 2 ? 5 : 4;
    for (int query = 0; query < cases; ++query) {
      const int count = counts[query];
      const std::array<double, 4> untouched{{-8192.25, -16384.5, -32768.75, -65536.125}};
      auto values = untouched;
      auto expectedValues = untouched;
      const bool validCount = count >= 0 && count <= dimension;
      if (validCount) {
        for (int component = 0; component < count; ++component) { expectedValues[component + 1] = property.values[component]; }
      }
      ++attempted;
      status = gPropHost->propGetDoubleN(effect, property.name, count, values.data() + 1);
      const auto expectedStatus = validCount ? kOfxStatOK : kOfxStatErrBadIndex;
      const auto point = std::string(property.label) + "-count" + std::to_string(count);
      if (status != expectedStatus) { return failure(point + "-status", status); }
      if (values != expectedValues) { return failure(point + "-write", status); }
      ++accepted;
    }
  }
  describeActionReceipt("effect-double-count", "bulk", attempted, accepted, kOfxStatOK);
  attempted = accepted = 0;
  // Only the complete safe bulk phase admits these scalar boundary checks.
  // The old hook would index its local ProjectSize/Offset/Extent array at -1.
  for (const auto& property : properties) {
    for (int component : {-1, property.dimension}) {
      const std::array<double, 3> untouched{{-8192.25, -16384.5, -32768.75}};
      auto values = untouched;
      ++attempted;
      status = gPropHost->propGetDouble(effect, property.name, component, values.data() + 1);
      if (status != kOfxStatErrBadIndex || values != untouched) {
        return failure(std::string(property.label) + "-index" + std::to_string(component), status);
      }
      ++accepted;
    }
  }
  describeActionReceipt("effect-double-count", "scalar", attempted, accepted, kOfxStatOK);
  return true;
}

// Exercise all four real raw types, then the existing Clip String GetHook.
// Negative counts are a host admission rule; positive raw overdimension retains
// the existing clamp. Every output slot and pointer canary is valid storage.
bool rawPropertyQueryCounts(const void* handle, OfxPropertySetHandle in) {
  unsigned attempted = 0, accepted = 0;
  const auto failure = [&](const std::string& point, OfxStatus status) {
    describeActionReceipt("raw-property-count", point.c_str(), attempted, accepted, status);
    return false;
  };
  OfxImageClipHandle source = nullptr;
  OfxPropertySetHandle image = nullptr;
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, kOfxImageEffectSimpleSourceClipName,
                                &source, nullptr) != kOfxStatOK || !source ||
      gEffectHost->clipGetImage(source, time, nullptr, &image) != kOfxStatOK || !image) {
    return failure("image-handle", kOfxStatFailed);
  }
  const auto checkImage = [&]() {
    int dimension = 0;
    auto status = gPropHost->propGetDimension(image, kOfxImagePropBounds, &dimension);
    if (status != kOfxStatOK || dimension != 4) { return failure("ImageBounds-dimension", status); }
    const int bounds[] = {0, 0, 3, 5};
    for (int count : {-1, 0, 1, 2, 3, 4, 5}) {
      const std::array<int, 7> untouched{{-8192, -16384, -32768, -65536, -131072, -262144, -524288}};
      auto values = untouched;
      auto expected = untouched;
      if (count > 0) {
        for (int component = 0; component < std::min(count, 4); ++component) { expected[component + 1] = bounds[component]; }
      }
      ++attempted;
      status = gPropHost->propGetIntN(image, kOfxImagePropBounds, count, values.data() + 1);
      const auto point = "ImageBounds-count" + std::to_string(count);
      // First safe RED: the old negative-count clamp writes four valid slots.
      // The outer scope always releases this Image before returning failure.
      if (values != expected) { return failure(point + "-write", status); }
      if (status != (count < 0 ? kOfxStatErrBadIndex : kOfxStatOK)) { return failure(point + "-status", status); }
      ++accepted;
    }
    status = gPropHost->propGetDimension(image, kOfxImagePropPixelAspectRatio, &dimension);
    if (status != kOfxStatOK || dimension != 1) { return failure("ImagePAR-dimension", status); }
    for (int count : {-1, 0, 1, 2}) {
      const std::array<double, 4> untouched{{-8192.25, -16384.5, -32768.75, -65536.125}};
      auto values = untouched;
      auto expected = untouched;
      if (count > 0) { expected[1] = 2.0; }
      ++attempted;
      status = gPropHost->propGetDoubleN(image, kOfxImagePropPixelAspectRatio, count, values.data() + 1);
      if (values != expected || status != (count < 0 ? kOfxStatErrBadIndex : kOfxStatOK)) {
        return failure("ImagePAR-count" + std::to_string(count), status);
      }
      ++accepted;
    }
    void* data = nullptr;
    status = gPropHost->propGetDimension(image, kOfxImagePropData, &dimension);
    if (status != kOfxStatOK || dimension != 1 ||
        gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) != kOfxStatOK || !data) {
      return failure("ImageData-scalar", status);
    }
    for (int count : {-1, 0, 1, 2}) {
      std::array<int, 4> storage{{11, 22, 33, 44}};
      const auto originalStorage = storage;
      const std::array<void*, 4> untouched{{&storage[0], &storage[1], &storage[2], &storage[3]}};
      auto values = untouched;
      auto expected = untouched;
      if (count > 0) { expected[1] = data; }
      ++attempted;
      status = gPropHost->propGetPointerN(image, kOfxImagePropData, count, values.data() + 1);
      if (values != expected || storage != originalStorage ||
          status != (count < 0 ? kOfxStatErrBadIndex : kOfxStatOK)) {
        return failure("ImageData-count" + std::to_string(count), status);
      }
      ++accepted;
    }
    // Handle/name/type checks retain priority over the shared count admission.
    const std::array<int, 4> ints{{-11, -22, -33, -44}};
    auto intValues = ints;
    ++attempted;
    status = gPropHost->propGetIntN(nullptr, kOfxImagePropBounds, -1, intValues.data() + 1);
    if (status != kOfxStatErrBadHandle || intValues != ints) { return failure("null-handle-priority", status); }
    ++accepted;
    ++attempted;
    status = gPropHost->propGetIntN(image, "MondrianMissingRawCountProperty", -1, intValues.data() + 1);
    if (status != kOfxStatErrUnknown || intValues != ints) { return failure("name-priority", status); }
    ++accepted;
    const std::array<double, 4> doubles{{-1.25, -2.5, -3.75, -5.0}};
    auto doubleValues = doubles;
    ++attempted;
    status = gPropHost->propGetDoubleN(image, kOfxImagePropBounds, -1, doubleValues.data() + 1);
    if (status != kOfxStatErrUnknown || doubleValues != doubles) { return failure("type-priority", status); }
    ++accepted;
    return true;
  };
  bool imageValid = false;
  try { imageValid = checkImage(); }
  catch (...) {
    gEffectHost->clipReleaseImage(image);
    throw;
  }
  const auto released = gEffectHost->clipReleaseImage(image);
  if (released != kOfxStatOK) { return failure("image-release", released); }
  if (!imageValid) { return false; }
  describeActionReceipt("raw-property-count", "image", attempted, accepted, kOfxStatOK);
  attempted = accepted = 0;
  const auto checkStrings = [&](OfxPropertySetHandle set, const char* name,
                                const std::string& label, const char* expectedValue,
                                OfxStatus overdimensionStatus) {
    int dimension = 0;
    char* scalar = nullptr;
    auto status = gPropHost->propGetDimension(set, name, &dimension);
    if (status != kOfxStatOK || dimension != 1 ||
        gPropHost->propGetString(set, name, 0, &scalar) != kOfxStatOK || !scalar ||
        std::strcmp(scalar, expectedValue) != 0) { return failure(label + "-scalar", status); }
    for (int count : {-1, 0, 1, 2}) {
      char a[] = "guard-a", b[] = "guard-b", c[] = "guard-c", d[] = "guard-d";
      const std::array<char*, 4> untouched{{a, b, c, d}};
      auto values = untouched;
      const auto expectedStatus = count < 0 ? kOfxStatErrBadIndex
          : count == 2 ? overdimensionStatus : kOfxStatOK;
      const bool writes = count > 0 && expectedStatus == kOfxStatOK;
      ++attempted;
      status = gPropHost->propGetStringN(set, name, count, values.data() + 1);
      const bool valuesValid = writes
          ? values[0] == a && values[2] == c && values[3] == d && values[1] && std::strcmp(values[1], expectedValue) == 0
          : values == untouched;
      if (status != expectedStatus || !valuesValid || std::strcmp(a, "guard-a") ||
          std::strcmp(b, "guard-b") || std::strcmp(c, "guard-c") || std::strcmp(d, "guard-d")) {
        return failure(label + "-count" + std::to_string(count), status);
      }
      ++accepted;
    }
    return true;
  };
  OfxParamSetHandle parameters = nullptr;
  OfxParamHandle scale = nullptr;
  OfxPropertySetHandle label = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) != kOfxStatOK ||
      gParamHost->paramGetHandle(parameters, "scale", &scale, nullptr) != kOfxStatOK || !scale ||
      gParamHost->paramGetPropertySet(scale, &label) != kOfxStatOK || !label) {
    return failure("parameter-handle", kOfxStatFailed);
  }
  if (!checkStrings(label, kOfxPropLabel, "ParamLabel", "scale", kOfxStatOK)) { return false; }
  for (const char* name : {kOfxImageEffectSimpleSourceClipName, kOfxImageEffectOutputClipName}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle properties = nullptr;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, &properties) != kOfxStatOK ||
        !clip || !properties) { return failure("clip-handle", kOfxStatFailed); }
    // Negative count now has the generic BadIndex result; count2 retains the
    // existing hook Value refusal, distinct from the raw String clamp above.
    if (!checkStrings(properties, kOfxImageEffectPropComponents, name,
                      kOfxImageComponentRGBA, kOfxStatErrValue)) { return false; }
  }
  describeActionReceipt("raw-property-count", "strings", attempted, accepted, kOfxStatOK);
  return true;
}

// Fixed-size String properties and the existing variable PageChild property.
// Empty Icon defaults are valid unset icons; this checks dimension-two storage,
// not GUI icon loading. The first scalar boundary check is the safe RED.
bool fixedPropertySetCounts(const void* handle) {
  unsigned attempted = 0, accepted = 0;
  const auto failure = [&](const std::string& point, OfxStatus status) {
    describeActionReceipt("fixed-property-set", point.c_str(), attempted, accepted, status);
    return false;
  };
  OfxParamSetHandle parameters = nullptr;
  OfxParamHandle scale = nullptr;
  OfxPropertySetHandle properties = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) != kOfxStatOK ||
      gParamHost->paramGetHandle(parameters, "scale", &scale, nullptr) != kOfxStatOK || !scale ||
      gParamHost->paramGetPropertySet(scale, &properties) != kOfxStatOK || !properties) {
    return failure("parameter-handle", kOfxStatFailed);
  }
  const auto hasStrings = [&](OfxPropertySetHandle set, const char* name,
                              const char* const* values, int count) {
    int dimension = -1;
    if (gPropHost->propGetDimension(set, name, &dimension) != kOfxStatOK || dimension != count) { return false; }
    for (int component = 0; component < count; ++component) {
      char* actual = nullptr;
      if (gPropHost->propGetString(set, name, component, &actual) != kOfxStatOK ||
          !actual || std::strcmp(actual, values[component]) != 0) { return false; }
    }
    return true;
  };
  const char* originalLabel[] = {"scale"};
  const char* updatedLabel[] = {"setter-label"};
  const char* prefixLabel[] = {"prefix-label"};
  const char* emptyIcons[] = {"", ""};
  const char* threeIcons[] = {"", "", ""};
  if (!hasStrings(properties, kOfxPropLabel, originalLabel, 1) ||
      !hasStrings(properties, kOfxPropIcon, emptyIcons, 2)) { return failure("initial-fixed-state", kOfxStatFailed); }
  const auto scalar = [&](const char* name, const char* label, int index, const char* value,
                          OfxStatus expectedStatus, const char* const* expected, int dimension) {
    ++attempted;
    const auto status = gPropHost->propSetString(properties, name, index, value);
    if (status != expectedStatus) { return failure(std::string(label) + "-index" + std::to_string(index) + "-status", status); }
    if (!hasStrings(properties, name, expected, dimension)) { return failure(std::string(label) + "-scalar-state", status); }
    ++accepted;
    return true;
  };
  const auto bulk = [&](OfxPropertySetHandle set, const char* name, const char* label, int count,
                        const char* const* values, OfxStatus expectedStatus,
                        const char* const* expected, int dimension) {
    ++attempted;
    const auto status = gPropHost->propSetStringN(set, name, count, values);
    if (status != expectedStatus) { return failure(std::string(label) + "-count" + std::to_string(count) + "-status", status); }
    if (!hasStrings(set, name, expected, dimension)) { return failure(std::string(label) + "-bulk-state", status); }
    ++accepted;
    return true;
  };
  // The old setter accepts index == dimension and grows its vector. No output
  // allocation is indexed by the test, and failure returns before zero-count.
  if (!scalar(kOfxPropLabel, "ParamLabel", 1, "outside", kOfxStatErrBadIndex, originalLabel, 1) ||
      !scalar(kOfxPropLabel, "ParamLabel", -1, "outside", kOfxStatErrBadIndex, originalLabel, 1) ||
      !scalar(kOfxPropLabel, "ParamLabel", 0, updatedLabel[0], kOfxStatOK, updatedLabel, 1) ||
      !scalar(kOfxPropLabel, "ParamLabel", 0, originalLabel[0], kOfxStatOK, originalLabel, 1)) { return false; }
  const char* oversizedLabel[] = {"outside", "outside"};
  if (!bulk(properties, kOfxPropLabel, "ParamLabel", -1, originalLabel, kOfxStatErrBadIndex, originalLabel, 1) ||
      !bulk(properties, kOfxPropLabel, "ParamLabel", 0, originalLabel, kOfxStatOK, originalLabel, 1) ||
      !bulk(properties, kOfxPropLabel, "ParamLabel", 1, prefixLabel, kOfxStatOK, prefixLabel, 1) ||
      !bulk(properties, kOfxPropLabel, "ParamLabel", 2, oversizedLabel, kOfxStatErrBadIndex, prefixLabel, 1) ||
      !bulk(properties, kOfxPropLabel, "ParamLabel", 1, originalLabel, kOfxStatOK, originalLabel, 1)) { return false; }
  // A one-value prefix and zero leave the real second Icon slot addressable,
  // even though both unset-icon values are empty strings.
  if (!bulk(properties, kOfxPropIcon, "ParamIcon", 2, emptyIcons, kOfxStatOK, emptyIcons, 2) ||
      !bulk(properties, kOfxPropIcon, "ParamIcon", 1, emptyIcons, kOfxStatOK, emptyIcons, 2) ||
      !bulk(properties, kOfxPropIcon, "ParamIcon", 0, emptyIcons, kOfxStatOK, emptyIcons, 2) ||
      !bulk(properties, kOfxPropIcon, "ParamIcon", 3, threeIcons, kOfxStatErrBadIndex, emptyIcons, 2) ||
      !bulk(properties, kOfxPropIcon, "ParamIcon", -1, emptyIcons, kOfxStatErrBadIndex, emptyIcons, 2) ||
      !scalar(kOfxPropIcon, "ParamIcon", 2, "", kOfxStatErrBadIndex, emptyIcons, 2) ||
      !scalar(kOfxPropIcon, "ParamIcon", 1, "", kOfxStatOK, emptyIcons, 2)) { return false; }
  const char* originalType[] = {kOfxParamTypeDouble};
  const auto priority = [&](const char* point, OfxStatus status, OfxStatus expectedStatus) {
    ++attempted;
    if (status != expectedStatus || !hasStrings(properties, kOfxPropLabel, originalLabel, 1) ||
        !hasStrings(properties, kOfxParamPropType, originalType, 1)) { return failure(point, status); }
    ++accepted;
    return true;
  };
  // Existing handle/name/type/readonly refusals precede index/count admission.
  if (!priority("scalar-handle-priority", gPropHost->propSetString(nullptr, kOfxPropLabel, 1, "outside"), kOfxStatErrBadHandle) ||
      !priority("scalar-name-priority", gPropHost->propSetString(properties, "MondrianMissingFixedSetProperty", 1, "outside"), kOfxStatErrUnknown) ||
      !priority("scalar-type-priority", gPropHost->propSetInt(properties, kOfxPropLabel, 1, 7), kOfxStatErrUnknown) ||
      !priority("scalar-readonly-priority", gPropHost->propSetString(properties, kOfxParamPropType, 1, "outside"), kOfxStatErrValue) ||
      !priority("bulk-handle-priority", gPropHost->propSetStringN(nullptr, kOfxPropLabel, -1, originalLabel), kOfxStatErrBadHandle) ||
      !priority("bulk-name-priority", gPropHost->propSetStringN(properties, "MondrianMissingFixedSetProperty", -1, originalLabel), kOfxStatErrUnknown)) { return false; }
  const int integer = 7;
  if (!priority("bulk-type-priority", gPropHost->propSetIntN(properties, kOfxPropLabel, -1, &integer), kOfxStatErrUnknown) ||
      !priority("bulk-readonly-priority", gPropHost->propSetStringN(properties, kOfxParamPropType, -1, originalLabel), kOfxStatErrValue)) { return false; }
  describeActionReceipt("fixed-property-set", "fixed", attempted, accepted, kOfxStatOK);
  attempted = accepted = 0;
  OfxParamHandle page = nullptr;
  OfxPropertySetHandle pageProperties = nullptr;
  if (gParamHost->paramGetHandle(parameters, "Main", &page, nullptr) != kOfxStatOK || !page ||
      gParamHost->paramGetPropertySet(page, &pageProperties) != kOfxStatOK || !pageProperties) {
    return failure("page-handle", kOfxStatFailed);
  }
  const char* children[] = {"scale", "scaleComponents", "scaleR", "scaleG", "scaleB", "scaleA"};
  if (!hasStrings(pageProperties, kOfxParamPropPageChild, children, 6)) { return failure("initial-variable-state", kOfxStatFailed); }
  // Variable nonnegative counts retain exact resize semantics. Restore all
  // original child names before Basic renders; no GUI/page refresh is tested.
  if (!bulk(pageProperties, kOfxParamPropPageChild, "PageChild", -1, children, kOfxStatErrBadIndex, children, 6) ||
      !bulk(pageProperties, kOfxParamPropPageChild, "PageChild", 3, children, kOfxStatOK, children, 3) ||
      !bulk(pageProperties, kOfxParamPropPageChild, "PageChild", 1, children, kOfxStatOK, children, 1) ||
      !bulk(pageProperties, kOfxParamPropPageChild, "PageChild", 0, children, kOfxStatOK, children, 0)) { return false; }
  for (int index : {0, 1}) {
    ++attempted;
    const auto status = gPropHost->propSetString(pageProperties, kOfxParamPropPageChild, index, children[index]);
    if (status != kOfxStatOK || !hasStrings(pageProperties, kOfxParamPropPageChild, children, index + 1)) {
      return failure("PageChild-grow", status);
    }
    ++accepted;
  }
  if (!bulk(pageProperties, kOfxParamPropPageChild, "PageChild", 6, children, kOfxStatOK, children, 6)) { return false; }
  ++attempted;
  const auto negativeIndex = gPropHost->propSetString(pageProperties, kOfxParamPropPageChild, -1, "outside");
  if (negativeIndex != kOfxStatErrBadIndex || !hasStrings(pageProperties, kOfxParamPropPageChild, children, 6)) {
    return failure("PageChild-negative-index", negativeIndex);
  }
  ++accepted;
  describeActionReceipt("fixed-property-set", "variable", attempted, accepted, kOfxStatOK);
  return true;
}

// Fixed-canvas oracle only: time selects independent output, never invocation
// history. Rust checks separate literal tables in top-down storage order.
OfxStatus fixedCanvasPartialOutput(const void* handle, OfxPropertySetHandle in) {
  OfxPropertySetHandle sourceImage = nullptr, outputImage = nullptr, repeatedImage = nullptr;
  struct View { void* data = nullptr; int rowBytes = 0; } source, output, repeated;
  unsigned sourceAttempts = 0, sourceAccepted = 0, outputAttempts = 0, outputAccepted = 0;
  int phase = -1;
  const bool valid = [&]() {
    double time = -1.0, renderScale[2]{};
    if (!honestHostCapabilities(gHost) || !canonicalProgressiveContract(handle, in) ||
        gPropHost->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, renderScale) != kOfxStatOK ||
        renderScale[0] != 1.0 || renderScale[1] != 1.0 ||
        gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
        (time != 0.0 && time != 1.0 && time != 2.0)) { return false; }
    phase = static_cast<int>(time);
    OfxImageClipHandle clips[2]{};
    for (int index = 0; index < 2; ++index) {
      OfxPropertySetHandle properties = nullptr;
      OfxRectD rod{};
      char* association = nullptr;
      if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle,
              index == 0 ? "Source" : "Output", &clips[index], &properties) != kOfxStatOK ||
          gEffectHost->clipGetRegionOfDefinition(clips[index], time, &rod) != kOfxStatOK ||
          rod.x1 != 0.0 || rod.y1 != 0.0 || rod.x2 != 6.0 || rod.y2 != 5.0 ||
          gPropHost->propGetString(properties, kOfxImageEffectPropPreMultiplication,
              0, &association) != kOfxStatOK || !association ||
          std::strcmp(association, kOfxImageUnPreMultiplied) != 0) { return false; }
    }
    const auto fetch = [&](OfxImageClipHandle clip, OfxPropertySetHandle& image,
                           View& view, unsigned& attempts, unsigned& accepted) {
      ++attempts;
      if (gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK || !image) { return false; }
      ++accepted;
      int bounds[4]{}, rod[4]{};
      double par = 0.0, imageScale[2]{};
      char *depth = nullptr, *components = nullptr, *association = nullptr, *field = nullptr;
      if (gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) != kOfxStatOK ||
          gPropHost->propGetIntN(image, kOfxImagePropRegionOfDefinition, 4, rod) != kOfxStatOK ||
          gPropHost->propGetDouble(image, kOfxImagePropPixelAspectRatio, 0, &par) != kOfxStatOK || par != 2.0 ||
          gPropHost->propGetDoubleN(image, kOfxImageEffectPropRenderScale, 2, imageScale) != kOfxStatOK ||
          imageScale[0] != 1.0 || imageScale[1] != 1.0 ||
          gPropHost->propGetPointer(image, kOfxImagePropData, 0, &view.data) != kOfxStatOK || !view.data ||
          gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &view.rowBytes) != kOfxStatOK ||
          view.rowBytes != -static_cast<int>(3 * sizeof(OfxRGBAColourF)) ||
          reinterpret_cast<std::uintptr_t>(view.data) % alignof(OfxRGBAColourF) != 0 ||
          gPropHost->propGetString(image, kOfxImageEffectPropPixelDepth, 0, &depth) != kOfxStatOK ||
          !depth || std::strcmp(depth, kOfxBitDepthFloat) != 0 ||
          gPropHost->propGetString(image, kOfxImageEffectPropComponents, 0, &components) != kOfxStatOK ||
          !components || std::strcmp(components, kOfxImageComponentRGBA) != 0 ||
          gPropHost->propGetString(image, kOfxImageEffectPropPreMultiplication, 0, &association) != kOfxStatOK ||
          !association || std::strcmp(association, kOfxImageUnPreMultiplied) != 0 ||
          gPropHost->propGetString(image, kOfxImagePropField, 0, &field) != kOfxStatOK ||
          !field || std::strcmp(field, kOfxImageFieldNone) != 0) { return false; }
      const int expected[4] = {0, 0, 3, 5};
      for (int index = 0; index < 4; ++index) {
        if (bounds[index] != expected[index] || rod[index] != expected[index]) { return false; }
      }
      return true;
    };
    if (!fetch(clips[0], sourceImage, source, sourceAttempts, sourceAccepted) ||
        !fetch(clips[1], outputImage, output, outputAttempts, outputAccepted)) { return false; }
    const auto pixel = [](const View& view, int x, int y) -> OfxRGBAColourF& {
      return reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(view.data) + y * view.rowBytes)[x];
    };
    const auto expected = [&](int x, int y) {
      if (phase == 0) {
        return OfxRGBAColourF{-0.5f + x / 8.0f + y / 16.0f,
            2.0f + x / 4.0f + y / 8.0f, 0.25f + x / 16.0f - y / 32.0f, 0.5f};
      }
      if (phase == 1 && x >= 1 && y >= 1 && y < 3) {
        return OfxRGBAColourF{1.5f + x / 8.0f, -0.25f - y / 16.0f,
            0.5f + x / 32.0f + y / 64.0f, 0.25f};
      }
      return OfxRGBAColourF{0, 0, 0, 0};
    };
    for (int y = 0; y < 5; ++y) {
      for (int x = 0; x < 3; ++x) {
        if (phase == 0 || (phase == 1 && x >= 1 && y >= 1 && y < 3)) {
          pixel(output, x, y) = expected(x, y);
        }
      }
    }
    // A second image fetch must not clear pixels already written this action.
    // Phase two really fetches/releases Output but never writes a pixel.
    if (phase != 2 &&
        !fetch(clips[1], repeatedImage, repeated, outputAttempts, outputAccepted)) { return false; }
    const View& observed = phase == 2 ? output : repeated;
    for (int y = 0; y < 5; ++y) {
      for (int x = 0; x < 3; ++x) {
        const auto actual = pixel(observed, x, y);
        const auto wanted = expected(x, y);
        if (actual.r != wanted.r || actual.g != wanted.g ||
            actual.b != wanted.b || actual.a != wanted.a) { return false; }
      }
    }
    return true;
  }();
  bool released = true;
  for (auto image : {repeatedImage, outputImage, sourceImage}) {
    if (image && gEffectHost->clipReleaseImage(image) != kOfxStatOK) { released = false; }
  }
  const auto status = valid && released ? kOfxStatOK : kOfxStatFailed;
  const char* names[] = {"fixed-canvas-0", "fixed-canvas-1", "fixed-canvas-2"};
  const char* name = phase >= 0 ? names[phase] : "fixed-canvas-invalid";
  describeActionReceipt(name, "source-fetch", sourceAttempts, sourceAccepted, status);
  describeActionReceipt(name, "output-fetch", outputAttempts, outputAccepted, status);
  return status;
}

bool auxTransientMessages(void* handle) {
  const auto* v1 = static_cast<const OfxMessageSuiteV1*>(gHost->fetchSuite(gHost->host, kOfxMessageSuite, 1));
  const auto* v2 = auxMessageSuite();
  if (!v1 || !v2) { return false; }
  unsigned attempted = 0, accepted = 0;
  const auto finish = [&](bool result) {
    describeActionReceipt("transient", "batch", attempted, accepted);
    return result;
  };
  for (const char* type : {kOfxMessageMessage, kOfxMessageWarning, kOfxMessageLog}) {
    const auto first = v1->message(handle, type, nullptr, "%s %d %.3f", u8"说明🙂", 7, 1.25);
    ++attempted;
    accepted += first == kOfxStatOK;
    if (first != kOfxStatOK) { return finish(false); }
    const auto second = v2->message(handle, type, "", "%s", u8"第二条通知✓");
    ++attempted;
    accepted += second == kOfxStatOK;
    if (second != kOfxStatOK) { return finish(false); }
  }
  return finish(true);
}

bool auxQuestionRefusal(void* handle) {
  const auto* messages = auxMessageSuite();
  OfxPropertySetHandle properties = nullptr;
  int interactive = 1;
  return messages && gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &properties) == kOfxStatOK &&
      gPropHost->propGetInt(properties, kOfxPropIsInteractive, 0, &interactive) == kOfxStatOK && interactive == 0 &&
      messages->message(handle, kOfxMessageQuestion, "noninteractive.question", "%s", "Continue?") == kOfxStatFailed;
}
bool auxInvalidHandles(void* descriptor) {
  const auto* messages = auxMessageSuite();
  const auto* progress = auxProgressSuite();
  const auto* timeline = auxTimelineSuite();
  if (!messages || !progress || !timeline) { return false; }
  OfxParamSetHandle parameters = nullptr;
  if (gEffectHost->getParamSet((OfxImageEffectHandle)descriptor, &parameters) != kOfxStatOK || !parameters) { return false; }
  // A real descriptor is a valid transient target and an invalid persistent,
  // Progress/Timeline instance target. A real ParameterSet is another live
  // object; neither it nor a rubbish token may be dereferenced as an Instance.
  for (void* handle : std::array<void*, 4>{nullptr, descriptor, static_cast<void*>(parameters), reinterpret_cast<void*>(uintptr_t(1))}) {
    double time = 31.0, first = 41.0, last = 59.0;
    if (messages->setPersistentMessage(handle, kOfxMessageWarning, nullptr, "%s", "not an instance") != kOfxStatErrBadHandle ||
        messages->clearPersistentMessage(handle) != kOfxStatErrBadHandle ||
        progress->progressStart(handle, "not an instance", nullptr) != kOfxStatErrBadHandle ||
        progress->progressUpdate(handle, 0.5) != kOfxStatErrBadHandle ||
        progress->progressEnd(handle) != kOfxStatErrBadHandle ||
        timeline->getTime(handle, &time) != kOfxStatErrBadHandle || time != 31.0 ||
        timeline->getTimeBounds(handle, &first, &last) != kOfxStatErrBadHandle || first != 41.0 || last != 59.0 ||
        timeline->gotoTime(handle, 0.0) != kOfxStatErrBadHandle) { return false; }
  }
  return true;
}

bool auxPersistentWarning(void* handle) {
  const auto* messages = auxMessageSuite();
  return messages &&
      messages->setPersistentMessage(handle, kOfxMessageWarning, nullptr, "%s", u8"可继续的警告🙂") == kOfxStatOK &&
      messages->clearPersistentMessage(handle) == kOfxStatOK &&
      messages->setPersistentMessage(handle, kOfxMessageMessage, "information", "%s", "Information continues") == kOfxStatOK &&
      messages->clearPersistentMessage(handle) == kOfxStatOK;
}
bool auxDestroyTarget(void* handle) {
  const auto* messages = auxMessageSuite();
  if (!messages) { return false; }
  // DestroyInstance is a legal actual instance action. A bounded consumer may
  // refuse posting during teardown; it may not treat the still-live handle as
  // rubbish or call a destroyed Filter virtual object.
  const auto status = messages->message(handle, kOfxMessageMessage, nullptr, "%s", "DestroyInstance callback");
  return status == kOfxStatOK || status == kOfxStatFailed;
}
bool auxiliaryErrorPending = false;
int auxiliaryErrorRenderCount = 0;
bool auxiliaryScale(void* handle, double& value) {
  OfxParamSetHandle parameters = nullptr;
  OfxParamHandle scale = nullptr;
  return gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) == kOfxStatOK &&
      gParamHost->paramGetHandle(parameters, "scale", &scale, nullptr) == kOfxStatOK &&
      gParamHost->paramGetValue(scale, &value) == kOfxStatOK;
}
bool auxPersistentError(void* handle, const std::string& action, OfxPropertySetHandle arguments) {
  const auto* messages = auxMessageSuite();
  if (!messages) { return false; }
  if (action == kOfxActionCreateInstance) {
    auxiliaryErrorRenderCount = 0;
    double value = 0.0;
    if (!auxiliaryScale(handle, value)) { return false; }
    // A genuinely new owner prepared from repaired author state is already
    // valid. It does not fabricate a clear of an evicted owner's private Error.
    if (value == 2.0) { auxiliaryErrorPending = false; return true; }
    auxiliaryErrorPending = true;
    return messages->setPersistentMessage(handle, kOfxMessageError, "user.repair", "%s", "Change scale to recover") == kOfxStatOK;
  }
  if (action == kOfxActionInstanceChanged) {
    char* name = nullptr;
    char* type = nullptr;
    if (gPropHost->propGetString(arguments, kOfxPropType, 0, &type) != kOfxStatOK || !type ||
        std::string(type) != kOfxTypeParameter) { return true; }
    if (gPropHost->propGetString(arguments, kOfxPropName, 0, &name) != kOfxStatOK || !name ||
        std::string(name) != "scale") { return true; }
    double value = 0.0;
    if (!auxiliaryScale(handle, value)) { return false; }
    if (value == 2.0) {
      if (messages->clearPersistentMessage(handle) != kOfxStatOK) { return false; }
      auxiliaryErrorPending = false;
    }
  }
  return true;
}
bool auxProgressLifetime(void* handle) {
  const auto* v1 = static_cast<const OfxProgressSuiteV1*>(gHost->fetchSuite(gHost->host, kOfxProgressSuite, 1));
  const auto* v2 = auxProgressSuite();
  if (!v1 || !v2) { return false; }
  if (v2->progressUpdate(handle, 0.0) != kOfxStatErrBadHandle ||
      v2->progressEnd(handle) != kOfxStatErrBadHandle ||
      v1->progressStart(handle, u8"分析🙂") != kOfxStatOK ||
      v2->progressStart(handle, "already active", nullptr) != kOfxStatFailed) { return false; }
  for (double value : {0.0, 0.5, 1.0}) {
    if (v2->progressUpdate(handle, value) != kOfxStatOK) { return false; }
  }
  for (double value : {-0.125, 1.125, std::numeric_limits<double>::infinity(), std::numeric_limits<double>::quiet_NaN()}) {
    if (v1->progressUpdate(handle, value) != kOfxStatErrValue) { return false; }
  }
  return v1->progressEnd(handle) == kOfxStatOK &&
      v2->progressUpdate(handle, 0.5) == kOfxStatErrBadHandle &&
      v2->progressEnd(handle) == kOfxStatErrBadHandle &&
      v2->progressStart(handle, "second task", "optional.progress.id") == kOfxStatOK &&
      v2->progressEnd(handle) == kOfxStatOK;
}
bool auxTimelineReadAndRefusal(void* handle, OfxPropertySetHandle arguments) {
  const auto* timeline = auxTimelineSuite();
  double time = 0.0, expected = 0.0, first = 0.0, last = 0.0;
  if (!timeline || gPropHost->propGetDouble(arguments, kOfxPropTime, 0, &expected) != kOfxStatOK ||
      timeline->getTime(handle, &time) != kOfxStatOK || time != expected ||
      timeline->getTimeBounds(handle, &first, &last) != kOfxStatOK || first != 0.0 || last != 100.0 ||
      timeline->gotoTime(handle, std::numeric_limits<double>::quiet_NaN()) != kOfxStatErrValue ||
      timeline->gotoTime(handle, std::numeric_limits<double>::infinity()) != kOfxStatErrValue ||
      timeline->gotoTime(handle, time + 1.0) != kOfxStatFailed) { return false; }
  double unchanged = 0.0;
  return timeline->getTime(handle, &unchanged) == kOfxStatOK && unchanged == expected &&
      timeline->getTime(handle, nullptr) == kOfxStatErrValue &&
      timeline->getTimeBounds(handle, nullptr, &last) == kOfxStatErrValue &&
      timeline->getTimeBounds(handle, &first, nullptr) == kOfxStatErrValue;
}

// Independent observation of a real in-flight native abort callback. The
// supervisor requests cancellation only after the first complete receipt.
bool cooperativeReceipt(const void* handle, OfxPropertySetHandle in, const char* environment) {
  const char* path = std::getenv(environment);
  double time = 0.0;
  OfxImageClipHandle source = nullptr;
  OfxPropertySetHandle image = nullptr;
  if (!path || !*path ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(source, time, nullptr, &image) != kOfxStatOK) { return false; }
  char* identifier = nullptr;
  bool valid = gPropHost->propGetString(image, kOfxImagePropUniqueIdentifier, 0, &identifier) == kOfxStatOK && identifier;
  if (valid) {
    std::ofstream output(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
#ifdef _WIN32
    const auto process = _getpid();
#else
    const auto process = getpid();
#endif
    output << process << '\t' << identifier << '\n';
    output.flush();
    valid = process > 0 && output.good();
  }
  const auto released = gEffectHost->clipReleaseImage(image);
  return released == kOfxStatOK && valid;
}
OfxStatus cooperativeProgressRender(const void* handle, OfxPropertySetHandle in) {
  const auto* progress = static_cast<const OfxProgressSuiteV2*>(gHost->fetchSuite(gHost->host, kOfxProgressSuite, 2));
  const char* release = std::getenv("MONDRIAN_OPENFX_COOPERATIVE_RELEASE");
  if (!progress || !release || !*release ||
      !cooperativeReceipt(handle, in, "MONDRIAN_OPENFX_COOPERATIVE_STARTED") ||
      progress->progressStart(const_cast<void*>(handle), "Live native render", "live-native") != kOfxStatOK ||
      progress->progressUpdate(const_cast<void*>(handle), 0.375) != kOfxStatOK) { return kOfxStatFailed; }
  while (!std::filesystem::exists(std::filesystem::u8path(release))) {
    if (gEffectHost->abort((OfxImageEffectHandle)handle)) {
      if (std::getenv("MONDRIAN_OPENFX_COOPERATIVE_ABORTED")) {
        cooperativeReceipt(handle, in, "MONDRIAN_OPENFX_COOPERATIVE_ABORTED");
      }
      return kOfxStatFailed;
    }
    std::this_thread::yield();
  }
  // Only the actual parent live observation releases this in-flight action.
  // No timeout/sleep automatically completes it, and no output is fabricated.
  return progress->progressEnd(const_cast<void*>(handle));
}

bool observeRenderConcurrency(OfxImageEffectHandle handle, OfxPropertySetHandle in) {
  const char* directory = std::getenv("MONDRIAN_OPENFX_RENDER_CONCURRENCY_DIR");
  double time = 0.0;
  if (!directory || !*directory ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) {
    return false;
  }
  const auto root = std::filesystem::u8path(directory);
  if (time == 0.0) {
    std::ofstream entered(root / "first-entered");
    entered.close();
    if (!entered) { return false; }
    const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(20);
    while (!std::filesystem::exists(root / "release-first")) {
      if (gEffectHost->abort(handle) || std::chrono::steady_clock::now() >= deadline) {
        return false;
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(2));
    }
  } else if (std::filesystem::exists(root / "first-entered") &&
             !std::filesystem::exists(root / "release-first")) {
    std::ofstream overlap(root / "overlap");
    overlap.close();
    return overlap.good();
  }
  return true;
}

OfxStatus cooperativeAbortRender(const void* handle, OfxPropertySetHandle in) {
  if (!gEffectHost->abort ||
      !cooperativeReceipt(handle, in, "MONDRIAN_OPENFX_COOPERATIVE_STARTED")) { return kOfxStatFailed; }
  const auto* progress = auxProgressSuite();
  if (!progress || progress->progressStart(const_cast<void*>(handle), "Cancelable native render", "cancel-native") != kOfxStatOK) { return kOfxStatFailed; }
  while (gEffectHost->abort((OfxImageEffectHandle)handle) == 0) {
    const auto status = progress->progressUpdate(const_cast<void*>(handle), 0.25);
    if (status != kOfxStatOK && status != kOfxStatReplyNo) { return kOfxStatFailed; }
    std::this_thread::yield();
  }
  if (progress->progressUpdate(const_cast<void*>(handle), 0.25) != kOfxStatReplyNo ||
      progress->progressEnd(const_cast<void*>(handle)) != kOfxStatOK) { return kOfxStatFailed; }
  if (!cooperativeReceipt(handle, in, "MONDRIAN_OPENFX_COOPERATIVE_ABORTED")) { return kOfxStatFailed; }
  // Rendering genuinely stopped, so no output is supplied. The supervisor's
  // exact current cancellation has precedence over this native failed status.
  return kOfxStatFailed;
}


// Independent actual native action receipts, not host-derived render counts.
bool constructorActionReceipt(const char* environment, const char* stage = nullptr) {
  const char* path = std::getenv(environment);
  if (!path || !*path) { return false; }
  std::ofstream file(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
#ifdef _WIN32
  const auto process = _getpid();
#else
  const auto process = getpid();
#endif
  if (stage) file << stage << ' ';
  file << process << '\n';
  file.flush();
  return process > 0 && file.good();
}

bool blockCatalogCallback(const OfxHost* host) {
  if (!honestHostCapabilities(host) ||
      !constructorActionReceipt("MONDRIAN_OPENFX_CATALOG_NATIVE_STARTED")) {
    return false;
  }
  // The host must terminate this actual callback's isolated native process.
  // No timer or fabricated output completes the callback automatically.
  for (;;) { std::this_thread::sleep_for(std::chrono::milliseconds(5)); }
}

constexpr size_t kOrderedMemoryBytes = 64 * 1024;
constexpr unsigned char kOrderedMemoryWitness = 0xC8;
bool orderedMemoryDestroyed = false;

bool prepareOrderedMemory(const void* handle, ActionState& state) {
  void* bytes = nullptr;
  if (gEffectHost->imageMemoryAlloc((OfxImageEffectHandle)handle, kOrderedMemoryBytes,
                                  &state.orderedMemory) != kOfxStatOK ||
      gEffectHost->imageMemoryLock(state.orderedMemory, &bytes) != kOfxStatOK || !bytes) {
    return false;
  }
  std::memset(bytes, kOrderedMemoryWitness, kOrderedMemoryBytes);
  return gEffectHost->imageMemoryUnlock(state.orderedMemory) == kOfxStatOK;
}

bool observeOrderedMemoryEnd(const void* handle, const ActionState& state) {
  const bool complete = state.renders == state.range[1] - state.range[0] + 1;
  OfxImageMemoryHandle scratch = nullptr;
  const auto status = gEffectHost->imageMemoryAlloc((OfxImageEffectHandle)handle,
      2 * kOrderedMemoryBytes, &scratch);
  const bool allocated = scratch != nullptr;
  const bool freed = !allocated || gEffectHost->imageMemoryFree(scratch) == kOfxStatOK;
  return state.orderedMemory && freed &&
      (complete ? status == kOfxStatOK && allocated : status == kOfxStatErrMemory && !allocated) &&
      constructorActionReceipt("MONDRIAN_OPENFX_ORDERED_MEMORY_RECEIPT",
                               complete ? "end-admitted" : "end-refused");
}

bool releaseOrderedMemory(ActionState& state) {
  const auto memory = state.orderedMemory;
  void* bytes = nullptr;
  if (!memory || gEffectHost->imageMemoryLock(memory, &bytes) != kOfxStatOK || !bytes) {
    return false;
  }
  const auto* data = static_cast<const unsigned char*>(bytes);
  const bool intact = data[0] == kOrderedMemoryWitness &&
      data[kOrderedMemoryBytes - 1] == kOrderedMemoryWitness;
  const auto unlocked = gEffectHost->imageMemoryUnlock(memory);
  const auto freed = gEffectHost->imageMemoryFree(memory);
  state.orderedMemory = nullptr;
  return intact && unlocked == kOfxStatOK && freed == kOfxStatOK;
}

constexpr size_t kGuiIdleMemoryBytes = 256 * 1024;
constexpr unsigned char kGuiIdleMemoryWitness = 0x6D;
struct GenericGuiReceipt {
  int begun = 0, ended = 0, rendered = 0;
  bool open = false;
  OfxImageMemoryHandle memory = nullptr;
};
GenericGuiReceipt genericGuiReceipt;
OfxStatus genericGuiProbe(const std::string& action, const void* handle,
                          OfxPropertySetHandle in, const std::string& selected) {
  const bool metersIdleMemory = selected == "gui_cycle_idle_memory";
  const bool reportsEnd = metersIdleMemory || selected == "gui_cycle";
  if (action == kOfxActionCreateInstance) { genericGuiReceipt = {}; return kOfxStatOK; }
  if (action == kOfxActionDestroyInstance && genericGuiReceipt.memory) {
    const auto status = gEffectHost->imageMemoryFree(genericGuiReceipt.memory);
    genericGuiReceipt.memory = nullptr;
    return status;
  }
  if (action != kOfxActionBeginInstanceEdit && action != kOfxActionEndInstanceEdit &&
      action != kOfxImageEffectActionRender) { return kOfxStatOK; }
  OfxPropertySetHandle properties = nullptr;
  int interactive = -1;
  if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &properties) != kOfxStatOK ||
      gPropHost->propGetInt(properties, kOfxPropIsInteractive, 0, &interactive) != kOfxStatOK) { return kOfxStatFailed; }
  if (action == kOfxActionBeginInstanceEdit) {
    if (interactive != 1 || genericGuiReceipt.open) { return kOfxStatErrValue; }
    genericGuiReceipt.open = true;
    ++genericGuiReceipt.begun;
    return selected == "gui_failed_begin" ? kOfxStatFailed : kOfxStatOK;
  }
  if (action == kOfxActionEndInstanceEdit) {
    if (interactive != 0 || !genericGuiReceipt.open) { return kOfxStatErrValue; }
    genericGuiReceipt.open = false;
    ++genericGuiReceipt.ended;
    if (metersIdleMemory) {
      auto& memory = genericGuiReceipt.memory;
      if (genericGuiReceipt.ended == 1) {
        auto status = gEffectHost->imageMemoryAlloc(
            (OfxImageEffectHandle)handle, kGuiIdleMemoryBytes, &memory);
        if (status != kOfxStatOK) { return status; }
        void* bytes = nullptr;
        status = gEffectHost->imageMemoryLock(memory, &bytes);
        if (status != kOfxStatOK || !bytes) { return kOfxStatErrValue; }
        std::memset(bytes, kGuiIdleMemoryWitness, kGuiIdleMemoryBytes);
        if (gEffectHost->imageMemoryUnlock(memory) != kOfxStatOK) { return kOfxStatErrValue; }
      } else {
        if (!memory || gEffectHost->imageMemoryFree(memory) != kOfxStatOK) {
          return kOfxStatErrValue;
        }
        memory = nullptr;
      }
    }
    if (reportsEnd) {
      const auto* messages = static_cast<const OfxMessageSuiteV2*>(gHost->fetchSuite(gHost->host, kOfxMessageSuite, 2));
      if (!messages || messages->message(const_cast<void*>(handle), kOfxMessageWarning,
          "generic.gui.end", "Actual End %d", genericGuiReceipt.ended) != kOfxStatOK) { return kOfxStatErrValue; }
    }
    return kOfxStatFailed; // Legal private UI teardown failure still pairs End.
  }
  if (interactive != 1 || !genericGuiReceipt.open || genericGuiReceipt.begun != genericGuiReceipt.ended + 1) {
    return kOfxStatErrValue;
  }
  int interactiveRender = -1;
  if (gPropHost->propGetInt(in, kOfxImageEffectPropInteractiveRenderStatus, 0, &interactiveRender) != kOfxStatOK ||
      interactiveRender != 0) { return kOfxStatErrValue; }
  ++genericGuiReceipt.rendered;
  if (metersIdleMemory && genericGuiReceipt.rendered == 2) {
    const auto memory = genericGuiReceipt.memory;
    void* bytes = nullptr;
    if (!memory || gEffectHost->imageMemoryLock(memory, &bytes) != kOfxStatOK || !bytes) {
      return kOfxStatErrValue;
    }
    const auto* data = static_cast<const unsigned char*>(bytes);
    const bool intact = data[0] == kGuiIdleMemoryWitness &&
        data[kGuiIdleMemoryBytes - 1] == kGuiIdleMemoryWitness;
    if (gEffectHost->imageMemoryUnlock(memory) != kOfxStatOK || !intact) { return kOfxStatErrValue; }
  }
  const auto* messages = static_cast<const OfxMessageSuiteV2*>(gHost->fetchSuite(gHost->host, kOfxMessageSuite, 2));
  if (!messages) { return kOfxStatFailed; }
  OfxStatus response = kOfxStatFailed;
  const auto ask = [&]() { response = messages->message(const_cast<void*>(handle), kOfxMessageQuestion,
      "generic.gui.question", "%s", "Original plugin Question: continue?"); };
  if (selected == "gui_question_foreign") { std::thread foreign(ask); foreign.join(); }
  else { ask(); }
  const OfxStatus expected = selected == "gui_question_no" ? kOfxStatReplyNo :
      (selected == "gui_failed_begin" || selected == "gui_question_unavailable" || reportsEnd ? kOfxStatFailed : kOfxStatReplyYes);
  return response == expected ? kOfxStatOK : kOfxStatErrValue;
}

// Fixed test-only receipt from the actual CABI callbacks. No author authority.
struct StringGuiPermissionPhase {
  int action = 0, interactive = -1;
  int status[2]{};
  char before[2][128]{}, after[2][128]{};
  int doubleStatus[2]{};
  double doubleBefore[2]{}, doubleAfter[2]{};
};
struct StringGuiPermissionReceipt {
  int created = 0, destroyed = 0;
  int createStatus[2]{}, invalidStatus[4]{};
  int createDoubleStatus[2]{};
  int phaseCount = 0;
  StringGuiPermissionPhase phases[4]{};
};
StringGuiPermissionReceipt stringGuiPermission;
static_assert(std::is_trivially_copyable_v<StringGuiPermissionReceipt>);
static_assert(sizeof(StringGuiPermissionPhase) == 568);
static_assert(sizeof(StringGuiPermissionReceipt) == 2320);
bool copyStringGuiValue(OfxParamHandle parameter, double time, char (&output)[128]) {
  char* value = nullptr;
  if (gParamHost->paramGetValueAtTime(parameter, time, &value) != kOfxStatOK || !value) { return false; }
  size_t length = 0;
  while (length < sizeof(output) && value[length] != '\0') { ++length; }
  if (length == sizeof(output)) { return false; }
  std::memcpy(output, value, length + 1);
  return true;
}
bool stringGuiPermissionProbe(const std::string& action, const void* handle, bool doubles) {
  if (action == kOfxActionDestroyInstance) { ++stringGuiPermission.destroyed; return true; }
  const bool creating = action == kOfxActionCreateInstance;
  const bool beginning = action == kOfxActionBeginInstanceEdit;
  const bool rendering = action == kOfxImageEffectActionRender;
  const bool ending = action == kOfxActionEndInstanceEdit;
  if (!creating && !beginning && !rendering && !ending) { return true; }
  if (creating) { stringGuiPermission = {}; ++stringGuiPermission.created; }
  OfxParamSetHandle parameters = nullptr;
  OfxParamHandle plain = nullptr, timed = nullptr;
  double time = 0.0;
  const auto* timeline = auxTimelineSuite();
  if (!timeline || timeline->getTime(const_cast<void*>(handle), &time) != kOfxStatOK || !std::isfinite(time) ||
      gEffectHost->getParamSet((OfxImageEffectHandle)handle, &parameters) != kOfxStatOK ||
      gParamHost->paramGetHandle(parameters, "single", &plain, nullptr) != kOfxStatOK ||
      gParamHost->paramGetHandle(parameters, "multi", &timed, nullptr) != kOfxStatOK) { return false; }
  OfxParamHandle doublePlain = nullptr, doubleTimed = nullptr;
  if (doubles && (gParamHost->paramGetHandle(parameters, "writePlain", &doublePlain, nullptr) != kOfxStatOK ||
      gParamHost->paramGetHandle(parameters, "writeTimed", &doubleTimed, nullptr) != kOfxStatOK)) { return false; }
  if (creating) {
    char first[128]{}, second[128]{};
    if (!copyStringGuiValue(plain, time, first) || !copyStringGuiValue(timed, time, second)) { return false; }
    stringGuiPermission.createStatus[0] = gParamHost->paramSetValue(plain, first);
    stringGuiPermission.createStatus[1] = gParamHost->paramSetValueAtTime(timed, time, second);
    if (doubles) {
      double firstDouble = 0.0, secondDouble = 0.0;
      if (gParamHost->paramGetValueAtTime(doublePlain, time, &firstDouble) != kOfxStatOK ||
          gParamHost->paramGetValueAtTime(doubleTimed, time, &secondDouble) != kOfxStatOK) { return false; }
      stringGuiPermission.createDoubleStatus[0] = gParamHost->paramSetValue(doublePlain, firstDouble);
      stringGuiPermission.createDoubleStatus[1] = gParamHost->paramSetValueAtTime(doubleTimed, time, secondDouble);
    }
    return true;
  }
  if (stringGuiPermission.phaseCount >= 4) { return false; }
  auto& phase = stringGuiPermission.phases[stringGuiPermission.phaseCount];
  phase.action = beginning ? 1 : rendering ? 2 : 3;
  OfxPropertySetHandle properties = nullptr;
  if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &properties) != kOfxStatOK ||
      gPropHost->propGetInt(properties, kOfxPropIsInteractive, 0, &phase.interactive) != kOfxStatOK ||
      !copyStringGuiValue(plain, time, phase.before[0]) || !copyStringGuiValue(timed, time, phase.before[1])) { return false; }
  if (doubles && (gParamHost->paramGetValueAtTime(doublePlain, time, &phase.doubleBefore[0]) != kOfxStatOK ||
      gParamHost->paramGetValueAtTime(doubleTimed, time, &phase.doubleBefore[1]) != kOfxStatOK)) { return false; }
  if (beginning) {
    const std::string oversized(64 * 1024 + 1, 'x');
    stringGuiPermission.invalidStatus[0] = gParamHost->paramSetValue(plain, static_cast<const char*>(nullptr));
    stringGuiPermission.invalidStatus[1] = gParamHost->paramSetValue(plain, oversized.c_str());
    stringGuiPermission.invalidStatus[2] = gParamHost->paramSetValueAtTime(timed, std::numeric_limits<double>::quiet_NaN(), "invalid");
    stringGuiPermission.invalidStatus[3] = gParamHost->paramSetValueAtTime(timed, time + 1.0, "off-time");
  }
  // Distinct parameters prevent the ordinary setter's old mutation from
  // contaminating the timed setter's target. Freeze facts before host reapply.
  phase.status[0] = gParamHost->paramSetValue(plain, "plugin/plain");
  phase.status[1] = gParamHost->paramSetValueAtTime(timed, time, "plugin/timed");
  if (!copyStringGuiValue(plain, time, phase.after[0]) || !copyStringGuiValue(timed, time, phase.after[1])) { return false; }
  if (doubles) {
    phase.doubleStatus[0] = gParamHost->paramSetValue(doublePlain, 2.75);
    phase.doubleStatus[1] = gParamHost->paramSetValueAtTime(doubleTimed, time, -3.0);
    if (gParamHost->paramGetValueAtTime(doublePlain, time, &phase.doubleAfter[0]) != kOfxStatOK ||
        gParamHost->paramGetValueAtTime(doubleTimed, time, &phase.doubleAfter[1]) != kOfxStatOK) { return false; }
  }
  ++stringGuiPermission.phaseCount;
  // Record the old permission violation without failing Render/End prematurely.
  return true;
}

// Test-only conjunction guards; no exported counter or product protocol.
struct LegacyPriorityState { bool posted = false, repaired = false; };
std::map<const void*, LegacyPriorityState> legacyPriorityStates;
bool legacyPriorityMode(const std::string& selected) {
  return selected == "legacy_priority_render_fatal_error" || selected == "legacy_priority_roi_failed_error" ||
      selected == "legacy_priority_end_failed_error" || selected == "legacy_priority_error_only";
}
void legacyPriorityError(const void* handle, LegacyPriorityState& state) {
  const auto* messages = auxMessageSuite();
  // Posting failure must not alias the expected generic CABI5 and falsely pass.
  if (!messages || messages->setPersistentMessage(const_cast<void*>(handle), kOfxMessageError,
      "render.repair", "%s", "Change scale to recover render") != kOfxStatOK) { std::abort(); }
  state.posted = true;
}

// This mode delegates the identity decision to the untouched official Basic
// implementation. It never fetches Output or manufactures a Render receipt.
OfxStatus currentSourceIdentity(const void* handle, OfxPropertySetHandle in,
                                OfxPropertySetHandle out) {
  double time = -1.0, currentTime = -1.0, renderScale[2]{};
  const auto* timeline = auxTimelineSuite();
  bool valid = timeline && canonicalProgressiveContract(handle, in) &&
      timeline->getTime(const_cast<void*>(handle), &currentTime) == kOfxStatOK &&
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) == kOfxStatOK &&
      (time == 0.0 || time == 1.0 || time == 2.0) && currentTime == time &&
      gPropHost->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, renderScale) == kOfxStatOK &&
      renderScale[0] == 1.0 && renderScale[1] == 1.0;
  const auto stringIs = [](OfxPropertySetHandle properties, const char* name, const char* expected) {
    char* value = nullptr;
    return gPropHost->propGetString(properties, name, 0, &value) == kOfxStatOK && value &&
        std::strcmp(value, expected) == 0;
  };
  for (const char* name : {kOfxImageEffectSimpleSourceClipName, kOfxImageEffectOutputClipName}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle properties = nullptr;
    OfxRectD rod{};
    double par = 0.0;
    valid = valid && gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip,
        &properties) == kOfxStatOK && clip && properties &&
        gEffectHost->clipGetRegionOfDefinition(clip, time, &rod) == kOfxStatOK &&
        rod.x1 == 0.0 && rod.y1 == 0.0 && rod.x2 == 6.0 && rod.y2 == 2.0 &&
        gPropHost->propGetDouble(properties, kOfxImagePropPixelAspectRatio, 0, &par) == kOfxStatOK &&
        par == 2.0 && stringIs(properties, kOfxImageEffectPropPixelDepth, kOfxBitDepthFloat) &&
        stringIs(properties, kOfxImageEffectPropComponents, kOfxImageComponentRGBA) &&
        stringIs(properties, kOfxImageEffectPropPreMultiplication, kOfxImageUnPreMultiplied);
  }
  const auto result = valid ? pluginMain(kOfxImageEffectActionIsIdentity, handle, in, out) : kOfxStatFailed;
  valid = valid && result == (time == 1.0 ? kOfxStatReplyDefault : kOfxStatOK);
  double outputTime = -1.0;
  valid = valid && gPropHost->propGetDouble(out, kOfxPropTime, 0, &outputTime) == kOfxStatOK &&
      outputTime == time;
  if (result == kOfxStatOK) {
    valid = valid && stringIs(out, kOfxPropName, kOfxImageEffectSimpleSourceClipName);
  }
  describeActionReceipt("identity-current", "contract", 1, valid ? 1 : 0, result);
  return valid ? result : kOfxStatFailed;
}

bool nonCurrentIdentityMode(const std::string& selected) {
  return selected == "identity_output_clip" || selected == "identity_other_time";
}

// Identity selections outside this host's current-Source/current-time
// optimization. Keep the original Basic decision and change only its outArgs.
OfxStatus nonCurrentIdentity(const void* handle, OfxPropertySetHandle in,
                             OfxPropertySetHandle out, const std::string& selected) {
  const auto original = currentSourceIdentity(handle, in, out);
  double time = -1.0;
  bool valid = original == kOfxStatOK &&
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) == kOfxStatOK;
  if (valid && selected == "identity_output_clip") {
    valid = gPropHost->propSetString(out, kOfxPropName, 0,
        kOfxImageEffectOutputClipName) == kOfxStatOK;
  } else if (valid && selected == "identity_other_time") {
    valid = gPropHost->propSetDouble(out, kOfxPropTime, 0, time + 1.0) == kOfxStatOK;
  } else { valid = false; }
  const auto result = valid ? kOfxStatOK : kOfxStatFailed;
  describeActionReceipt(selected.c_str(), "contract", 1, valid ? 1 : 0, result);
  return result;
}

bool clipPreferencesParMode(const std::string& selected) {
  return selected == "clip_par_output" || selected == "clip_par_both" ||
      selected == "clip_par_source" || selected == "clip_par_zero" ||
      selected == "clip_par_nan" || selected == "clip_par_noop" ||
      selected == "clip_par_default" || selected == "clip_par_default_nan";
}

bool clipPreferencesParFacts(const void* handle, double& imagePar) {
  OfxPropertySetHandle props = nullptr;
  double projectPar = 0.0, size[2]{}, extent[2]{}, offset[2]{};
  int multiple = -1;
  if (gPropHost->propGetInt(gHost->host, kOfxImageEffectPropSupportsMultipleClipPARs, 0, &multiple) != kOfxStatOK || multiple != 0 ||
      gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK ||
      gPropHost->propGetDouble(props, kOfxImageEffectPropProjectPixelAspectRatio, 0, &projectPar) != kOfxStatOK || projectPar != 2.0 ||
      gPropHost->propGetDoubleN(props, kOfxImageEffectPropProjectSize, 2, size) != kOfxStatOK || size[0] != 20.0 || size[1] != 7.0 ||
      gPropHost->propGetDoubleN(props, kOfxImageEffectPropProjectExtent, 2, extent) != kOfxStatOK || extent[0] != 20.0 || extent[1] != 7.0 ||
      gPropHost->propGetDoubleN(props, kOfxImageEffectPropProjectOffset, 2, offset) != kOfxStatOK || offset[0] != 0.0 || offset[1] != 0.0) { return false; }
  bool first = true;
  for (const char* name : {"Source", "Output"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle clipProps = nullptr;
    double par = 0.0;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, &clipProps) != kOfxStatOK ||
        gPropHost->propGetDouble(clipProps, kOfxImagePropPixelAspectRatio, 0, &par) != kOfxStatOK ||
        !std::isfinite(par) || par <= 0.0 || (!first && par != imagePar)) { return false; }
    imagePar = par;
    first = false;
  }
  return true;
}

OfxStatus clipPreferencesPar(const void* handle, OfxPropertySetHandle out, const std::string& selected) {
  double imagePar = 0.0;
  if (!out || !clipPreferencesParFacts(handle, imagePar)) { return kOfxStatFailed; }
  for (const char* name : {"Source", "Output"}) {
    double initial = 0.0;
    const std::string property = std::string("OfxImageClipPropPAR_") + name;
    if (gPropHost->propGetDouble(out, property.c_str(), 0, &initial) != kOfxStatOK || initial != imagePar) { return kOfxStatFailed; }
  }
  const bool useDefault = selected == "clip_par_default" || selected == "clip_par_default_nan";
  const bool writesSource = useDefault || selected == "clip_par_both" ||
      selected == "clip_par_source" || selected == "clip_par_noop";
  unsigned writes = 0;
  for (const char* name : {"Source", "Output"}) {
    const bool source = std::strcmp(name, "Source") == 0;
    if ((source && !writesSource) || (!source && selected == "clip_par_source")) { continue; }
    double requested = imagePar * 2.0;
    if (selected == "clip_par_noop") { requested = imagePar; }
    else if (selected == "clip_par_zero") { requested = 0.0; }
    else if (selected == "clip_par_nan" || selected == "clip_par_default_nan") {
      requested = std::numeric_limits<double>::quiet_NaN();
    }
    double readback = 0.0;
    const std::string property = std::string("OfxImageClipPropPAR_") + name;
    if (gPropHost->propSetDouble(out, property.c_str(), 0, requested) != kOfxStatOK ||
        gPropHost->propGetDouble(out, property.c_str(), 0, &readback) != kOfxStatOK ||
        (std::isnan(requested) ? !std::isnan(readback) : readback != requested)) { return kOfxStatFailed; }
    ++writes;
  }
  // This receipt is emitted only after every real suite write/readback succeeds.
  // ReplyDefault residuals are deliberately invalid remaps: the host must ignore them.
  describeActionReceipt("clip-par", "preferences", writes, writes, kOfxStatOK);
  return useDefault ? kOfxStatReplyDefault : kOfxStatOK;
}
bool clipPreferencesParImages(const void* handle, OfxPropertySetHandle in) {
  double imagePar = 0.0, time = 0.0;
  if (!clipPreferencesParFacts(handle, imagePar) ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      (time != 0.0 && time != 6.0 && time != 3.0) ||
      imagePar != (time == 6.0 ? 1.2 : 1.0)) { return false; }
  for (const char* name : {"Source", "Output"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle image = nullptr;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, nullptr) != kOfxStatOK ||
        gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK || !image) { return false; }
    double actual = 0.0;
    const bool valid = gPropHost->propGetDouble(image, kOfxImagePropPixelAspectRatio, 0, &actual) == kOfxStatOK && actual == imagePar;
    const auto released = gEffectHost->clipReleaseImage(image);
    if (!valid || released != kOfxStatOK) { return false; }
  }
  describeActionReceipt("clip-par", "images", 2, 2, kOfxStatOK);
  return true;
}

bool clipPreferencesDefaultMode(const std::string& selected) {
  for (const char* candidate : {
      "prefs_default_components_alpha", "prefs_default_components_invalid",
      "prefs_default_alpha_opaque", "prefs_default_alpha_invalid",
      "prefs_ok_components_alpha", "prefs_ok_components_invalid",
      "prefs_ok_alpha_opaque", "prefs_ok_alpha_invalid"}) {
    if (selected == candidate) { return true; }
  }
  return false;
}

bool preferenceStringIs(OfxPropertySetHandle props, const char* name, const char* expected) {
  char* actual = nullptr;
  return gPropHost->propGetString(props, name, 0, &actual) == kOfxStatOK &&
      actual && std::strcmp(actual, expected) == 0;
}

OfxStatus clipPreferencesDefault(OfxPropertySetHandle out, const std::string& selected) {
  int multipleDepths = -1;
  if (!out || gPropHost->propGetInt(gHost->host, kOfxImageEffectPropSupportsMultipleClipDepths,
      0, &multipleDepths) != kOfxStatOK || multipleDepths != 1 ||
      !preferenceStringIs(out, kOfxImageEffectPropPreMultiplication, kOfxImageUnPreMultiplied)) {
    return kOfxStatFailed;
  }
  // This plugin declines independent clip depths in these modes. Both depth
  // properties must remain read-only even on a mixed-depth host.
  unsigned depthAttempts = 0;
  for (const char* name : {"Source", "Output"}) {
    const std::string depth = std::string("OfxImageClipPropDepth_") + name;
    const std::string components = std::string("OfxImageClipPropComponents_") + name;
    if (!preferenceStringIs(out, depth.c_str(), kOfxBitDepthFloat) ||
        !preferenceStringIs(out, components.c_str(), kOfxImageComponentRGBA)) { return kOfxStatFailed; }
    for (const char* requested : {kOfxBitDepthByte, "org.mondrian.test.UnknownDepth"}) {
      if (gPropHost->propSetString(out, depth.c_str(), 0, requested) != kOfxStatErrValue ||
          !preferenceStringIs(out, depth.c_str(), kOfxBitDepthFloat)) { return kOfxStatFailed; }
      ++depthAttempts;
    }
  }
  describeActionReceipt("prefs-default", "depth-readonly", depthAttempts, 0, kOfxStatErrValue);
  const bool components = selected.find("_components_") != std::string::npos;
  const bool invalid = selected.find("_invalid") != std::string::npos;
  const char* requested = components
      ? (invalid ? "org.mondrian.test.UnknownComponents" : kOfxImageComponentAlpha)
      : (invalid ? "org.mondrian.test.UnknownAlpha" : kOfxImageOpaque);
  unsigned writes = 0;
  for (const char* name : {"Source", "Output"}) {
    if (!components && std::strcmp(name, "Source") == 0) { continue; }
    const std::string property = components
        ? std::string("OfxImageClipPropComponents_") + name
        : kOfxImageEffectPropPreMultiplication;
    if (gPropHost->propSetString(out, property.c_str(), 0, requested) != kOfxStatOK ||
        !preferenceStringIs(out, property.c_str(), requested)) { return kOfxStatFailed; }
    ++writes;
  }
  // Only real successful writes/readbacks may precede the action result.
  describeActionReceipt("prefs-default", "preferences", writes, writes, kOfxStatOK);
  return selected.find("prefs_default_") == 0 ? kOfxStatReplyDefault : kOfxStatOK;
}

bool clipPreferencesDefaultImages(const void* handle, OfxPropertySetHandle in,
                                  const std::string& selected) {
  double imagePar = 0.0, time = 0.0;
  if (!clipPreferencesParFacts(handle, imagePar) ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      (time != 0.0 && time != 6.0 && time != 3.0) ||
      imagePar != (time == 6.0 ? 1.2 : 1.0)) { return false; }
  for (const char* name : {"Source", "Output"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle props = nullptr, image = nullptr;
    const char* alpha = selected == "prefs_ok_alpha_opaque" && std::strcmp(name, "Output") == 0
        ? kOfxImageOpaque : kOfxImageUnPreMultiplied;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, &props) != kOfxStatOK ||
        !preferenceStringIs(props, kOfxImageEffectPropPixelDepth, kOfxBitDepthFloat) ||
        !preferenceStringIs(props, kOfxImageEffectPropComponents, kOfxImageComponentRGBA) ||
        !preferenceStringIs(props, kOfxImageEffectPropPreMultiplication, alpha) ||
        gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK || !image) { return false; }
    double actualPar = 0.0;
    const bool valid = preferenceStringIs(image, kOfxImageEffectPropPixelDepth, kOfxBitDepthFloat) &&
        preferenceStringIs(image, kOfxImageEffectPropComponents, kOfxImageComponentRGBA) &&
        preferenceStringIs(image, kOfxImageEffectPropPreMultiplication, alpha) &&
        gPropHost->propGetDouble(image, kOfxImagePropPixelAspectRatio, 0, &actualPar) == kOfxStatOK && actualPar == imagePar;
    const auto released = gEffectHost->clipReleaseImage(image);
    if (!valid || released != kOfxStatOK) { return false; }
  }
  describeActionReceipt("prefs-default", "images", 2, 2, kOfxStatOK);
  return true;
}

bool clipPreferencesFieldingMode(const std::string& selected) {
  for (const char* candidate : {"fielding_ok_upper", "fielding_ok_lower", "fielding_ok_invalid",
      "fielding_ok_none", "fielding_default_upper", "fielding_default_invalid"}) {
    if (selected == candidate) { return true; }
  }
  return false;
}

OfxStatus clipPreferencesFielding(OfxPropertySetHandle out, const std::string& selected) {
  int setable = -1, dimension = 0;
  if (!out || gPropHost->propGetInt(gHost->host, kOfxImageEffectPropSetableFielding,
      0, &setable) != kOfxStatOK || setable != 0 ||
      gPropHost->propGetDimension(out, kOfxImageClipPropFieldOrder, &dimension) != kOfxStatOK || dimension != 1 ||
      !preferenceStringIs(out, kOfxImageClipPropFieldOrder, kOfxImageFieldNone)) { return kOfxStatFailed; }
  const char* requested = selected.find("_upper") != std::string::npos ? kOfxImageFieldUpper
      : selected.find("_lower") != std::string::npos ? kOfxImageFieldLower
      : selected.find("_invalid") != std::string::npos ? "org.mondrian.test.UnknownFieldOrder"
      : kOfxImageFieldNone;
  if (gPropHost->propSetString(out, kOfxImageClipPropFieldOrder, 0, requested) != kOfxStatOK ||
      !preferenceStringIs(out, kOfxImageClipPropFieldOrder, requested)) { return kOfxStatFailed; }
  // Prove a writable real request, not a fixture failure before negotiation.
  describeActionReceipt("prefs-fielding", "preferences", 1, 1, kOfxStatOK);
  return selected.find("fielding_default_") == 0 ? kOfxStatReplyDefault : kOfxStatOK;
}

bool clipPreferencesFieldingImages(const void* handle, OfxPropertySetHandle in,
                                   const std::string& selected) {
  // The current progressive raster is the oracle even on the RED host: a
  // disallowed request must not make this probe demand fabricated field pixels.
  if (!clipPreferencesDefaultImages(handle, in, selected) ||
      !preferenceStringIs(in, kOfxImageEffectPropFieldToRender, kOfxImageFieldNone)) { return false; }
  double time = 0.0;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return false; }
  for (const char* name : {"Source", "Output"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle props = nullptr, image = nullptr;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, &props) != kOfxStatOK ||
        !preferenceStringIs(props, kOfxImageClipPropFieldOrder, kOfxImageFieldNone) ||
        gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK || !image) { return false; }
    const bool valid = preferenceStringIs(image, kOfxImagePropField, kOfxImageFieldNone);
    const auto released = gEffectHost->clipReleaseImage(image);
    if (!valid || released != kOfxStatOK) { return false; }
  }
  describeActionReceipt("prefs-fielding", "images", 2, 2, kOfxStatOK);
  return true;
}

bool clipPreferencesRateMode(const std::string& selected) {
  for (const char* candidate : {"rate_ok_different", "rate_ok_zero", "rate_ok_nan",
      "rate_ok_same", "rate_default_different", "rate_default_nan"}) {
    if (selected == candidate) { return true; }
  }
  return false;
}

bool clipPreferencesRateFacts(const void* handle, double& rate) {
  OfxPropertySetHandle effect = nullptr;
  int setable = -1;
  if (gPropHost->propGetInt(gHost->host, kOfxImageEffectPropSetableFrameRate, 0, &setable) != kOfxStatOK || setable != 0 ||
      gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &effect) != kOfxStatOK ||
      gPropHost->propGetDouble(effect, kOfxImageEffectPropFrameRate, 0, &rate) != kOfxStatOK ||
      !std::isfinite(rate) || rate <= 0.0) { return false; }
  for (const char* name : {"Source", "Output"}) {
    OfxImageClipHandle clip = nullptr;
    OfxPropertySetHandle props = nullptr;
    int continuous = -1;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, name, &clip, &props) != kOfxStatOK ||
        gPropHost->propGetInt(props, kOfxImageClipPropContinuousSamples, 0, &continuous) != kOfxStatOK || continuous != 0) { return false; }
    for (const char* property : {kOfxImageEffectPropFrameRate, kOfxImageEffectPropUnmappedFrameRate}) {
      double actual = 0.0;
      if (gPropHost->propGetDouble(props, property, 0, &actual) != kOfxStatOK || actual != rate) { return false; }
    }
  }
  return true;
}

OfxStatus clipPreferencesRate(const void* handle, OfxPropertySetHandle out, const std::string& selected) {
  double actual = 0.0;
  if (!out || !clipPreferencesRateFacts(handle, actual)) { return kOfxStatFailed; }
  const auto unchanged = [&]() {
    int dimension = 0;
    double value = 0.0;
    return gPropHost->propGetDimension(out, kOfxImageEffectPropFrameRate, &dimension) == kOfxStatOK && dimension == 1 &&
        gPropHost->propGetDouble(out, kOfxImageEffectPropFrameRate, 0, &value) == kOfxStatOK && value == actual;
  };
  if (!unchanged()) { return kOfxStatFailed; }
  const double extra[2] = {48.0, 60.0};
  // A fixed one-element property cannot be turned into malformed dimensions.
  // Count zero is a successful no-op; the other real suite calls must refuse.
  if (gPropHost->propSetDouble(out, kOfxImageEffectPropFrameRate, 1, extra[0]) != kOfxStatErrBadIndex || !unchanged() ||
      gPropHost->propSetDoubleN(out, kOfxImageEffectPropFrameRate, 2, extra) != kOfxStatErrBadIndex || !unchanged() ||
      gPropHost->propSetDoubleN(out, kOfxImageEffectPropFrameRate, -1, extra) != kOfxStatErrBadIndex || !unchanged() ||
      gPropHost->propSetDoubleN(out, kOfxImageEffectPropFrameRate, 0, extra) != kOfxStatOK || !unchanged()) { return kOfxStatFailed; }
  describeActionReceipt("prefs-rate", "shape", 4, 1, kOfxStatOK);
  double requested = 48.0;
  if (selected == "rate_ok_same") { requested = actual; }
  else if (selected == "rate_ok_zero") { requested = 0.0; }
  else if (selected == "rate_ok_nan" || selected == "rate_default_nan") {
    requested = std::numeric_limits<double>::quiet_NaN();
  }
  double readback = 0.0;
  if (gPropHost->propSetDouble(out, kOfxImageEffectPropFrameRate, 0, requested) != kOfxStatOK ||
      gPropHost->propGetDouble(out, kOfxImageEffectPropFrameRate, 0, &readback) != kOfxStatOK ||
      (std::isnan(requested) ? !std::isnan(readback) : readback != requested)) { return kOfxStatFailed; }
  describeActionReceipt("prefs-rate", "preferences", 1, 1, kOfxStatOK);
  return selected.find("rate_default_") == 0 ? kOfxStatReplyDefault : kOfxStatOK;
}

bool clipPreferencesRateImages(const void* handle, OfxPropertySetHandle in, const std::string& selected) {
  double actual = 0.0, time = 0.0;
  if (!clipPreferencesDefaultImages(handle, in, selected) || !clipPreferencesRateFacts(handle, actual) ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      (time != 0.0 && time != 6.0 && time != 3.0) || actual != (time == 6.0 ? 30000.0 / 1001.0 : 24.0)) { return false; }
  describeActionReceipt("prefs-rate", "images", 2, 2, kOfxStatOK);
  return true;
}

// Wrap Basic's real CPU processing. The first unsuccessful Render leaves a
// written pixel and a private cache live until the host performs PurgeCaches.
struct PurgeRenderState {
  OfxImageMemoryHandle cache = nullptr;
  unsigned attempts = 0;
  bool rendering = false;
  double time = 0.0;
};
std::map<const void*, PurgeRenderState> purgeRenderStates;

OfxStatus purgeRenderProbe(const std::string& action, const void* handle, OfxPropertySetHandle in,
                          OfxPropertySetHandle out, const std::string& selected) {
  const auto basic = [&] { return pluginMain(action.c_str(), handle, in, out); };
  if (selected == "render_purge_source_refused" && action == kOfxActionDescribe) {
    const auto result = basic();
    if (result != kOfxStatOK) { return result; }
    property(handle, kOfxImageEffectPropTemporalClipAccess, 1);
    return result;
  }
  if (action == kOfxActionCreateInstance) {
    const auto result = basic();
    if (result == kOfxStatOK || result == kOfxStatReplyDefault) { purgeRenderStates.try_emplace(handle); }
    return result;
  }
  if (action == kOfxActionDestroyInstance) {
    auto& state = purgeRenderStates.at(handle);
    if (state.cache) { gEffectHost->imageMemoryFree(state.cache); }
    purgeRenderStates.erase(handle);
    return basic();
  }
  if (action == kOfxImageEffectActionBeginSequenceRender) {
    auto& state = purgeRenderStates.at(handle);
    if (state.rendering) { return kOfxStatErrFatal; }
    state.rendering = true;
    return basic();
  }
  if (action == kOfxImageEffectActionEndSequenceRender) {
    auto& state = purgeRenderStates.at(handle);
    if (!state.rendering) { return kOfxStatErrFatal; }
    state.rendering = false;
    return selected == "render_purge_end_failed" ? kOfxStatFailed : basic();
  }
  if (action == kOfxActionPurgeCaches) {
    auto& state = purgeRenderStates.at(handle);
    OfxImageClipHandle source = nullptr;
    OfxPropertySetHandle image = nullptr;
    if (state.rendering || !state.cache || state.attempts != 1 || in || out ||
        gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, nullptr) != kOfxStatOK) {
      return kOfxStatErrFatal;
    }
    if (gEffectHost->clipGetImage(source, state.time, nullptr, &image) == kOfxStatOK) {
      gEffectHost->clipReleaseImage(image);
      return kOfxStatErrFatal;
    }
    if (selected == "render_purge_default") { return kOfxStatReplyDefault; }
    const auto result = gEffectHost->imageMemoryFree(state.cache);
    state.cache = nullptr;
    return result;
  }
  if (action != kOfxImageEffectActionRender) { return basic(); }

  auto& state = purgeRenderStates.at(handle);
  if (!state.rendering || state.cache || state.attempts >= 2 ||
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &state.time) != kOfxStatOK) { return kOfxStatErrFatal; }
  if (selected == "render_purge_source_refused") {
    OfxImageClipHandle source = nullptr;
    OfxRectD rod{};
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, nullptr) != kOfxStatOK ||
        gEffectHost->clipGetRegionOfDefinition(source, state.time + 1.0, &rod) != kOfxStatErrMemory) {
      return kOfxStatErrFatal;
    }
    return kOfxStatErrMemory;
  }
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Output", &clip, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(clip, state.time, nullptr, &image) != kOfxStatOK) { return kOfxStatErrFatal; }

  void* data = nullptr;
  const bool first = ++state.attempts == 1;
  bool valid = gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data;
  if (valid) {
    auto& pixel = *static_cast<OfxRGBAColourF*>(data);
    valid = pixel.r == 0.0f && pixel.g == 0.0f && pixel.b == 0.0f && pixel.a == 0.0f;
    if (first) { pixel = {91.0f, 92.0f, 93.0f, 1.0f}; }
  }
  if (gEffectHost->clipReleaseImage(image) != kOfxStatOK || !valid) { return kOfxStatErrFatal; }
  if (first && gEffectHost->imageMemoryAlloc((OfxImageEffectHandle)handle, 64, &state.cache) != kOfxStatOK) {
    return kOfxStatErrFatal;
  }
  if (first || selected == "render_purge_second_failure") { return kOfxStatErrMemory; }
  return basic();
}

OfxStatus customStateProbe(const std::string& action, const void* handle,
                           OfxPropertySetHandle in, OfxPropertySetHandle out) {
  auto instance = (OfxImageEffectHandle)handle;
  if (action == kOfxImageEffectActionDescribeInContext) {
    const auto result = pluginMain(action.c_str(), handle, in, out);
    if (result != kOfxStatOK) { return result; }
    OfxParamSetHandle set = nullptr;
    if (gEffectHost->getParamSet(instance, &set) != kOfxStatOK) { return kOfxStatFailed; }
    for (const char* name : {"state", "transient"}) {
      const bool transient = std::strcmp(name, "transient") == 0;
      OfxPropertySetHandle properties = nullptr;
      if (gParamHost->paramDefine(set, kOfxParamTypeCustom, name, &properties) != kOfxStatOK ||
          gPropHost->propSetInt(properties, kOfxParamPropSecret, 0, 1) != kOfxStatOK ||
          gPropHost->propSetInt(properties, kOfxParamPropPersistant, 0, !transient) != kOfxStatOK ||
          gPropHost->propSetString(properties, kOfxParamPropDefault, 0,
                                  transient ? "initial" : "opaque-default") != kOfxStatOK) {
        return kOfxStatFailed;
      }
    }
    return kOfxStatOK;
  }
  if (action != kOfxActionCreateInstance && action != kOfxImageEffectActionRender) {
    return pluginMain(action.c_str(), handle, in, out);
  }

  OfxParamSetHandle set = nullptr;
  OfxParamHandle saved = nullptr, transient = nullptr;
  if (gEffectHost->getParamSet(instance, &set) != kOfxStatOK ||
      gParamHost->paramGetHandle(set, "state", &saved, nullptr) != kOfxStatOK ||
      gParamHost->paramGetHandle(set, "transient", &transient, nullptr) != kOfxStatOK) {
    return kOfxStatFailed;
  }
  if (action == kOfxActionCreateInstance) {
    const auto result = pluginMain(action.c_str(), handle, in, out);
    if (result != kOfxStatOK && result != kOfxStatReplyDefault) { return result; }
    // Bounded private working data must survive from Create to Render without
    // entering any saved authoring state.
    return gParamHost->paramSetValue(transient, "live");
  }

  char* text = nullptr;
  if (gParamHost->paramGetValue(saved, &text) != kOfxStatOK || !text) { return kOfxStatFailed; }
  const std::string value(text);
  if (gParamHost->paramGetValue(transient, &text) != kOfxStatOK ||
      !text || std::strcmp(text, "live") != 0) { return kOfxStatFailed; }
  float red = 0.0f;
  if (value == "opaque-default") { red = 0.125f; }
  else if (value == "opaque-自定义\nline 2\t✓") { red = 0.75f; }
  else { return kOfxStatFailed; }

  double time = 0.0;
  int bounds[4]{}, stride = 0;
  OfxImageClipHandle clip = nullptr;
  OfxPropertySetHandle image = nullptr;
  if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      gEffectHost->clipGetHandle(instance, "Output", &clip, nullptr) != kOfxStatOK ||
      gEffectHost->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK) { return kOfxStatFailed; }
  void* data = nullptr;
  const bool valid = gPropHost->propGetIntN(image, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      gPropHost->propGetInt(image, kOfxImagePropRowBytes, 0, &stride) == kOfxStatOK &&
      gPropHost->propGetPointer(image, kOfxImagePropData, 0, &data) == kOfxStatOK && data;
  if (valid) {
    for (int y = 0; y < bounds[3] - bounds[1]; ++y) {
      auto* row = reinterpret_cast<OfxRGBAColourF*>(static_cast<char*>(data) + y * stride);
      std::fill_n(row, bounds[2] - bounds[0], OfxRGBAColourF{red, 0.25f, 0.5f, 1.0f});
    }
  }
  return gEffectHost->clipReleaseImage(image) == kOfxStatOK && valid ? kOfxStatOK : kOfxStatFailed;
}

OfxStatus probeAction(const char* action, const void* handle,
                OfxPropertySetHandle in, OfxPropertySetHandle out) {
  const std::string operation(action);
  const std::string selected = mode();
  if (selected.compare(0, 13, "render_purge_") == 0) {
    return purgeRenderProbe(operation, handle, in, out, selected);
  }
  if (selected == "custom_state") { return customStateProbe(operation, handle, in, out); }
  const bool interactiveSequence = selected == "interactive_sequential";
  const bool regionalHistory = selected == "ordered_source_region";
  const bool orderedHistory = selected == "ordered_source_history" || regionalHistory;
  const bool orderedMemory = selected == "ordered_retirement_memory";
  const bool ordered = selected == "ordered_accumulation" || orderedMemory || orderedHistory;
  if (orderedHistory && operation == kOfxImageEffectActionGetFramesNeeded) {
    double time = 0.0;
    if (gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return kOfxStatFailed; }
    const double range[] = {time > 0.0 ? time - 1.0 : time, time};
    return gPropHost->propSetDoubleN(out, "OfxImageClipPropFrameRange_Source", 2, range);
  }
  if (selected == "short_only" && operation == kOfxImageEffectActionGetClipPreferences) {
    return kOfxStatReplyDefault;
  }
  if (interactiveSequence &&
      (operation == kOfxActionBeginInstanceEdit || operation == kOfxActionEndInstanceEdit)) {
    return kOfxStatErrFatal;
  }
  if (selected == "image_action_scope" && operation == kOfxImageEffectActionGetRegionOfDefinition) {
    const bool denied = imageUnavailable(handle, in);
    bool workerDenied = false;
    std::thread worker([&] { workerDenied = imageUnavailable(handle, in); });
    worker.join();
    if (!denied || !workerDenied) {
      std::fprintf(stderr, "GetRegionOfDefinition inherited illegal image access\n");
      return kOfxStatFailed;
    }
  }
  if (operation == kOfxImageEffectActionIsIdentity) {
    // The other fixture modes test their real Render work, including pixel
    // overrides after Basic. Opt out of this optional optimization explicitly.
    if (nonCurrentIdentityMode(selected)) { return nonCurrentIdentity(handle, in, out, selected); }
    return selected == "identity_current" ? currentSourceIdentity(handle, in, out) : kOfxStatReplyDefault;
  }
  if (temporalClipAdmissionMode(selected)) {
    if (operation == kOfxActionCreateInstance || operation == kOfxImageEffectActionRender) { std::abort(); }
    if (operation == kOfxImageEffectActionDescribeInContext) {
      return defineTemporalClipAdmissionProbe(handle, selected) ? kOfxStatOK : kOfxStatFailed;
    }
  }
  if (selected == "aux_describe_load_failure" && operation == kOfxActionLoad) { return kOfxStatFailed; }
  if (selected == "host_properties_readonly" && operation == kOfxActionDescribe &&
      !readonlyHostProperties(gHost)) { return kOfxStatFailed; }
  if (selected == "host_parameter_limit" && operation == kOfxActionDescribe &&
      !hostParameterLimit(gHost)) { return kOfxStatFailed; }
  // A count refusal must happen before constructing or processing an instance.
  if ((selected == "host_parameters_4097" || selected == "host_numeric_parameters_4096" ||
       selected == "host_numeric_parameters_4096_plus_group") &&
      (operation == kOfxActionCreateInstance || operation == kOfxImageEffectActionRender)) { std::abort(); }
  if ((selected == "host_numeric_parameters_4096" || selected == "host_numeric_parameters_4096_plus_group") &&
      operation == kOfxImageEffectActionDescribeInContext) {
    return defineHostNumericParameterCountProbe(handle, selected == "host_numeric_parameters_4096_plus_group")
        ? kOfxStatOK : kOfxStatFailed;
  }
  if (selected == "legacy_priority_roi_failed_error" &&
      (operation == kOfxImageEffectActionBeginSequenceRender ||
       operation == kOfxImageEffectActionEndSequenceRender)) {
    const auto* messages = auxMessageSuite();
    if (!messages || messages->setPersistentMessage(const_cast<void*>(handle), kOfxMessageError,
        "render.unexpected_sequence", "%s", "Rejected RoI must not open a render sequence") != kOfxStatOK) {
      std::abort();
    }
    return kOfxStatFailed;
  }
  if (legacyPriorityMode(selected) &&
      (operation == kOfxActionInstanceChanged || operation == kOfxImageEffectActionGetRegionsOfInterest ||
       operation == kOfxImageEffectActionRender)) {
    auto found = legacyPriorityStates.find(handle);
    if (found == legacyPriorityStates.end()) { std::abort(); }
    auto& state = found->second;
    if (operation == kOfxActionInstanceChanged && selected == "legacy_priority_error_only") {
      char* type = nullptr;
      char* name = nullptr;
      if (gPropHost->propGetString(in, kOfxPropType, 0, &type) != kOfxStatOK || !type) { std::abort(); }
      if (std::string(type) != kOfxTypeParameter) { /* clip changes never repair private Error */ }
      else {
        if (gPropHost->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name ||
            std::string(name) != "scale") { std::abort(); }
        double gain = 0.0;
        if (!auxiliaryScale(const_cast<void*>(handle), gain)) { std::abort(); }
        if (gain == 2.0) {
        const auto* messages = auxMessageSuite();
        if (!state.posted || !messages || messages->clearPersistentMessage(const_cast<void*>(handle)) != kOfxStatOK) { std::abort(); }
          state.posted = false;
          state.repaired = true;
        }
      }
    } else if (operation == kOfxImageEffectActionGetRegionsOfInterest && selected == "legacy_priority_roi_failed_error") {
      if (!canonicalProgressiveContract(handle, nullptr)) { std::abort(); }
      legacyPriorityError(handle, state);
      return kOfxStatFailed;
    } else if (operation == kOfxImageEffectActionRender) {
      if (state.posted || !canonicalProgressiveContract(handle, in) ||
          selected == "legacy_priority_roi_failed_error") { std::abort(); }
      if (selected == "legacy_priority_render_fatal_error") {
        legacyPriorityError(handle, state);
        return kOfxStatErrFatal;
      }
    }
  }
  if (selected == "catalog_describe_block" && operation == kOfxActionDescribe) {
    return blockCatalogCallback(gHost) ? kOfxStatOK : kOfxStatFailed;
  }
  if (selected.find("gui_") == 0) {
    const OfxStatus gui = genericGuiProbe(operation, handle, in, selected);
    if (operation == kOfxActionBeginInstanceEdit || operation == kOfxActionEndInstanceEdit || gui != kOfxStatOK) { return gui; }
  }
  if ((selected == "string_gui_permission" || selected == "render_parameter_permission") &&
      !stringGuiPermissionProbe(operation, handle, selected == "render_parameter_permission")) { return kOfxStatFailed; }
  if (selected == "cancel_after_create" && operation == kOfxImageEffectActionRender &&
      !constructorActionReceipt("MONDRIAN_OPENFX_ACTUAL_RENDER_ENTERED")) { return kOfxStatFailed; }
  if (selected == "cooperative_abort" && operation == kOfxImageEffectActionRender) { return cooperativeAbortRender(handle, in); }
  if (selected == "cooperative_progress" && operation == kOfxImageEffectActionRender &&
      cooperativeProgressRender(handle, in) != kOfxStatOK) { return kOfxStatFailed; }
  if (operation == kOfxImageEffectActionRender &&
      ((selected == "aux_transient_instance" && !auxTransientMessages(const_cast<void*>(handle))) ||
       (selected == "aux_question" && !auxQuestionRefusal(const_cast<void*>(handle))) ||
       (selected == "aux_progress" && !auxProgressLifetime(const_cast<void*>(handle))) ||
       (selected == "aux_timeline" && !auxTimelineReadAndRefusal(const_cast<void*>(handle), in)) ||
       (selected == "aux_warning" && !auxPersistentWarning(const_cast<void*>(handle))))) { return kOfxStatFailed; }
  if (selected == "aux_error" && operation == kOfxImageEffectActionRender) {
    // A persistent Error blocks processing until authored InstanceChanged
    // explicitly clears it. Entering Render while it remains is behavioral RED.
    if (auxiliaryErrorPending) { std::abort(); }
    ++auxiliaryErrorRenderCount;
  }
  if (selected == "aux_transient_destroy" && operation == kOfxActionDestroyInstance &&
      !auxDestroyTarget(const_cast<void*>(handle))) { return kOfxStatFailed; }
  if (selected == "source_alpha" && operation == kOfxImageEffectActionRender && !sourceAssociationMatches(handle, in)) { return kOfxStatFailed; }
  if (selected == "image_uid_persisted" && operation == kOfxImageEffectActionRender && !restoreImageAnalysis()) { return kOfxStatFailed; }
  if ((selected == "image_uid" || selected == "image_uid_persisted" || selected == "image_field") && operation == kOfxImageEffectActionRender &&
      !imageMetadata(handle, in, selected != "image_field")) { return kOfxStatFailed; }
  if (operation == kOfxImageEffectActionRender &&
      ((selected == "mutex_contract" && !mutexContract()) ||
       (selected == "mutex_negative" && !negativeMutexContract()) ||
       (selected == "mutex_lifecycle" && !mutexLifecycleContract()) ||
       (selected == "thread_contract" && !threadContract(handle, in)) ||
       (selected == "thread_concurrent" && !concurrentThreadContract()) ||
       (selected == "mutex_capacity" && !mutexCapacityContract()))) { return kOfxStatFailed; }
  if (selected == "thread_hang" && operation == kOfxImageEffectActionRender) {
    const auto* suite = threadSuite();
    if (!suite || suite->multiThread([](unsigned, unsigned, void*) {
        std::this_thread::sleep_for(std::chrono::seconds(5));
      }, 1, nullptr) != kOfxStatOK) { return kOfxStatFailed; }
  }
  if (selected == "output_alpha" && operation == kOfxImageEffectActionRender &&
      !negotiatedAlphaOutput(handle, in, false)) { return kOfxStatFailed; }
  if (selected == "bootstrap_skip") { std::abort(); }
  if ((selected == "bootstrap_required" || selected == "host_capabilities") &&
      operation == kOfxActionDescribe && !honestHostCapabilities(gHost)) { return kOfxStatFailed; }
  if (selected == "project_geometry" &&
      (operation == kOfxActionCreateInstance || operation == kOfxImageEffectActionRender) &&
      !ownerProjectContract(handle, in)) { return kOfxStatFailed; }
  const bool samplingAction = operation == kOfxImageEffectActionRender ||
      operation == kOfxImageEffectActionBeginSequenceRender || operation == kOfxImageEffectActionEndSequenceRender ||
      operation == kOfxImageEffectActionGetRegionOfDefinition || operation == kOfxImageEffectActionGetRegionsOfInterest ||
      operation == kOfxImageEffectActionIsIdentity || operation == kOfxActionInstanceChanged;
  if ((selected == "image_sampling" || selected == "image_sampling_media") &&
      (operation == kOfxActionCreateInstance || operation == kOfxImageEffectActionGetClipPreferences || samplingAction)) {
    const bool rendering = operation == kOfxImageEffectActionRender;
    double time = 0;
    const auto* timeline = static_cast<const OfxTimeLineSuiteV1*>(gHost->fetchSuite(gHost->host, kOfxTimeLineSuite, 1));
    if (!timeline || timeline->getTime(const_cast<void*>(handle), &time) != kOfxStatOK ||
        (selected == "image_sampling" && (time < 0 || time > 100 || time != std::floor(time)))) { return kOfxStatFailed; }
    const OfxPointD scales[] = {{.5, .5}, {.5, .75}, {1, 1}};
    const auto expected = selected == "image_sampling" ? scales[int(time) % 3] : OfxPointD{1, 1};
    if (!ownerProjectContract(handle, rendering ? in : nullptr, expected)) { return kOfxStatFailed; }
    OfxImageClipHandle source = nullptr;
    OfxPropertySetHandle sourceProps = nullptr;
    double imagePar = 0.0;
    if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, &sourceProps) != kOfxStatOK ||
        gPropHost->propGetDouble(sourceProps, kOfxImagePropPixelAspectRatio, 0, &imagePar) != kOfxStatOK ||
        (operation == kOfxActionCreateInstance && imagePar != (selected == "image_sampling_media" ? 4.0 / 3.0 : 1.2))) { return kOfxStatFailed; }
    if (samplingAction) {
      double scale[2]{};
      if (gPropHost->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
          scale[0] != expected.x || scale[1] != expected.y) { return kOfxStatFailed; }
    }
  }
  if (selected == "canonical_progressive" &&
      (operation == kOfxActionCreateInstance || operation == kOfxImageEffectActionRender) &&
      !canonicalProgressiveContract(handle, in)) { return kOfxStatFailed; }
  if (selected.find("cpu_unsupported_") == 0 && operation == kOfxImageEffectActionRender &&
      selected != "cpu_unsupported_change") { std::abort(); }
  if (selected == "cpu_unsupported_change" && operation == kOfxImageEffectActionRender &&
      cpuDisabled) { std::abort(); }
  if (selected == "curve_authoring" &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionBeginInstanceChanged ||
       operation == kOfxActionInstanceChanged || operation == kOfxActionEndInstanceChanged ||
       operation == kOfxImageEffectActionRender || operation == kOfxActionDestroyInstance) &&
      !authorCurveQueries(handle)) { return kOfxStatFailed; }
  if (isAuthorHistoryMode(selected) &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionBeginInstanceChanged ||
       operation == kOfxActionInstanceChanged || operation == kOfxActionEndInstanceChanged ||
       operation == kOfxImageEffectActionRender || operation == kOfxActionDestroyInstance) &&
      !authorHistoryCurveQueries(handle,
          selected == "curve_group_value_authoring" ? AuthorHistoryEdit::Value :
          selected == "curve_group_transform_authoring" ? AuthorHistoryEdit::Transform :
          selected == "curve_group_interpolation_authoring" ? AuthorHistoryEdit::Interpolation :
          selected == "curve_reset_authoring" ? AuthorHistoryEdit::Reset :
          AuthorHistoryEdit::Time)) { return kOfxStatFailed; }
  if (selected == "angle_time" &&
      (operation == kOfxActionCreateInstance || operation == kOfxImageEffectActionRender)) { std::abort(); }
  if (selected == "angle" &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionInstanceChanged ||
       operation == kOfxImageEffectActionRender || operation == kOfxActionDestroyInstance) &&
      !angleQueries(operation, handle, in)) { return kOfxStatFailed; }
  if (selected == "boolean_hold" &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionInstanceChanged ||
       operation == kOfxImageEffectActionRender || operation == kOfxActionDestroyInstance) &&
      !booleanHoldQueries(operation, handle, in)) { return kOfxStatFailed; }
  if (choiceHoldMode(selected) &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionInstanceChanged ||
       operation == kOfxImageEffectActionRender || operation == kOfxActionDestroyInstance) &&
      !choiceHoldQueries(operation, handle, in)) { return kOfxStatFailed; }
  if (isCurveLifecycleMode(selected) &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionBeginInstanceChanged ||
       operation == kOfxActionInstanceChanged || operation == kOfxActionEndInstanceChanged ||
       operation == kOfxImageEffectActionRender || operation == kOfxActionDestroyInstance) &&
      !curveSourceLifecycle(operation, handle, in)) { return kOfxStatFailed; }
  if (selected == "identity_time" &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionBeginInstanceChanged ||
       operation == kOfxActionInstanceChanged || operation == kOfxActionEndInstanceChanged ||
       operation == kOfxImageEffectActionRender || operation == kOfxActionDestroyInstance) &&
      !identityTimeQueries(operation, handle)) { return kOfxStatFailed; }
  if ((operation == kOfxActionCreateInstance || operation == kOfxActionDestroyInstance ||
       operation == kOfxActionBeginInstanceChanged ||
       operation == kOfxImageEffectActionBeginSequenceRender ||
       operation == kOfxImageEffectActionEndSequenceRender) && !imageUnavailable(handle, in)) {
    return kOfxStatFailed;
  }
  if (operation == kOfxImageEffectActionBeginSequenceRender ||
      operation == kOfxImageEffectActionRender ||
      operation == kOfxImageEffectActionEndSequenceRender) {
    int sequential = -1;
    if (gPropHost->propGetInt(in, kOfxImageEffectPropSequentialRenderStatus, 0,
                             &sequential) != kOfxStatOK || sequential != static_cast<int>(ordered)) {
      return kOfxStatFailed;
    }
    if (ordered || interactiveSequence) {
      int interactiveRender = -1;
      if (gPropHost->propGetInt(in, kOfxImageEffectPropInteractiveRenderStatus, 0,
                               &interactiveRender) != kOfxStatOK ||
          interactiveRender != static_cast<int>(interactiveSequence)) { return kOfxStatFailed; }
      auto& state = actions.at(handle);
      if (operation == kOfxImageEffectActionRender) {
        double time = 0.0;
        OfxPropertySetHandle effectProperties = nullptr;
        int editorOpen = -1;
        if (state.sequence != ActionState::Sequence::Rendering ||
            gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
            time != state.range[0] + state.renders || time > state.range[1] ||
            gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &effectProperties) != kOfxStatOK ||
            gPropHost->propGetInt(effectProperties, kOfxPropIsInteractive, 0, &editorOpen) != kOfxStatOK ||
            editorOpen != 0 || (interactiveSequence && !auxQuestionRefusal(const_cast<void*>(handle)))) {
          return kOfxStatFailed;
        }
        if (interactiveSequence) {
          const char* refusedFrame = std::getenv("MONDRIAN_OPENFX_INTERACTIVE_REFUSE_FRAME");
          if (refusedFrame && time == std::strtod(refusedFrame, nullptr)) {
            ++state.renders;
            return kOfxStatFailed;
          }
        }
        if (ordered && time == state.range[0] + 1.0) {
          const char* arm = std::getenv("MONDRIAN_OPENFX_ORDERED_ABORT_ONCE");
          if (arm && std::filesystem::remove(std::filesystem::u8path(arm))) {
            return cooperativeAbortRender(handle, in);
          }
        }
        if (ordered) {
          const char* arm = std::getenv("MONDRIAN_OPENFX_ORDERED_HOLD_ONCE");
          if (arm && std::filesystem::remove(std::filesystem::u8path(arm)) &&
              cooperativeProgressRender(handle, in) != kOfxStatOK) {
            return kOfxStatFailed;
          }
        }
      } else {
        std::array<double, 2> range{};
        double step = 0.0;
        int interactive = -1;
        if (gPropHost->propGetDoubleN(in, kOfxImageEffectPropFrameRange, 2, range.data()) != kOfxStatOK ||
            gPropHost->propGetDouble(in, kOfxImageEffectPropFrameStep, 0, &step) != kOfxStatOK ||
            gPropHost->propGetInt(in, kOfxPropIsInteractive, 0, &interactive) != kOfxStatOK ||
            step != 1.0 || interactive != static_cast<int>(interactiveSequence) ||
            range[0] > range[1]) { return kOfxStatFailed; }
        if (operation == kOfxImageEffectActionBeginSequenceRender) {
          if (interactiveSequence) {
            if (state.sequence == ActionState::Sequence::Rendering || range[0] != range[1]) {
              return kOfxStatFailed;
            }
            state.renders = 0;
          } else {
            const char* last = std::getenv("MONDRIAN_OPENFX_ORDERED_LAST");
            if (state.sequence != ActionState::Sequence::Pending || !last ||
                range[1] != std::strtod(last, nullptr)) { return kOfxStatFailed; }
          }
          state.range = range;
          state.sequence = ActionState::Sequence::Rendering;
        } else {
          if (state.sequence != ActionState::Sequence::Rendering || state.renders == 0 ||
              (interactiveSequence && state.renders != 1) ||
              state.range != range || !constructorActionReceipt("MONDRIAN_OPENFX_ORDERED_ENDS")) {
            return kOfxStatFailed;
          }
          state.sequence = ActionState::Sequence::Closed;
          if (orderedMemory && !observeOrderedMemoryEnd(handle, state)) return kOfxStatFailed;
        }
      }
    }
  }
  if (operation == kOfxActionBeginInstanceChanged) {
    auto& state = actions.at(handle);
    if (state.changing) { return kOfxStatFailed; }
    state.changing = true;
    state.changes = 0;
    if (selected == "change_reason" && state.renders != 0) {
      state.bracketReason = parameterChangeReason(in);
      if (!state.bracketReason) { return kOfxStatFailed; }
    }
  } else if (operation == kOfxActionInstanceChanged) {
    auto& state = actions.at(handle);
    if (!state.changing) { return kOfxStatFailed; }
    ++state.changes;
    if (selected == "change_reason" && state.renders != 0) {
      const int reason = parameterChangeReason(in);
      char* name = nullptr;
      if (reason != state.bracketReason || state.parameterReasonCount >= state.parameterReasons.size() ||
          gPropHost->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name) { return kOfxStatFailed; }
      int event = 0;
      if (std::strcmp(name, "scaleComponents") == 0 && reason == 1) { event = 1; }
      if (std::strcmp(name, "scale") == 0) { event = reason == 2 ? 2 : 3; }
      if (!event) { return kOfxStatFailed; }
      state.parameterReasons[state.parameterReasonCount++] = event;
    }
    char* reason = nullptr;
    const OfxRectD region{-1.0, -1.0, 1.0, 1.0};
    const auto* requested = std::getenv("MONDRIAN_OPENFX_PREFIX_REGION") ? &region : nullptr;
    if (gPropHost->propGetString(in, kOfxPropChangeReason, 0, &reason) == kOfxStatOK &&
        reason && std::string(reason) == kOfxChangeUserEdited &&
        !imageLifetimes(handle, in, "Source", requested)) { return kOfxStatFailed; }
    if (selected == "image_action_scope" && reason && std::string(reason) == kOfxChangeUserEdited &&
        !nestedImageAction(handle, in)) { return kOfxStatFailed; }
  } else if (operation == kOfxActionEndInstanceChanged) {
    auto& state = actions.at(handle);
    if (!state.changing || state.changes == 0) { return kOfxStatFailed; }
    if (selected == "change_reason" && state.renders != 0 && parameterChangeReason(in) != state.bracketReason) {
      return kOfxStatFailed;
    }
    state.changing = false;
  } else if (operation == kOfxImageEffectActionRender) {
    auto& state = actions.at(handle);
    if (state.changing) { return kOfxStatFailed; }
    if (selected == "change_reason" && state.renders != 0) {
      // One mixed frame, one pure sample, one curve replacement, one
      // unchanged frame, then a sample of the replacement curve.
      constexpr std::array<std::array<int, 2>, 5> expected{{
          {1, 2}, {2, 0}, {3, 0}, {0, 0}, {2, 0}}};
      if (state.renders > static_cast<int>(expected.size()) ||
          state.parameterReasons != expected[state.renders - 1]) { return kOfxStatFailed; }
      state.parameterReasons = {};
      state.parameterReasonCount = 0;
    }
    if ((selected == "normal" || selected == "optional") && (!imageLifetimes(handle, in, "Source") || !imageLifetimes(handle, in, "Output"))) {
      return kOfxStatFailed;
    }
    if (selected == "leak_source") {
      OfxImageClipHandle source = nullptr;
      OfxPropertySetHandle image = nullptr;
      double time = 0.0;
      gPropHost->propGetDouble(in, kOfxPropTime, 0, &time);
      if (gEffectHost->clipGetHandle((OfxImageEffectHandle)handle, "Source", &source, nullptr) != kOfxStatOK ||
          gEffectHost->clipGetImage(source, time, nullptr, &image) != kOfxStatOK) { return kOfxStatFailed; }
      // Deliberate contract violation: the action must fail before publication.
    }
    if (orderedMemory && state.renders == 0 && !prepareOrderedMemory(handle, state)) {
      return kOfxStatFailed;
    }
    ++state.renders;
    if (selected == "hang") { std::this_thread::sleep_for(std::chrono::seconds(5)); }
    if (selected == "unfetched" && state.renders > 1) {
      return kOfxStatOK; // Deliberately do not produce this frame.
    }
  }
  if (selected == "choice" && operation == kOfxActionInstanceChanged) {
    OfxParamSetHandle params = nullptr;
    OfxParamHandle parameter = nullptr;
    int before = -1, after = -1;
    if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
        gParamHost->paramGetHandle(params, "mode", &parameter, nullptr) != kOfxStatOK ||
        gParamHost->paramGetValue(parameter, &before) != kOfxStatOK ||
        gParamHost->paramSetValue(parameter, -1) != kOfxStatErrValue ||
        gParamHost->paramSetValue(parameter, 3) != kOfxStatErrValue ||
        gParamHost->paramGetValue(parameter, &after) != kOfxStatOK || before != after) {
      return kOfxStatFailed;
    }
  }
  if (selected.find("strings") == 0 && operation == kOfxActionInstanceChanged &&
      !stringValues(handle, in, false)) { return kOfxStatFailed; }
  // Successful plugin writes belong here: the instance is not yet created,
  // so the SDK must not notify InstanceChanged recursively for these writes.
  if (selected.find("strings") == 0 && operation == kOfxActionCreateInstance) {
    OfxParamSetHandle params = nullptr;
    if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK) { return kOfxStatFailed; }
    for (const char* name : {"single", "multi"}) {
      OfxParamHandle parameter = nullptr;
      char* value = nullptr;
      if (gParamHost->paramGetHandle(params, name, &parameter, nullptr) != kOfxStatOK ||
          gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value) { return kOfxStatFailed; }
      const std::string saved(value);
      if (gParamHost->paramSetValue(parameter, saved.c_str()) != kOfxStatOK ||
          gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value || saved != value) { return kOfxStatFailed; }
    }
  }
  // Successful writes notify the owning parameter set even during creation.
  if (operation == kOfxActionCreateInstance) {
    OfxParamSetHandle params = nullptr;
    OfxParamHandle scalar = nullptr, toggle = nullptr;
    double scale = 0.0;
    int enabled = 0;
    if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
        gParamHost->paramGetHandle(params, "scale", &scalar, nullptr) != kOfxStatOK ||
        gParamHost->paramGetHandle(params, "scaleComponents", &toggle, nullptr) != kOfxStatOK ||
        gParamHost->paramGetValue(scalar, &scale) != kOfxStatOK ||
        gParamHost->paramGetValue(toggle, &enabled) != kOfxStatOK) { return kOfxStatFailed; }
    unsigned keyCount = 999;
    if (selected == "curve_reset_authoring" &&
        gParamHost->paramGetNumKeys(scalar, &keyCount) != kOfxStatOK) { return kOfxStatFailed; }
    // Canonical curves reject SDK author writes. A reset constant retains the
    // existing instance-local initialization contract; it does not edit Project.
    int angleSourceKind = 0;
    if (selected == "angle" && !angleSource(handle, angleSourceKind)) { return kOfxStatFailed; }
    const bool angleCurve = selected == "angle" && (angleSourceKind == 2 || angleSourceKind == 3 || angleSourceKind == 5);
    const bool authorCurve = angleCurve || selected == "identity_time" || (selected == "canonical_curves" || isCurveLifecycleMode(selected) ||
                              selected == "change_reason" ||
                              selected == "curve_authoring" || isAuthorHistoryMode(selected)) &&
                             !(selected == "curve_reset_authoring" && keyCount == 0);
    if (gParamHost->paramSetValue(scalar, scale) != (authorCurve ? kOfxStatErrUnsupported : kOfxStatOK) ||
        gParamHost->paramSetValue(toggle, enabled) != kOfxStatOK) { return kOfxStatFailed; }
    if (selected == "choice" || selected.find("strchoice") == 0) {
      OfxParamHandle parameter = nullptr, integer = nullptr;
      int count = 0;
      if (gParamHost->paramGetHandle(params, "staticCount", &integer, nullptr) != kOfxStatOK ||
          gParamHost->paramGetValue(integer, &count) != kOfxStatOK ||
          gParamHost->paramSetValue(integer, count) != kOfxStatOK ||
          gParamHost->paramGetHandle(params, "mode", &parameter, nullptr) != kOfxStatOK) { return kOfxStatFailed; }
      if (selected == "choice") {
        int value = 0;
        if (gParamHost->paramGetValue(parameter, &value) != kOfxStatOK ||
            gParamHost->paramSetValue(parameter, value) != kOfxStatOK) { return kOfxStatFailed; }
      } else {
        char* value = nullptr;
        if (gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value) { return kOfxStatFailed; }
        const std::string saved(value);
        // The host installs the author curve before CreateInstance.
        unsigned keys = 0;
        if (selected == "strchoice_automated_dependency" &&
            gParamHost->paramGetNumKeys(parameter, &keys) != kOfxStatOK) { return kOfxStatFailed; }
        const auto expected = selected == "strchoice_hold" || keys != 0 ? kOfxStatErrUnsupported : kOfxStatOK;
        if (gParamHost->paramSetValue(parameter, saved.c_str()) != expected) { return kOfxStatFailed; }
      }
    }
  }
  if ((selected == "compound" || selected == "compound_constant_animatable" || selected == "compound_frame_sample") &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionInstanceChanged || operation == kOfxImageEffectActionRender) &&
      !compoundValues(handle, in, operation == kOfxActionCreateInstance, operation == kOfxImageEffectActionRender)) {
    return kOfxStatFailed;
  }
  if (selected == "canonical_curves" &&
      (operation == kOfxActionCreateInstance || operation == kOfxActionBeginInstanceChanged ||
       operation == kOfxActionInstanceChanged || operation == kOfxImageEffectActionRender ||
       operation == kOfxActionDestroyInstance) && !canonicalCurves(handle)) { return kOfxStatFailed; }
  if (selected == "clip_integer_query_count" && operation == kOfxImageEffectActionRender &&
      !clipIntegerQueryCounts(handle)) { return kOfxStatFailed; }
  if (selected == "clip_double_query_count" && operation == kOfxImageEffectActionRender &&
      !clipDoubleQueryCounts(handle)) { return kOfxStatFailed; }
  if (selected == "effect_double_query_count" && operation == kOfxImageEffectActionRender &&
      !effectDoubleQueryCounts(handle)) { return kOfxStatFailed; }
  if (selected == "raw_property_query_count" && operation == kOfxImageEffectActionRender &&
      !rawPropertyQueryCounts(handle, in)) { return kOfxStatFailed; }
  if (selected == "fixed_property_set_count" && operation == kOfxImageEffectActionRender &&
      !fixedPropertySetCounts(handle)) { return kOfxStatFailed; }
  if (selected == "optional_unmapped" && operation == kOfxImageEffectActionRender &&
      !optionalUnmappedFormat(handle, in)) { return kOfxStatFailed; }
  auto runBasic = [&] {
    if (!orderedHistory || operation != kOfxImageEffectActionDescribeInContext) {
      return pluginMain(action, handle, in, out);
    }
    auto* original = gEffectHost;
    auto suite = *original;
    // Extend Basic's single Source definition as it is created.
    suite.clipDefine = [](OfxImageEffectHandle effect, const char* name, OfxPropertySetHandle* props) {
      const auto* hostSuite = static_cast<const OfxImageEffectSuiteV1*>(
          gHost->fetchSuite(gHost->host, kOfxImageEffectSuite, 1));
      const auto status = hostSuite->clipDefine(effect, name, props);
      return status == kOfxStatOK && std::strcmp(name, kOfxImageEffectSimpleSourceClipName) == 0
          ? gPropHost->propSetInt(*props, kOfxImageEffectPropTemporalClipAccess, 0, 1) : status;
    };
    gEffectHost = &suite;
    const auto result = pluginMain(action, handle, in, out);
    gEffectHost = original;
    return result;
  };
  const bool renderConcurrency = selected == "render_unsafe" || selected == "render_fully_safe";
  if (renderConcurrency && operation == kOfxImageEffectActionBeginSequenceRender) {
    double range[2]{};
    const char* directory = std::getenv("MONDRIAN_OPENFX_RENDER_CONCURRENCY_DIR");
    if (!directory || !*directory ||
        gPropHost->propGetDoubleN(in, kOfxImageEffectPropFrameRange, 2, range) != kOfxStatOK) {
      return kOfxStatFailed;
    }
    if (range[0] == 1.0) {
      std::ofstream ready(std::filesystem::u8path(directory) / "second-begin");
      ready.close();
      if (!ready) { return kOfxStatFailed; }
    }
  }
  if (renderConcurrency && operation == kOfxImageEffectActionRender &&
      !observeRenderConcurrency((OfxImageEffectHandle)handle, in)) {
    return kOfxStatFailed;
  }
  const OfxStatus result = selected == "fixed_canvas_partial_output" && operation == kOfxImageEffectActionRender
      ? fixedCanvasPartialOutput(handle, in)
      : selected == "angle" && operation == kOfxImageEffectActionRender
      ? angleOutput(handle, in) : runBasic();
  if (selected == "single_instance" && operation == kOfxActionDescribe && result == kOfxStatOK) {
    OfxPropertySetHandle props = nullptr;
    if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK ||
        gPropHost->propSetInt(props, kOfxImageEffectPluginPropSingleInstance, 0, 1) != kOfxStatOK) {
      return kOfxStatFailed;
    }
  }
  if (renderConcurrency && operation == kOfxActionDescribe && result == kOfxStatOK) {
    OfxPropertySetHandle props = nullptr;
    if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK ||
        gPropHost->propSetString(props, kOfxImageEffectPluginRenderThreadSafety, 0,
            selected == "render_unsafe" ? kOfxImageEffectRenderUnsafe : kOfxImageEffectRenderFullySafe) != kOfxStatOK) {
      return kOfxStatFailed;
    }
  }
  if (operation == kOfxActionDescribe && result == kOfxStatOK &&
      (selected == "short_only" || clipPreferencesDefaultMode(selected))) {
    OfxPropertySetHandle props = nullptr;
    if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK ||
        gPropHost->propSetInt(props, kOfxImageEffectPropSupportsMultipleClipDepths, 0, 0) != kOfxStatOK) {
      return kOfxStatFailed;
    }
    if (selected == "short_only" &&
        (gPropHost->propReset(props, kOfxImageEffectPropSupportedPixelDepths) != kOfxStatOK ||
         gPropHost->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthShort) != kOfxStatOK)) {
      return kOfxStatFailed;
    }
  }
  if (orderedHistory && operation == kOfxActionDescribe && result == kOfxStatOK) {
    property(handle, kOfxImageEffectPropTemporalClipAccess, 1);
  }
  if (ordered && result == kOfxStatOK && operation == kOfxImageEffectActionRender &&
      !accumulateOutput(handle, in, actions.at(handle), orderedHistory, regionalHistory)) {
    return kOfxStatFailed;
  }
  if (clipPreferencesRateMode(selected) && (result == kOfxStatOK || result == kOfxStatReplyDefault)) {
    if (operation == kOfxImageEffectActionGetClipPreferences) { return clipPreferencesRate(handle, out, selected); }
    if (operation == kOfxImageEffectActionRender && !clipPreferencesRateImages(handle, in, selected)) { return kOfxStatFailed; }
  }
  if (clipPreferencesFieldingMode(selected) && (result == kOfxStatOK || result == kOfxStatReplyDefault)) {
    if (operation == kOfxImageEffectActionGetClipPreferences) { return clipPreferencesFielding(out, selected); }
    if (operation == kOfxImageEffectActionRender && !clipPreferencesFieldingImages(handle, in, selected)) { return kOfxStatFailed; }
  }
  if (clipPreferencesDefaultMode(selected) && (result == kOfxStatOK || result == kOfxStatReplyDefault)) {
    if (operation == kOfxImageEffectActionGetClipPreferences) { return clipPreferencesDefault(out, selected); }
    if (operation == kOfxImageEffectActionRender && !clipPreferencesDefaultImages(handle, in, selected)) { return kOfxStatFailed; }
  }
  if (clipPreferencesParMode(selected) && (result == kOfxStatOK || result == kOfxStatReplyDefault)) {
    if (operation == kOfxImageEffectActionGetClipPreferences) { return clipPreferencesPar(handle, out, selected); }
    if (operation == kOfxImageEffectActionRender && !clipPreferencesParImages(handle, in)) { return kOfxStatFailed; }
  }
  if (result == kOfxStatOK || result == kOfxStatReplyDefault) {
    if ((selected == "optional_unmapped" || selected == "clip_integer_query_count" ||
         selected == "clip_double_query_count") &&
        operation == kOfxImageEffectActionDescribeInContext) {
      OfxPropertySetHandle clip = nullptr;
      if (gEffectHost->clipDefine((OfxImageEffectHandle)handle, "DisconnectedOptional", &clip) != kOfxStatOK || !clip ||
          gPropHost->propSetString(clip, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA) != kOfxStatOK ||
          gPropHost->propSetInt(clip, kOfxImageClipPropOptional, 0, 1) != kOfxStatOK) { return kOfxStatFailed; }
    }
    if (selected == "host_properties_readonly" &&
        ((operation == kOfxActionDescribe && !writablePluginLabels(handle, false)) ||
         (operation == kOfxImageEffectActionDescribeInContext && !writablePluginLabels(handle, true)))) { return kOfxStatFailed; }
    if ((selected == "host_parameters_4096" || selected == "host_parameters_4097") &&
        operation == kOfxImageEffectActionDescribeInContext &&
        !addHostParameterCountProbe(handle, selected == "host_parameters_4097")) { return kOfxStatFailed; }
  }
  if ((result == kOfxStatOK || result == kOfxStatReplyDefault) &&
      ((selected == "aux_transient_null" && operation == kOfxActionLoad && !auxTransientMessages(nullptr)) ||
       (selected == "aux_transient_descriptor" && operation == kOfxActionDescribe && !auxTransientMessages(const_cast<void*>(handle))) ||
       (selected == "aux_invalid_handles" && operation == kOfxActionDescribe && !auxInvalidHandles(const_cast<void*>(handle))) ||
       (selected == "aux_error" && !auxPersistentError(const_cast<void*>(handle), operation, in)))) { return kOfxStatFailed; }

  // Describe-only notice controls. Deliberately ignore a recording refusal
  // after the retained prefix, so the host must enforce its own completeness.
  if (operation == kOfxActionDescribe &&
      (result == kOfxStatOK || result == kOfxStatReplyDefault) &&
      (selected == "aux_describe_32" || selected == "aux_describe_33" ||
       selected == "aux_describe_fatal" || selected == "aux_describe_invalid_utf8" ||
       selected == "aux_describe_native_failure")) {
    const auto* messages = auxMessageSuite();
    if (!messages) { return kOfxStatFailed; }
    void* descriptor = const_cast<void*>(handle);
    if (selected == "aux_describe_32" || selected == "aux_describe_33") {
      for (int index = 0; index < 32; ++index) {
        if (messages->message(descriptor, kOfxMessageMessage, "bounded", "notice %d", index) != kOfxStatOK) {
          return kOfxStatFailed;
        }
      }
      if (selected == "aux_describe_33") {
        (void)messages->message(descriptor, kOfxMessageMessage, "overflow", "ignored 33rd notice");
      }
    } else if (selected == "aux_describe_fatal") {
      if (messages->message(descriptor, kOfxMessageFatal, "fatal", "metadata fatal") != kOfxStatOK) { return kOfxStatFailed; }
    } else {
      if (messages->message(descriptor, kOfxMessageWarning, "before-refusal", "retained prefix") != kOfxStatOK) { return kOfxStatFailed; }
      if (selected == "aux_describe_invalid_utf8") {
        const char invalid[] = {static_cast<char>(0xff), '\0'};
        (void)messages->message(descriptor, kOfxMessageMessage, "invalid", "%s", invalid);
      } else { return kOfxStatFailed; }
    }
  }

  if (legacyPriorityMode(selected)) {
    if (operation == kOfxActionCreateInstance) {
      if ((result != kOfxStatOK && result != kOfxStatReplyDefault) ||
          !legacyPriorityStates.emplace(handle, LegacyPriorityState{}).second) { std::abort(); }
    } else if (operation == kOfxActionDestroyInstance) {
      if (legacyPriorityStates.erase(handle) != 1) { std::abort(); }
    } else if (operation == kOfxImageEffectActionEndSequenceRender && selected == "legacy_priority_end_failed_error") {
      if ((result != kOfxStatOK && result != kOfxStatReplyDefault) ||
          !canonicalProgressiveContract(handle, nullptr)) { std::abort(); }
      legacyPriorityError(handle, legacyPriorityStates.at(handle));
      return kOfxStatFailed;
    } else if (operation == kOfxImageEffectActionRender && selected == "legacy_priority_error_only") {
      auto& state = legacyPriorityStates.at(handle);
      double gain = 0.0;
      if (result != kOfxStatOK || !auxiliaryScale(const_cast<void*>(handle), gain)) { std::abort(); }
      if (gain == 1.5 && !state.repaired) { legacyPriorityError(handle, state); }
      else if (gain != 2.0 || !state.repaired || state.posted) { std::abort(); }
    }
  }

  if ((selected == "describe_inverted_bounds" || selected == "describe_inverted_display_bounds") &&
      operation == kOfxImageEffectActionDescribeInContext && result == kOfxStatOK) {
    OfxParamSetHandle params = nullptr;
    OfxPropertySetHandle parameter = nullptr;
    if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
        gParamHost->paramDefine(params, kOfxParamTypeDouble2D, "badBounds", &parameter) != kOfxStatOK) {
      return kOfxStatFailed;
    }
    const bool hardBounds = selected == "describe_inverted_bounds";
    const char* lowerBound = hardBounds ? kOfxParamPropMin : kOfxParamPropDisplayMin;
    const char* upperBound = hardBounds ? kOfxParamPropMax : kOfxParamPropDisplayMax;
    if (gPropHost->propSetDouble(parameter, lowerBound, 1, 0.0) != kOfxStatOK ||
        gPropHost->propSetDouble(parameter, upperBound, 1, -1.0) != kOfxStatOK) {
      return kOfxStatFailed;
    }
  }

  if (selected == "source_alpha" && operation == kOfxImageEffectActionDescribeInContext && result == kOfxStatOK && !defineOutputAlpha(handle)) { return kOfxStatFailed; }
  if (selected == "output_alpha") {
    if (operation == kOfxImageEffectActionDescribeInContext && result == kOfxStatOK &&
        !defineOutputAlpha(handle)) { return kOfxStatFailed; }
    if (operation == kOfxImageEffectActionGetClipPreferences &&
        (result == kOfxStatOK || result == kOfxStatReplyDefault)) {
      const int choice = outputAlphaMode(handle, nullptr);
      if (choice < 0 || choice > 8 || gPropHost->propSetString(out,
          kOfxImageEffectPropPreMultiplication, 0, outputAlphaRepresentation(choice)) != kOfxStatOK) {
        return kOfxStatFailed;
      }
      return kOfxStatOK;
    }
    if (operation == kOfxImageEffectActionRender && result == kOfxStatOK &&
        !negotiatedAlphaOutput(handle, in, true)) { return kOfxStatFailed; }
  }
  if (selected == "spatial_capability" &&
      (operation == kOfxActionDescribe || operation == kOfxImageEffectActionDescribeInContext)) {
    OfxPropertySetHandle props = nullptr;
    char* value = nullptr;
    const auto* key = kOfxImageEffectPropNoSpatialAwareness;
    const bool root = operation == kOfxActionDescribe;
    if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK ||
        gPropHost->propGetString(props, key, 0, &value) != kOfxStatOK ||
        !value || std::strcmp(value, root ? "false" : "true") != 0 ||
        (root && gPropHost->propSetString(props, key, 0, "true") != kOfxStatOK)) {
      return kOfxStatFailed;
    }
  }
  if (selected.rfind("gpu_", 0) == 0) {
    const char* const gpuProperties[] = {
        kOfxImageEffectPropOpenGLRenderSupported,
        kOfxImageEffectPropCudaRenderSupported,
        kOfxImageEffectPropCudaStreamSupported,
        kOfxImageEffectPropMetalRenderSupported,
        kOfxImageEffectPropOpenCLRenderSupported,
        kOfxImageEffectPropOpenCLSupported,
    };
    if (operation == kOfxActionDescribe) {
      for (const auto* property : gpuProperties) {
        char* advertised = nullptr;
        if (gPropHost->propGetString(gHost->host, property, 0, &advertised) != kOfxStatOK ||
            !advertised || std::strcmp(advertised, "false") != 0 ||
            gPropHost->propSetString(gHost->host, property, 0, "true") != kOfxStatErrValue) {
          return kOfxStatFailed;
        }
      }
      if (gHost->fetchSuite(gHost->host, kOfxOpenGLRenderSuite, 1)) return kOfxStatFailed;
    }
    const bool rootRequired = selected == "gpu_required_descriptor";
    const bool contextRequired = selected == "gpu_required_context";
    const bool createRequired = selected == "gpu_required_create";
    const bool changeRequired = selected == "gpu_required_change";
    const bool optional = selected == "gpu_optional";
    if ((rootRequired || contextRequired) && operation == kOfxActionCreateInstance) std::abort();
    if (createRequired && operation == kOfxImageEffectActionRender) std::abort();
    if ((rootRequired && operation == kOfxActionDescribe) ||
        (contextRequired && operation == kOfxImageEffectActionDescribeInContext) ||
        (createRequired && operation == kOfxActionCreateInstance) ||
        (changeRequired && operation == kOfxActionInstanceChanged) ||
        (optional && operation == kOfxActionDescribe)) {
      OfxPropertySetHandle props = nullptr;
      if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK) {
        return kOfxStatFailed;
      }
      const auto* backend = std::getenv("MONDRIAN_OPENFX_SESSION_PROBE_GPU_BACKEND");
      const int index = backend ? std::atoi(backend) : 0;
      if (index < 0 || index >= 5 ||
          gPropHost->propSetString(props, gpuProperties[index], 0, optional ? "true" : "needed") != kOfxStatOK) {
        return kOfxStatFailed;
      }
    }
  }
  if ((selected == "cpu_unsupported_descriptor" && operation == kOfxActionDescribe) ||
      (selected == "cpu_unsupported_create" && operation == kOfxActionCreateInstance) ||
      (selected == "cpu_unsupported_change" && operation == kOfxActionInstanceChanged)) {
    OfxPropertySetHandle props = nullptr;
    if (gEffectHost->getPropertySet((OfxImageEffectHandle)handle, &props) != kOfxStatOK ||
        gPropHost->propSetString(props, kOfxImageEffectPropCPURenderSupported, 0, "false") != kOfxStatOK) {
      return kOfxStatFailed;
    }
    cpuDisabled = true;
  }
  if (selected == "resident_owner_receipt" && operation == kOfxImageEffectActionRender && result == kOfxStatOK &&
      !appendResidentOwnerReceipt(handle, in)) { return kOfxStatFailed; }
  if ((selected == "image_uid" || selected == "image_uid_persisted") && operation == kOfxImageEffectActionRender && result == kOfxStatOK &&
      (!imageAnalysisOutput(handle, in) || (selected == "image_uid_persisted" && !saveImageAnalysis()))) { return kOfxStatFailed; }
  if ((selected == "project_geometry" || selected == "image_sampling" || selected == "image_sampling_media") && operation == kOfxImageEffectActionRender &&
      result == kOfxStatOK && !ownerProjectOutput(handle, in)) { return kOfxStatFailed; }
  if (selected == "canonical_progressive" && operation == kOfxImageEffectActionRender &&
      result == kOfxStatOK && !canonicalCoordinateOutput(handle, in)) { return kOfxStatFailed; }
  if ((isCurveLifecycleMode(selected) || selected == "curve_authoring" || isAuthorHistoryMode(selected)) && result == kOfxStatOK &&
      operation == kOfxImageEffectActionRender && !lifecycleOutput(handle, in)) { return kOfxStatFailed; }
  if (angleMode(selected) && result == kOfxStatOK &&
      operation == kOfxImageEffectActionDescribeInContext && !defineAngle(handle, selected)) { return kOfxStatFailed; }
  if (selected == "boolean_hold" && result == kOfxStatOK) {
    // Basic acquires its suites inside Describe, not Load or setHost. Query
    // capabilities only after that original Describe has succeeded.
    if (operation == kOfxActionDescribe && !discreteAnimationCapabilities()) { return kOfxStatFailed; }
    if (operation == kOfxImageEffectActionDescribeInContext && !defineBooleanHold(handle)) { return kOfxStatFailed; }
    if (operation == kOfxImageEffectActionRender && !applyDiscreteGain(handle, in, "enabled")) { return kOfxStatFailed; }
  }
  const bool ordinalInspector = selected == "choice_instance_inspector_domain";
  if (selected == "choice_instance_domain" || ordinalInspector) {
    const char* driverName = ordinalInspector ? "expandOrdinal" : "scaleComponents";
    if (operation == kOfxActionDescribe && result == kOfxStatOK && !discreteAnimationCapabilities()) {
      return kOfxStatFailed;
    }
    if (operation == kOfxImageEffectActionDescribeInContext && result == kOfxStatOK &&
        (!defineChoiceHold(handle) || (ordinalInspector && !defineOrdinalInspectorDriver(handle)))) {
      return kOfxStatFailed;
    }
    if (operation == kOfxActionCreateInstance && result == kOfxStatOK && !updateOrdinalMenu(handle, driverName)) {
      return kOfxStatFailed;
    }
    if (operation == kOfxActionInstanceChanged) {
      char* name = nullptr;
      if (gPropHost->propGetString(in, kOfxPropName, 0, &name) == kOfxStatOK &&
          name && std::strcmp(name, driverName) == 0 && !updateOrdinalMenu(handle, driverName)) {
        return kOfxStatFailed;
      }
    }
    if (operation == kOfxImageEffectActionRender && result == kOfxStatOK &&
        !applyDiscreteGain(handle, in, "mode", true)) { return kOfxStatFailed; }
  }
  if (choiceHoldMode(selected) && result == kOfxStatOK) {
    if (operation == kOfxActionDescribe && !discreteAnimationCapabilities()) { return kOfxStatFailed; }
    if (operation == kOfxImageEffectActionDescribeInContext && !defineChoiceHold(handle)) { return kOfxStatFailed; }
    // Same-count caption/rank edits are UI-only, never ordinal-domain drift.
    if (selected == "choice_hold" && operation == kOfxActionCreateInstance && !changeChoicePresentation(handle)) { return kOfxStatFailed; }
    if (operation == kOfxImageEffectActionRender && !applyDiscreteGain(handle, in, "mode", true)) { return kOfxStatFailed; }
    if (((selected == "choice_hold_create_domain_drift" && operation == kOfxActionCreateInstance) ||
         (selected == "choice_hold_render_domain_drift" && operation == kOfxImageEffectActionRender)) &&
        !changeAndRestoreChoiceDomain(handle)) { return kOfxStatFailed; }
  }
  if ((selected == "compound" || selected == "compound_author" || selected == "compound_constant_animatable" || selected == "compound_frame_sample" || selected == "canonical_curves") && result == kOfxStatOK &&
      operation == kOfxImageEffectActionDescribeInContext && !defineCompounds(handle)) {
    return kOfxStatFailed;
  }
  if (selected == "identity_time" && result == kOfxStatOK && operation == kOfxImageEffectActionDescribeInContext) {
    OfxParamSetHandle params = nullptr;
    OfxParamHandle parameter = nullptr;
    OfxPropertySetHandle properties = nullptr;
    if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
        gParamHost->paramGetHandle(params, "scale", &parameter, &properties) != kOfxStatOK ||
        gPropHost->propSetDouble(properties, kOfxParamPropMin, 0, -std::numeric_limits<double>::max()) != kOfxStatOK ||
        gPropHost->propSetDouble(properties, kOfxParamPropMax, 0, std::numeric_limits<double>::max()) != kOfxStatOK) { return kOfxStatFailed; }
  }
  if ((selected == "compound_author" || selected == "canonical_curves") && result == kOfxStatOK &&
      operation == kOfxImageEffectActionRender && !compoundAuthorOutput(handle, in)) {
    return kOfxStatFailed;
  }
  if (selected.find("strings") == 0 && operation == kOfxImageEffectActionRender &&
      result == kOfxStatOK && !stringValues(handle, in, true)) { return kOfxStatFailed; }

  if ((selected.find("strings") == 0 || selected == "string_gui_permission" || selected == "render_parameter_permission") && result == kOfxStatOK &&
      operation == kOfxImageEffectActionDescribeInContext) {
    const char* names[] = {"single", "multi", "existingFile", "newFile",
                           "existingDirectory", "newDirectory", "status", "rich"};
    const char* modes[] = {kOfxParamStringIsSingleLine, kOfxParamStringIsMultiLine,
      kOfxParamStringIsFilePath, kOfxParamStringIsFilePath,
      kOfxParamStringIsDirectoryPath, kOfxParamStringIsDirectoryPath,
      kOfxParamStringIsLabel, kOfxParamStringIsRichTextFormat};
    const char* defaults[] = {u8"汉字🙂", u8"first\n第二行\r\nlast\tvalue",
      u8"C:/媒体/look.cube", u8"C:/输出/new.cube", u8"C:/媒体", u8"C:/输出/new",
      u8"Ready ✓", "{\\rtf1\\ansi hello}"};
    OfxParamSetHandle params = nullptr;
    if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK) { return kOfxStatFailed; }
    const int count = (selected == "strings_text" || selected == "string_gui_permission" || selected == "render_parameter_permission") ? 2 : selected == "strings_paths" ? 6 : 8;
    for (int index = 0; index < count; ++index) {
      OfxPropertySetHandle props = nullptr;
      if (gParamHost->paramDefine(params, kOfxParamTypeString, names[index], &props) != kOfxStatOK ||
          gPropHost->propSetString(props, kOfxPropLabel, 0, names[index]) != kOfxStatOK ||
          gPropHost->propSetString(props, kOfxParamPropStringMode, 0, modes[index]) != kOfxStatOK ||
          gPropHost->propSetString(props, kOfxParamPropDefault, 0, defaults[index]) != kOfxStatOK ||
          gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 0) != kOfxStatOK) { return kOfxStatFailed; }
      if (index >= 2 && index <= 5 &&
          gPropHost->propSetInt(props, kOfxParamPropStringFilePathExists, 0, index % 2 == 0) != kOfxStatOK) { return kOfxStatFailed; }
    }
    // Independent constant targets leave the official Basic gain algorithm untouched.
    if (selected == "render_parameter_permission") {
      for (const char* name : {"writePlain", "writeTimed"}) {
        OfxPropertySetHandle props = nullptr;
        if (gParamHost->paramDefine(params, kOfxParamTypeDouble, name, &props) != kOfxStatOK ||
            gPropHost->propSetString(props, kOfxParamPropDoubleType, 0, kOfxParamDoubleTypePlain) != kOfxStatOK ||
            gPropHost->propSetDouble(props, kOfxParamPropDefault, 0, 0.0) != kOfxStatOK ||
            gPropHost->propSetDouble(props, kOfxParamPropMin, 0, -4.0) != kOfxStatOK ||
            gPropHost->propSetDouble(props, kOfxParamPropMax, 0, 4.0) != kOfxStatOK ||
            gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 0) != kOfxStatOK) { return kOfxStatFailed; }
      }
    }
  }
  if (operation == kOfxActionCreateInstance && result == kOfxStatOK) {
    if (selected == "cancel_after_create" &&
        !constructorActionReceipt("MONDRIAN_OPENFX_ACTUAL_CONSTRUCTOR_COMPLETE")) { return kOfxStatFailed; }
    actions.emplace(handle, ActionState{});
    if (selected == "instance_required") {
      property(handle, kOfxImageEffectInstancePropSequentialRender, 1);
    }
    if (ordered || interactiveSequence) {
      int capability = -1;
      if (gPropHost->propGetInt(gHost->host, kOfxImageEffectInstancePropSequentialRender, 0, &capability) != kOfxStatOK ||
          capability != 2) { return kOfxStatFailed; }
    }
  } else if (operation == kOfxActionDestroyInstance) {
    canonicalProjects.erase(handle);
    ownerProjects.erase(handle);
    if (orderedMemory && actions.at(handle).orderedMemory) {
      if (!releaseOrderedMemory(actions.at(handle)) ||
          !constructorActionReceipt("MONDRIAN_OPENFX_ORDERED_MEMORY_RECEIPT", "destroy")) {
        return kOfxStatFailed;
      }
      orderedMemoryDestroyed = true;
    }
    actions.erase(handle);
  } else if (operation == kOfxActionUnload && orderedMemory && orderedMemoryDestroyed) {
    if (!constructorActionReceipt("MONDRIAN_OPENFX_ORDERED_MEMORY_RECEIPT", "unload")) {
      return kOfxStatFailed;
    }
    orderedMemoryDestroyed = false;
  } else if (operation == kOfxImageEffectActionDescribeInContext) {
    if (selected == "required" || selected == "optional" ||
        ordered || interactiveSequence) {
      property(handle, kOfxImageEffectInstancePropSequentialRender,
               selected == "optional" ? 2 : 1);
    }
    if (selected == "temporal" || orderedHistory) {
      property(handle, kOfxImageEffectPropTemporalClipAccess, 1);
    }
  } else if (operation == kOfxActionInstanceChanged && selected == "become_required") {
    property(handle, kOfxImageEffectInstancePropSequentialRender, 1);
  }
  if ((selected == "integer" || selected == "interpolation" || selected == "bad_interpolation") && result == kOfxStatOK) {
    if (operation == kOfxImageEffectActionDescribeInContext) {
      OfxParamSetHandle params = nullptr;
      OfxPropertySetHandle props = nullptr;
      if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
          gParamHost->paramDefine(params, kOfxParamTypeInteger, "count", &props) != kOfxStatOK) { return kOfxStatFailed; }
      gPropHost->propSetString(props, kOfxPropLabel, 0, "Count");
      gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 2);
      gPropHost->propSetInt(props, kOfxParamPropMin, 0, 0);
      gPropHost->propSetInt(props, kOfxParamPropMax, 0, 9);
      gPropHost->propSetInt(props, kOfxParamPropDisplayMin, 0, 0);
      gPropHost->propSetInt(props, kOfxParamPropDisplayMax, 0, 9);
      gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 1);
      if (selected != "integer") {
        if (gPropHost->propSetString(props, kOfxParamInterpType, 0, selected == "interpolation" ? kOfxParamInterpTypeConstantStep : "InvalidInterpolation") != kOfxStatOK) { return kOfxStatFailed; }
        OfxParamHandle scale = nullptr;
        OfxPropertySetHandle scaleProps = nullptr;
        if (gParamHost->paramGetHandle(params, "scale", &scale, &scaleProps) != kOfxStatOK ||
            gPropHost->propSetString(scaleProps, kOfxParamInterpType, 0, kOfxParamInterpTypeSmooth) != kOfxStatOK) { return kOfxStatFailed; }
      }
    } else if (operation == kOfxActionCreateInstance && selected == "interpolation") {
      OfxParamSetHandle params = nullptr;
      OfxParamHandle count = nullptr;
      OfxPropertySetHandle props = nullptr;
      char* value = nullptr;
      const char* replacement[] = { kOfxParamInterpTypeLinear };
      if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
          gParamHost->paramGetHandle(params, "count", &count, &props) != kOfxStatOK ||
          gPropHost->propSetString(props, kOfxParamInterpType, 0, replacement[0]) != kOfxStatErrValue ||
          gPropHost->propSetStringN(props, kOfxParamInterpType, 1, replacement) != kOfxStatErrValue ||
          gPropHost->propReset(props, kOfxParamInterpType) != kOfxStatErrValue ||
          gPropHost->propGetString(props, kOfxParamInterpType, 0, &value) != kOfxStatOK ||
          !value || std::string(value) != kOfxParamInterpTypeConstantStep) { return kOfxStatFailed; }
    } else if (operation == kOfxImageEffectActionRender && !applyDiscreteGain(handle, in)) { return kOfxStatFailed; }
  }
  if (selected == "choice" && result == kOfxStatOK) {
    if (operation == kOfxImageEffectActionDescribeInContext) {
      OfxParamSetHandle params = nullptr;
      OfxPropertySetHandle props = nullptr;
      const char* labels[] = { "Same", "Same", "Third" };
      const int ranks[] = { 2147483647, -2147483647 - 1, 0 };
      if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
          gParamHost->paramDefine(params, kOfxParamTypeChoice, "mode", &props) != kOfxStatOK ||
          gPropHost->propSetString(props, kOfxPropLabel, 0, "Mode") != kOfxStatOK ||
          gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 1) != kOfxStatOK ||
          gPropHost->propSetStringN(props, kOfxParamPropChoiceOption, 3, labels) != kOfxStatOK ||
          gPropHost->propSetIntN(props, kOfxParamPropChoiceOrder, 3, ranks) != kOfxStatOK) { return kOfxStatFailed; }
    } else if (operation == kOfxImageEffectActionRender && !applyDiscreteGain(handle, in, "mode", true)) {
      return kOfxStatFailed;
    }
  }
  if (selected.find("strchoice") == 0 &&
      (result == kOfxStatOK ||
       (strChoiceDependencyMode(selected) &&
        (operation == kOfxActionInstanceChanged || operation == kOfxActionEndInstanceChanged) &&
        result == kOfxStatReplyDefault))) {
    if (operation == kOfxImageEffectActionDescribeInContext) {
      OfxParamSetHandle params = nullptr;
      OfxPropertySetHandle props = nullptr;
      const char* labels[] = { "Same", "Same", "Third" };
      const char* keys[] = { "vendor.red", "vendor.green", "vendor.blue" };
      const int ranks[] = { 2147483647, -2147483647 - 1, 0 };
      if (selected == "strchoice_inspector_domain") { labels[1] = "Initial choice"; }
      if (selected == "strchoice_hold") { keys[2] = "vendor.\xCE\xB2"; }
      if (selected == "strchoice_duplicate") { keys[2] = keys[1]; }
      if (selected == "strchoice_gap") { keys[1] = ""; }
      if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
          gParamHost->paramDefine(params, kOfxParamTypeStrChoice, "mode", &props) != kOfxStatOK ||
          gPropHost->propSetString(props, kOfxPropLabel, 0, "Mode") != kOfxStatOK ||
          gPropHost->propSetStringN(props, kOfxParamPropChoiceOption, 3, labels) != kOfxStatOK ||
          gPropHost->propSetStringN(props, kOfxParamPropChoiceEnum, selected == "strchoice_missing_enum" ? 2 : 3, keys) != kOfxStatOK ||
          gPropHost->propSetIntN(props, kOfxParamPropChoiceOrder, 3, ranks) != kOfxStatOK) { return kOfxStatFailed; }
      if ((selected == "strchoice_hold" || selected == "strchoice_runtime_domain" ||
           selected == "strchoice_automated_dependency") &&
          (!discreteAnimationCapabilities() ||
           gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 1) != kOfxStatOK)) { return kOfxStatFailed; }
      if (selected != "strchoice_default" &&
          gPropHost->propSetString(props, kOfxParamPropDefault, 0, selected == "strchoice_bad_default" ? "vendor.unknown" : "vendor.green") != kOfxStatOK) { return kOfxStatFailed; }
      if (strChoiceDependencyMode(selected) &&
          (gParamHost->paramDefine(params, kOfxParamTypeBoolean, "swapMode", &props) != kOfxStatOK ||
           gPropHost->propSetString(props, kOfxPropLabel, 0, "Swap Mode") != kOfxStatOK ||
           gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, selected == "strchoice_automated_dependency") != kOfxStatOK ||
           gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 0) != kOfxStatOK)) { return kOfxStatFailed; }
    } else if (selected == "strchoice_hold" && operation == kOfxActionCreateInstance) {
      if (!changeChoicePresentation(handle, true)) { return kOfxStatFailed; }
    } else if ((selected == "strchoice_runtime_domain" || selected == "strchoice_inspector_domain") &&
               operation == kOfxActionCreateInstance) {
      OfxParamSetHandle params = nullptr;
      OfxParamHandle parameter = nullptr;
      OfxPropertySetHandle props = nullptr;
      char* value = nullptr;
      const bool inspector = selected == "strchoice_inspector_domain";
      const int replacement = inspector ? 0 : 1;
      if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
          gParamHost->paramGetHandle(params, "mode", &parameter, &props) != kOfxStatOK ||
          gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value ||
          std::strcmp(value, "vendor.green") != 0 ||
          gPropHost->propSetString(props, kOfxParamPropChoiceEnum, replacement, "vendor.runtime") != kOfxStatOK ||
          gPropHost->propSetString(props, kOfxParamPropChoiceOption, replacement, "Runtime option") != kOfxStatOK ||
          (inspector && (gPropHost->propSetInt(props, kOfxParamPropChoiceOrder, 1, -1) != kOfxStatOK ||
                         gPropHost->propSetInt(props, kOfxParamPropChoiceOrder, 0, -2147483647 - 1) != kOfxStatOK))) {
        return kOfxStatFailed;
      }
    } else if (strChoiceDependencyMode(selected) && operation == kOfxActionEndInstanceChanged) {
      auto& pending = actions.at(handle).pendingSwapMode;
      if (pending < 0) { return result; }
      const bool enabled = pending != 0;
      pending = -1;
      OfxParamSetHandle params = nullptr;
      OfxParamHandle parameter = nullptr;
      OfxPropertySetHandle props = nullptr;
      return gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) == kOfxStatOK &&
          gParamHost->paramGetHandle(params, "mode", &parameter, &props) == kOfxStatOK &&
          gPropHost->propSetString(props, kOfxParamPropChoiceEnum, 0, enabled ? "vendor.runtime" : "vendor.red") == kOfxStatOK &&
          gPropHost->propSetString(props, kOfxParamPropChoiceOption, 0, enabled ? "Runtime option" : "Same") == kOfxStatOK
          ? kOfxStatOK : kOfxStatFailed;
    } else if (operation == kOfxActionInstanceChanged) {
      OfxParamSetHandle params = nullptr;
      OfxParamHandle parameter = nullptr;
      char* value = nullptr;
      if (strChoiceDependencyMode(selected)) {
        char* name = nullptr;
        if (gPropHost->propGetString(in, kOfxPropName, 0, &name) != kOfxStatOK || !name) { return kOfxStatFailed; }
        if (std::strcmp(name, "swapMode") == 0) {
          OfxParamHandle swap = nullptr;
          int enabled = 0;
          if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
              gParamHost->paramGetHandle(params, "swapMode", &swap, nullptr) != kOfxStatOK ||
              gParamHost->paramGetValue(swap, &enabled) != kOfxStatOK ||
              gParamHost->paramGetHandle(params, "mode", &parameter, nullptr) != kOfxStatOK ||
              gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value) { return kOfxStatFailed; }
          actions.at(handle).pendingSwapMode = enabled != 0 ? 1 : 0;
          return kOfxStatOK;
        }
      }
      if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
          gParamHost->paramGetHandle(params, "mode", &parameter, nullptr) != kOfxStatOK ||
          gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value) { return kOfxStatFailed; }
      const std::string before(value);
      const auto rejected = selected == "strchoice_hold" || selected == "strchoice_automated_dependency"
          ? kOfxStatErrUnsupported : kOfxStatErrValue;
      if (gParamHost->paramSetValue(parameter, "vendor.unknown") != rejected ||
          gParamHost->paramGetValue(parameter, &value) != kOfxStatOK || !value || before != value) { return kOfxStatFailed; }
    } else if (operation == kOfxImageEffectActionRender) {
      bool readChoice = true;
      if (selected == "strchoice_changed_domain") {
        OfxParamSetHandle params = nullptr;
        OfxParamHandle swap = nullptr;
        double time = 0.0;
        int enabled = 0;
        if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
            gParamHost->paramGetHandle(params, "swapMode", &swap, nullptr) != kOfxStatOK ||
            gPropHost->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
            gParamHost->paramGetValueAtTime(swap, time, &enabled) != kOfxStatOK) { return kOfxStatFailed; }
        readChoice = enabled != 0;
      }
      if (readChoice && !applyDiscreteGain(handle, in, "mode", true)) { return kOfxStatFailed; }
    }
  }
  if ((selected == "choice" || selected.find("strchoice") == 0) && result == kOfxStatOK) {
    if (operation == kOfxImageEffectActionDescribeInContext) {
      OfxParamSetHandle params = nullptr;
      OfxParamHandle scale = nullptr;
      OfxPropertySetHandle props = nullptr;
      if (gEffectHost->getParamSet((OfxImageEffectHandle)handle, &params) != kOfxStatOK ||
          gParamHost->paramGetHandle(params, "scale", &scale, &props) != kOfxStatOK ||
          gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 0) != kOfxStatOK ||
          gParamHost->paramDefine(params, kOfxParamTypeInteger, "staticCount", &props) != kOfxStatOK) { return kOfxStatFailed; }
      gPropHost->propSetInt(props, kOfxParamPropDefault, 0, 2);
      gPropHost->propSetInt(props, kOfxParamPropMin, 0, 0);
      gPropHost->propSetInt(props, kOfxParamPropMax, 0, 9);
      gPropHost->propSetInt(props, kOfxParamPropDisplayMin, 0, 0);
      gPropHost->propSetInt(props, kOfxParamPropDisplayMax, 0, 9);
      gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 0);
      if (gParamHost->paramDefine(params, kOfxParamTypeDouble, "calculus", &props) != kOfxStatOK) { return kOfxStatFailed; }
      gPropHost->propSetDouble(props, kOfxParamPropDefault, 0, -0.5);
      gPropHost->propSetDouble(props, kOfxParamPropMin, 0, -std::numeric_limits<double>::max());
      gPropHost->propSetDouble(props, kOfxParamPropMax, 0, std::numeric_limits<double>::max());
      gPropHost->propSetInt(props, kOfxParamPropAnimates, 0, 0);
    } else if (operation == kOfxImageEffectActionRender && selected != "strchoice_hold" && !strChoiceDependencyMode(selected) &&
               (!staticCalculus(handle, in) || !staticQueries(handle, in, selected != "choice"))) { return kOfxStatFailed; }
  }
  return result;
}
// Only a resident instance reaches Destroy. Discovery and Describe must not
// arm the artificial delay. Static destruction exercises real module release.
struct LibraryReleaseDelay {
  std::chrono::milliseconds duration{0};

  void arm() {
    if (const char* value = std::getenv("MONDRIAN_OPENFX_FIXTURE_LIBRARY_RELEASE_MS")) {
      char* end = nullptr;
      const long millis = std::strtol(value, &end, 10);
      if (end != value && *end == '\0' && millis > 0 && millis <= 1000) {
        duration = std::chrono::milliseconds(millis);
      }
    }
  }

  ~LibraryReleaseDelay() { std::this_thread::sleep_for(duration); }
};

OfxStatus probe(const char* action, const void* handle,
                OfxPropertySetHandle in, OfxPropertySetHandle out) {
  static LibraryReleaseDelay libraryRelease;
  if (std::strcmp(action, kOfxActionDestroyInstance) == 0) { libraryRelease.arm(); }
  const char* observed = nullptr;
  for (const char* known : {kOfxActionLoad, kOfxActionDescribe,
       kOfxImageEffectActionDescribeInContext, kOfxActionUnload, kOfxImageEffectActionRender}) {
    if (std::strcmp(action, known) == 0) { observed = known; break; }
  }
  // This mode checks every Render in-process. Keep the existing 32-row receipt
  // bounded across its nine source-revision renders and expose pre-Create refusal.
  if (mode() == "boolean_hold" || mode() == "choice_hold" || angleMode(mode())) {
    if (std::strcmp(action, kOfxImageEffectActionRender) == 0) { observed = nullptr; }
    if (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
        (angleMode(mode()) && std::strcmp(action, kOfxActionDestroyInstance) == 0)) { observed = action; }
  }
  if (choiceHoldMode(mode()) && std::strcmp(action, kOfxActionCreateInstance) == 0) { observed = action; }
  if (mode() == "strchoice_runtime_domain" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
       std::strcmp(action, kOfxActionDestroyInstance) == 0)) { observed = action; }
  if (mode() == "identity_time" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 || std::strcmp(action, kOfxActionDestroyInstance) == 0)) { observed = action; }
  // These Describe-only modes must prove that Create was never entered. Keep
  // existing modes' receipt sequences unchanged.
  if (temporalClipAdmissionMode(mode()) && std::strcmp(action, kOfxActionCreateInstance) == 0) {
    observed = kOfxActionCreateInstance;
  }
  if (mode() == "optional_unmapped" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
       std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0)) { observed = action; }
  if (mode() == "clip_integer_query_count" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
       std::strcmp(action, kOfxActionDestroyInstance) == 0 ||
       std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0)) { observed = action; }
  if (mode() == "clip_double_query_count" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
       std::strcmp(action, kOfxActionDestroyInstance) == 0 ||
       std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0)) { observed = action; }
  if (mode() == "effect_double_query_count" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
       std::strcmp(action, kOfxActionDestroyInstance) == 0 ||
       std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0)) { observed = action; }
  if (mode() == "raw_property_query_count" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
       std::strcmp(action, kOfxActionDestroyInstance) == 0 ||
       std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0)) { observed = action; }
  if (mode() == "fixed_property_set_count" &&
      (std::strcmp(action, kOfxActionCreateInstance) == 0 ||
       std::strcmp(action, kOfxActionDestroyInstance) == 0 ||
       std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0)) { observed = action; }
  if ((mode() == "identity_current" || nonCurrentIdentityMode(mode())) &&
      std::strcmp(action, kOfxImageEffectActionIsIdentity) == 0) {
    observed = action;
  }
  if (clipPreferencesParMode(mode()) || clipPreferencesDefaultMode(mode()) || clipPreferencesFieldingMode(mode()) || clipPreferencesRateMode(mode())) {
    // Keep these new modes bounded without altering any historical receipts.
    observed = std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0 ||
        std::strcmp(action, kOfxImageEffectActionRender) == 0 ||
        std::strcmp(action, kOfxActionDestroyInstance) == 0 ? action : nullptr;
  }
  if (mode().compare(0, 13, "render_purge_") == 0) {
    observed = nullptr;
    for (const char* known : {kOfxActionCreateInstance, kOfxImageEffectActionBeginSequenceRender,
         kOfxImageEffectActionRender, kOfxImageEffectActionEndSequenceRender,
         kOfxActionPurgeCaches, kOfxActionDestroyInstance}) {
      if (std::strcmp(action, known) == 0) { observed = known; break; }
    }
  }
  const char* directory = std::getenv("MONDRIAN_OPENFX_DESCRIBE_ACTION_RECEIPT_DIRECTORY");
  const bool observing = directory && *directory;
  static std::atomic<const void*> describedBase{nullptr}, describedContext{nullptr};
  if (observing && std::strcmp(action, kOfxActionDescribe) == 0) { describedBase = handle; }
  if (observing && std::strcmp(action, kOfxImageEffectActionDescribeInContext) == 0) { describedContext = handle; }
  if (observed) { describeActionReceipt(observed, "enter"); }
  if (observing && std::strcmp(action, kOfxActionUnload) == 0) {
    const auto* messages = auxMessageSuite();
    for (const auto& entry : {std::make_pair("descriptor-base", describedBase.load()),
                             std::make_pair("descriptor-context", describedContext.load())}) {
      if (!entry.second) { continue; }
      // Unknown kind is a pure handle check: live -> Failed, dead -> BadHandle.
      // Neither the fixture nor the host dereferences the borrowed handle here.
      const auto status = messages ? messages->message(const_cast<void*>(entry.second),
          "mondrian.fixture.unknown-message-kind", nullptr, "%s", "handle check") : kOfxStatErrMissingHostFeature;
      describeActionReceipt(entry.first, "check", 0, 0, status);
    }
  }
  const auto result = probeAction(action, handle, in, out);
  if (observed) { describeActionReceipt(observed, "return", 0, 0, result); }
  if (observing && std::strcmp(action, kOfxActionUnload) == 0) { describedBase = nullptr; describedContext = nullptr; }
  return result;
}

bool bootstrapImageMemory(const OfxHost* host) {
  if (!host || !host->host || !host->fetchSuite) { return false; }
  const auto* images = static_cast<const OfxImageEffectSuiteV1*>(
      host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
  if (!images) { return false; }
  OfxImageMemoryHandle memory = nullptr;
  if (images->imageMemoryAlloc(nullptr, 256, &memory) != kOfxStatOK || !memory) { return false; }
  void* storage = nullptr;
  bool valid = images->imageMemoryLock(memory, &storage) == kOfxStatOK && storage;
  if (valid) {
    auto* bytes = static_cast<unsigned char*>(storage);
    for (int index = 0; index < 256; ++index) { bytes[index] = static_cast<unsigned char>(index); }
    for (int index = 0; index < 256; ++index) {
      valid = valid && bytes[index] == static_cast<unsigned char>(index);
    }
    valid = images->imageMemoryUnlock(memory) == kOfxStatOK && valid;
  }
  return images->imageMemoryFree(memory) == kOfxStatOK && valid;
}

bool mixedApiMode() { return mode() == "mixed_api" || mode() == "mixed_api_long"; }

OfxPlugin probePlugin = basicPlugin;
void ignoredApiSetHost(OfxHost*) { std::abort(); }
OfxStatus ignoredApiAction(const char*, const void*, OfxPropertySetHandle,
                          OfxPropertySetHandle) { std::abort(); }
OfxPlugin ignoredApiPlugin = {"org.mondrian.test.UnsupportedAPI", 1,
    "org.mondrian.test.UnsupportedAPI.plugin", 1, 0, ignoredApiSetHost, ignoredApiAction};
OfxPlugin longApiPlugin = {
    "org.mondrian.test.UnsupportedAPI.mixedBundleCapability.withExtendedVendorVersionNamespace",
    1, "org.mondrian.test.UnsupportedAPI.longPlugin", 1, 0, ignoredApiSetHost, ignoredApiAction};
OfxPlugin otherApiPlugin = {"org.mondrian.test.UnsupportedAPI", 1,
    "org.mondrian.test.UnsupportedAPI.otherPlugin", 1, 0, ignoredApiSetHost, ignoredApiAction};
OfxPlugin newerImageApiPlugin = {kOfxImageEffectPluginApi, 2,
    "org.mondrian.test.UnsupportedImageVersion", 1, 0, ignoredApiSetHost, ignoredApiAction};
}
extern "C" {
OfxExport int SessionProbeImageIdentifier(int output, char* buffer, size_t capacity, size_t* length) {
  if (!buffer || !length || (output != 0 && output != 1)) { return 2; }
  const auto& value = output == 0 ? capturedSourceIdentifier : capturedOutputIdentifier;
  if (value.size() > capacity) { return 2; }
  std::copy(value.begin(), value.end(), buffer);
  *length = value.size();
  return 0;
}

OfxExport OfxStatus OfxSetHost(const OfxHost* host) {
  describeActionReceipt("OfxSetHost", "enter");
  if (mode() == "catalog_discovery_block") {
    return blockCatalogCallback(host) ? kOfxStatOK : kOfxStatFailed;
  }
  if (mode() == "bootstrap_skip") { return kOfxStatFailed; }
  if (mode() == "bootstrap_error") { return kOfxStatErrMissingHostFeature; }
  if (mode() == "bootstrap_memory" && !bootstrapImageMemory(host)) { return kOfxStatErrMissingHostFeature; }
  if (mode() != "bootstrap_required" && mode() != "bootstrap_memory" && !mixedApiMode() &&
      mode() != "unsupported_api") { return kOfxStatOK; }
  if (bootstrapPhase != 0 || !honestHostCapabilities(host)) { return kOfxStatErrUnknown; }
  bootstrapPhase = 1;
  return kOfxStatOK;
}
OfxExport OfxPlugin* OfxGetPlugin(int index) {
  if (mode() == "bootstrap_skip") { std::abort(); }
  if (mode() == "bootstrap_required" || mode() == "bootstrap_memory" || mixedApiMode() ||
      mode() == "unsupported_api") {
    if (bootstrapPhase < 2) { return nullptr; }
    bootstrapPhase = 3;
  }
  if (mixedApiMode() || mode() == "unsupported_api") {
    if (index == 0) { return mode() == "mixed_api_long" ? &longApiPlugin : &ignoredApiPlugin; }
    if (index == 1) { return &newerImageApiPlugin; }
    if (mixedApiMode() && index == 3) { return &otherApiPlugin; }
    if (!mixedApiMode() || index != 2) { return nullptr; }
  } else if (index != 0) { return nullptr; }
  probePlugin.mainEntry = probe;
  return &probePlugin;
}
OfxExport int OfxGetNumberOfPlugins() {
  if (mode() == "bootstrap_skip") { std::abort(); }
  if (mode() == "bootstrap_required" || mode() == "bootstrap_memory" || mixedApiMode() ||
      mode() == "unsupported_api") {
    if (bootstrapPhase != 1) { return 0; }
    bootstrapPhase = 2;
  }
  if (mixedApiMode()) { return 4; }
  if (mode() == "unsupported_api") { return 2; }
  return 1;
}
// Inside the existing extern "C" block: Windows OfxExport already contains extern.
OfxExport int SessionProbeGuiReceipt(int coordinate) {
  switch (coordinate) { case 0: return genericGuiReceipt.begun; case 1: return genericGuiReceipt.ended;
    case 2: return genericGuiReceipt.rendered; case 3: return genericGuiReceipt.open ? 1 : 0; default: return -1; }
}
OfxExport int SessionProbeAuxRenderCount() { return auxiliaryErrorRenderCount; }
OfxExport int SessionProbeStringGuiPermissionReceipt(void* output, size_t bytes) {
  if (!output || bytes != sizeof(stringGuiPermission)) { return 2; }
  std::memcpy(output, &stringGuiPermission, bytes);
  return 0;
}
}
