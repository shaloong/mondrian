// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Owned cold Catalog fixture. Never used as third-party compatibility evidence.
#include "ofxDrawSuite.h"
#include "ofxImageEffect.h"
#include "ofxInteract.h"
#include "ofxParam.h"
#include "ofxPixels.h"
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <filesystem>
#include <thread>
#include <chrono>
#include <exception>
#include <initializer_list>
#ifdef _WIN32
#include <process.h>
#else
#include <unistd.h>
#endif
namespace {
OfxHost* host = nullptr;
const OfxPropertySuiteV1* properties = nullptr;
const OfxImageEffectSuiteV1* images = nullptr;
bool mode(const char* expected) {
  auto* actual = std::getenv("MONDRIAN_OPENFX_CATALOG_PROBE_MODE");
  return actual && std::strcmp(actual, expected) == 0;
}
bool versionedMode() { return mode("versions") || mode("swap_version") || mode("throw_set_host"); }

template<int Version>
OfxStatus unexpectedOverlay(const char*, const void*, OfxPropertySetHandle, OfxPropertySetHandle) {
  std::ofstream log(
      std::filesystem::u8path(std::getenv("MONDRIAN_OPENFX_CATALOG_PROBE_LOG")),
      std::ios::binary | std::ios::app);
  log << "unexpected_overlay_action_v" << Version << '\n';
  return kOfxStatFailed;
}

bool overlayEntries(OfxPropertySetHandle props, int index, bool describe) {
  const char* names[] = {kOfxImageEffectPluginPropOverlayInteractV1,
                         kOfxImageEffectPluginPropOverlayInteractV2};
  void* entries[] = {reinterpret_cast<void*>(&unexpectedOverlay<1>),
                     reinterpret_cast<void*>(&unexpectedOverlay<2>)};
  for (int i = 0; i < 2; ++i) {
    void* expected = (index & (1 << i)) ? entries[i] : nullptr;
    void* actual = nullptr;
    if (properties->propGetPointer(props, names[i], 0, &actual) != kOfxStatOK ||
        actual != (describe ? nullptr : expected)) {
      return false;
    }
    if (describe && expected && properties->propSetPointer(props, names[i], 0, expected) != kOfxStatOK) {
      return false;
    }
  }
  return true;
}

template<class T, class Get, class GetN>
bool readBounds(OfxPropertySetHandle set, const char* name, int dimension,
                Get get, GetN getN, T sentinel) {
  for (int index : {-1,dimension}) {
    T value = sentinel;
    if (get(set,name,index,&value)!=kOfxStatErrBadIndex || value!=sentinel) return false;
  }
  for (int count : {-1,dimension+1,0}) {
    T values[6]{sentinel,sentinel,sentinel,sentinel,sentinel,sentinel};
    const auto expected = count==0 ? kOfxStatOK : kOfxStatErrBadIndex;
    if (getN(set,name,count,values)!=expected) return false;
    for (auto value : values) if (value!=sentinel) return false;
  }
  return true;
}
bool propertyReadBounds(OfxImageEffectHandle effect, OfxImageClipHandle clip,
                        OfxPropertySetHandle image, OfxPropertySetHandle in) {
  OfxPropertySetHandle effectProps=nullptr, clipProps=nullptr;
  if (images->getPropertySet(effect,&effectProps)!=kOfxStatOK ||
      images->clipGetPropertySet(clip,&clipProps)!=kOfxStatOK) return false;
  char text[]="untouched";
  int marker=0;
  return readBounds(image,kOfxImagePropBounds,4,properties->propGetInt,properties->propGetIntN,-73) &&
      readBounds(image,kOfxImagePropData,1,properties->propGetPointer,properties->propGetPointerN,static_cast<void*>(&marker)) &&
      readBounds(image,kOfxImageEffectPropRenderScale,2,properties->propGetDouble,properties->propGetDoubleN,-73.0) &&
      readBounds(image,kOfxImageEffectPropPixelDepth,1,properties->propGetString,properties->propGetStringN,text) &&
      readBounds(clipProps,kOfxImageClipPropConnected,1,properties->propGetInt,properties->propGetIntN,-73) &&
      readBounds(clipProps,kOfxImageEffectPropPixelDepth,1,properties->propGetString,properties->propGetStringN,text) &&
      readBounds(effectProps,kOfxImageEffectPropProjectSize,2,properties->propGetDouble,properties->propGetDoubleN,-73.0) &&
      readBounds(in,kOfxImageEffectPropRenderWindow,4,properties->propGetInt,properties->propGetIntN,-73);
}
OfxStatus dispatch(int index, const char* action, const void* handle, OfxPropertySetHandle in, OfxPropertySetHandle out) {
  auto* path = std::getenv("MONDRIAN_OPENFX_CATALOG_PROBE_LOG");
  if (!action || !path || !*path) return kOfxStatErrValue;
  {
    std::ofstream log(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
#ifdef _WIN32
    auto pid = _getpid();
#else
    auto pid = getpid();
#endif
    log << pid << '|' << index << '|' << action << '\n'; log.flush();
    if (!log.good()) return kOfxStatFailed;
  }
  if (std::strcmp(action, kOfxActionLoad) == 0) {
    if (index == 1 && mode("crash_middle")) std::_Exit(23);
    if (index == 1 && mode("block_middle")) std::this_thread::sleep_for(std::chrono::seconds(60));
    if (!host || !host->host || !host->fetchSuite) return kOfxStatErrMissingHostFeature;
    properties = static_cast<const OfxPropertySuiteV1*>(host->fetchSuite(host->host, kOfxPropertySuite, 1));
    images = static_cast<const OfxImageEffectSuiteV1*>(host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
    if (!properties || !images) return kOfxStatErrMissingHostFeature;
    int overlays = 0, customParameters = 0;
    if (properties->propGetInt(host->host, kOfxImageEffectPropSupportsOverlays, 0, &overlays) != kOfxStatOK ||
        properties->propGetInt(host->host, kOfxParamHostPropSupportsCustomInteract, 0, &customParameters) != kOfxStatOK) {
      return kOfxStatFailed;
    }
    const bool interactSuiteAvailable = host->fetchSuite(host->host, kOfxInteractSuite, 1) != nullptr;
    const bool drawSuiteAvailable = host->fetchSuite(host->host, kOfxDrawSuite, 1) != nullptr;
    int apiMinor = 0;
    if (properties->propGetInt(host->host, kOfxPropAPIVersion, 1, &apiMinor) != kOfxStatOK ||
        interactSuiteAvailable != (overlays != 0 || customParameters != 0) ||
        drawSuiteAvailable != (overlays != 0) ||
        (mode("versions") && (overlays != 1 || customParameters != 0 || apiMinor != 5))) {
      std::ofstream log(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
      log << "interact_suite_disagrees_with_host_capabilities\n";
      return kOfxStatFailed;
    }
    return kOfxStatOK;
  }
  if (!properties || !images) return kOfxStatErrMissingHostFeature;
  auto effect = static_cast<OfxImageEffectHandle>(const_cast<void*>(handle));
  if (std::strcmp(action, kOfxActionDescribe) == 0) {
    OfxPropertySetHandle props = nullptr;
    if (images->getPropertySet(effect, &props) != kOfxStatOK) return kOfxStatFailed;
    if (mode("versions") && !overlayEntries(props, index, true)) {
      std::ofstream log(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
      log << "overlay_entry_declaration_failed\n";
      return kOfxStatFailed;
    }
    if (properties->propSetString(props, kOfxPropLabel, 0, "Catalog Probe") != kOfxStatOK ||
        properties->propSetString(props, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextGenerator) != kOfxStatOK ||
        properties->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat) != kOfxStatOK ||
        properties->propSetString(props, kOfxImageEffectPluginRenderThreadSafety, 0, kOfxImageEffectRenderUnsafe) != kOfxStatOK ||
        properties->propSetInt(props, kOfxImageEffectPluginPropHostFrameThreading, 0, 0) != kOfxStatOK ||
        properties->propSetInt(props, kOfxImageEffectPropSupportsTiles, 0, 0) != kOfxStatOK ||
        properties->propSetInt(props, kOfxImageEffectPropSupportsMultiResolution, 0, 0) != kOfxStatOK ||
        properties->propSetInt(props, kOfxImageEffectPropTemporalClipAccess, 0, 0) != kOfxStatOK) return kOfxStatFailed;
    if (versionedMode()) {
      const char* labels[] = {"Catalog Probe v1.0", "Catalog Probe v2.0", "Catalog Probe v2.1", "Catalog Probe v3.0"};
      if (properties->propSetString(props, kOfxPropLabel, 0, labels[index]) != kOfxStatOK) return kOfxStatFailed;
    }
    return kOfxStatOK;
  }
  if (std::strcmp(action, kOfxImageEffectActionDescribeInContext) == 0) {
    char* context = nullptr; OfxPropertySetHandle output = nullptr;
    OfxPropertySetHandle props = nullptr;
    if (mode("versions") &&
        (images->getPropertySet(effect, &props) != kOfxStatOK || !overlayEntries(props, index, false))) {
      std::ofstream log(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
      log << "overlay_entry_context_copy_failed\n";
      return kOfxStatFailed;
    }
    if (!in || properties->propGetString(in, kOfxImageEffectPropContext, 0, &context) != kOfxStatOK ||
        !context || std::strcmp(context, kOfxImageEffectContextGenerator) != 0 ||
        images->clipDefine(effect, kOfxImageEffectOutputClipName, &output) != kOfxStatOK ||
        properties->propSetString(output, kOfxImageEffectPropSupportedComponents, 0, kOfxImageComponentRGBA) != kOfxStatOK) return kOfxStatFailed;
    if (index == 1 && mode("invalid_numeric_middle")) {
      const auto* params = static_cast<const OfxParameterSuiteV1*>(
          host->fetchSuite(host->host, kOfxParameterSuite, 1));
      OfxParamSetHandle set = nullptr;
      OfxPropertySetHandle parameter = nullptr;
      if (!params || images->getParamSet(effect, &set) != kOfxStatOK ||
          params->paramDefine(set, kOfxParamTypeDouble, "reversedBounds", &parameter) != kOfxStatOK ||
          properties->propSetDouble(parameter, kOfxParamPropMin, 0, 0.0) != kOfxStatOK ||
          properties->propSetDouble(parameter, kOfxParamPropMax, 0, -1.0) != kOfxStatOK) return kOfxStatFailed;
    }
    return kOfxStatOK;
  }
  if (std::strcmp(action, kOfxActionUnload) == 0) {
    properties = nullptr; images = nullptr; return kOfxStatOK;
  }
  if (versionedMode() && std::strcmp(action, kOfxImageEffectActionGetClipPreferences) == 0) {
    return out && properties->propSetString(out, kOfxImageEffectPropPreMultiplication, 0,
        kOfxImageUnPreMultiplied) == kOfxStatOK ? kOfxStatOK : kOfxStatFailed;
  }
  if (versionedMode() && std::strcmp(action, kOfxImageEffectActionRender) == 0) {
    OfxImageClipHandle clip = nullptr; OfxPropertySetHandle image = nullptr;
    double time = 0; void* data = nullptr; int bounds[4]{}, rowBytes = 0;
    if (!in || properties->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
        images->clipGetHandle(effect, kOfxImageEffectOutputClipName, &clip, nullptr) != kOfxStatOK ||
        images->clipGetImage(clip, time, nullptr, &image) != kOfxStatOK || !image) return kOfxStatFailed;
    struct Lease { OfxPropertySetHandle image; ~Lease() { images->clipReleaseImage(image); } } lease{image};
    if (properties->propGetPointer(image, kOfxImagePropData, 0, &data) != kOfxStatOK || !data ||
        properties->propGetIntN(image, kOfxImagePropBounds, 4, bounds) != kOfxStatOK ||
        properties->propGetInt(image, kOfxImagePropRowBytes, 0, &rowBytes) != kOfxStatOK) return kOfxStatFailed;
    if (!propertyReadBounds(effect,clip,image,in)) {
      std::ofstream log(std::filesystem::u8path(path),std::ios::binary|std::ios::app);
      log << "property_read_bounds_failed\n";
      return kOfxStatFailed;
    }
    const float version = float(index + 1);
    const OfxRGBAColourF pixel{version/16, version/32, 0.25f, 1.0f};
    for (int y=bounds[1]; y<bounds[3]; ++y) {
      auto* row = static_cast<char*>(data) + ptrdiff_t(y-bounds[1])*rowBytes;
      for (int x=bounds[0]; x<bounds[2]; ++x) std::memcpy(row+ptrdiff_t(x-bounds[0])*sizeof(pixel), &pixel, sizeof(pixel));
    }
    return kOfxStatOK;
  }
  return kOfxStatReplyDefault;
}
template<int Index> OfxStatus entry(const char* action, const void* handle, OfxPropertySetHandle in, OfxPropertySetHandle out) {
  try { return dispatch(Index, action, handle, in, out); } catch (...) { return kOfxStatErrUnknown; }
}
void setHost(OfxHost* value) { host = value; }
OfxPlugin plugins[] = {
  {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-a", 1, 0, setHost, entry<0>},
  {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-b", 1, 0, setHost, entry<1>},
  {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-c", 1, 0, setHost, entry<2>},
};
// Same identifier, including two minors of one major, in deliberately unsorted order.
OfxPlugin versions[] = {
  {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-version", 2, 1, setHost, entry<2>},
  {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-version", 3, 0, setHost, entry<3>},
  {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-version", 1, 0, setHost, entry<0>},
  {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-version", 2, 0, setHost, entry<1>},
};
void marker(const char* name) {
  auto* path = std::getenv("MONDRIAN_OPENFX_CATALOG_PROBE_LOG");
  if (path && *path) {
    std::ofstream log(std::filesystem::u8path(path), std::ios::binary | std::ios::app);
    log << "0|9|" << name << '\n'; log.flush();
  }
}
void unexpectedSetHost(OfxHost*) {
  marker("unexpected_set_host");
  std::_Exit(24);
}
// Deliberately nonconforming foreign exception to verify the Host boundary.
struct ForeignFailure : std::exception {
  ~ForeignFailure() override { marker("foreign_exception_destroyed"); }
  const char* what() const noexcept override { return "owned foreign constructor fault"; }
};
void throwingSetHost(OfxHost*) { marker("throwing_set_host"); throw ForeignFailure{}; }
OfxPlugin changed = {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-version",
    2, 2, unexpectedSetHost, entry<2>};
OfxPlugin throwing = {kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.catalog-version",
    2, 1, throwingSetHost, entry<2>};
unsigned queries[4]{};
}
extern "C" {
OfxExport int OfxGetNumberOfPlugins() { return versionedMode() ? 4 : 3; }
OfxExport OfxPlugin* OfxGetPlugin(int index) {
  if (index < 0 || index >= OfxGetNumberOfPlugins()) return nullptr;
  if (index == 0 && (mode("swap_version") || mode("throw_set_host")) && ++queries[0] > 1)
    return mode("swap_version") ? &changed : &throwing;
  return &(versionedMode() ? versions : plugins)[index];
}
}
