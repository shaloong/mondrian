// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause


#include <iostream>
#include <cmath>
#include <set>
#include <memory>
#include <cstring>
#include <cstdint>
#include <algorithm>
#include <array>
#include <limits>
#include <type_traits>
#include <stdexcept>
#include <mutex>
#include <optional>
#include <string_view>
#include <variant>

#include "render.h"
#include "sparse_output_raster.h"
#include "device_frame_layout.h"
#include "opencl_buffers.h"
#include "legacy_gl_surface.h"
#ifdef MONDRIAN_OPENFX_METAL
#include "metal_buffers.h"
#endif

// ofx
#include "ofxCore.h"
#include "ofxImageEffect.h"
#include "ofxGPURender.h"
#include "ofxPixels.h"

// ofx host
#include "ofxhBinary.h"
#include "ofxhPropertySuite.h"
#include "ofxhClip.h"
#include "ofxhParam.h"
#include "ofxhMemory.h"
#include "ofxhImageEffect.h"
#include "ofxhPluginAPICache.h"
#include "ofxhPluginCache.h"
#include "ofxhHost.h"
#include "ofxhImageEffectAPI.h"

// Mondrian's filter host
#include "host_descriptor.h"
#include "effect_instance.h"
#include "image_clip.h"
#include "parameter_instance.h"
#ifdef OFX_SUPPORTS_PARAMETRIC
#include "parametric_parameter.h"
#endif
#include "image_domain.h"

// Keep the module loaded between the optional early host callback and the
// HostSupport enumeration. Each selected worker owns exactly one native host.
class SelectedBinaryBootstrap {
  OFX::Binary _binary;
public:
  explicit SelectedBinaryBootstrap(const char* path) : _binary(path) { _binary.ref(); }
  ~SelectedBinaryBootstrap() { _binary.unref(); }
  SelectedBinaryBootstrap(const SelectedBinaryBootstrap&) = delete;
  SelectedBinaryBootstrap& operator=(const SelectedBinaryBootstrap&) = delete;

  int initialize(MondrianOpenFx::Host& host) {
    if (!_binary.isLoaded() || _binary.isInvalid()) { return 3; }
    const auto callback = reinterpret_cast<OfxStatus (*)(const OfxHost*)>(
        _binary.findSymbol("OfxSetHost"));
    if (!callback) { return 0; }
    const OfxStatus status = callback(host.getHandle());
    if (status == kOfxStatFailed) { return 7; }
    return status == kOfxStatOK ? 0 : 3;
  }
};

// The product owns selected-binary admission; the generic vendor scanner is not
// involved. Keep original export indices for PluginHandle's later OfxGetPlugin.
class SelectedPluginBinary final : public OFX::Host::PluginBinary {
  static bool boundedIdentifier(const char* value, size_t maximum) {
    if (!value) { return false; }
    for (size_t index = 0; index < maximum; ++index) {
      const auto byte = static_cast<unsigned char>(value[index]);
      if (byte == 0) { return index != 0; }
      if (byte < 0x21 || byte > 0x7e) { return false; }
    }
    return false;
  }
public:
  SelectedPluginBinary(const char* path, const char* bundle)
      : OFX::Host::PluginBinary(path, bundle, 0, 0) {}

  int initialize(OFX::Host::PluginCache& cache) {
    if (isInvalid()) { return 3; }
    _binary.ref();
    if (!isLoaded() || isInvalid()) { return 3; }
    _fileModificationTime = _binary.getTime();
    _fileSize = _binary.getSize();
    _binaryChanged = false;
    const auto count = reinterpret_cast<int (*)(void)>(
        _binary.findSymbol("OfxGetNumberOfPlugins"));
    const auto getPlugin = reinterpret_cast<OfxPlugin* (*)(int)>(
        _binary.findSymbol("OfxGetPlugin"));
    if (!count || !getPlugin) { return 3; }
    const int plugins = count();
    if (plugins < 0 || plugins > 1024) { return 3; }
    for (int index = 0; index < plugins; ++index) {
      OfxPlugin* header = getPlugin(index);
      if (!header) { return 3; }
      // This worker admits only ImageEffect API v1. Compare the exact known
      // literal including NUL; never parse or bound unrelated API metadata.
      if (header->apiVersion != 1 || !header->pluginApi ||
          std::strncmp(header->pluginApi, kOfxImageEffectPluginApi,
                       sizeof(kOfxImageEffectPluginApi)) != 0) { continue; }
      auto* api = cache.findApiHandler(kOfxImageEffectPluginApi, 1);
      if (!api) { return 3; }
      if (!boundedIdentifier(header->pluginIdentifier, 256) ||
          !header->setHost || !header->mainEntry) { return 3; }
      auto plugin = std::unique_ptr<OFX::Host::Plugin>(api->newPlugin(this, index, header));
      if (!plugin) { return 3; }
      _plugins.push_back(plugin.get());
      plugin.release();
    }
    return 0;
  }
};

// HostSupport routes host-only callbacks through a global pointer. Owners are
// acquired once for an owner lifetime; no render callback takes this lease.
// A second owner is refused immediately, including same-thread reentry. Waiting
// for a long-lived owner here could deadlock a caller preparing two sessions.
class ImageEffectHostBusy final : public std::runtime_error {
public:
  ImageEffectHostBusy() : std::runtime_error("OpenFX worker already owns a native host binding") {}
};

class ImageEffectHostLease {
  static std::recursive_mutex& ownerMutex() {
    static std::recursive_mutex mutex;
    return mutex;
  }
  std::unique_lock<std::recursive_mutex> _ownership;
  OFX::Host::ImageEffect::Host* _ownedHost;
public:
  explicit ImageEffectHostLease(OFX::Host::ImageEffect::Host& host)
      : _ownership(ownerMutex(), std::try_to_lock), _ownedHost(&host) {
    if (!_ownership.owns_lock() || OFX::Host::ImageEffect::gImageEffectHost) {
      throw ImageEffectHostBusy();
    }
  }
  ~ImageEffectHostLease() {
    if (OFX::Host::ImageEffect::gImageEffectHost == _ownedHost) {
      OFX::Host::ImageEffect::gImageEffectHost = nullptr;
    }
  }
  ImageEffectHostLease(const ImageEffectHostLease&) = delete;
  ImageEffectHostLease& operator=(const ImageEffectHostLease&) = delete;
};

class OwnedImageEffectCache {
  ImageEffectHostLease _lease;
  OFX::Host::ImageEffect::PluginCache _cache;
public:
  explicit OwnedImageEffectCache(OFX::Host::ImageEffect::Host& host)
      : _lease(host), _cache(host) {}
  OFX::Host::ImageEffect::PluginCache& get() { return _cache; }
};

struct MondrianOpenFxDiscoveryOwner {
  MondrianOpenFx::Host host;
  OwnedImageEffectCache imageCache;
  MondrianOpenFxDiscoveryOwner() : imageCache(host) {}
};

static const char* deviceCapability(int backend) noexcept {
  switch (backend) {
    case MONDRIAN_OPENFX_RENDER_METAL_BUFFERS: return kOfxImageEffectPropMetalRenderSupported;
    case MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS: return kOfxImageEffectPropOpenCLRenderSupported;
    default: return nullptr;
  }
}

static bool requiresNativeGpu(const OFX::Host::ImageEffect::Base& effect,
                              const char* enabled = nullptr) {
  for (const auto* property : {
      kOfxImageEffectPropOpenGLRenderSupported,
      kOfxImageEffectPropCudaRenderSupported,
      kOfxImageEffectPropCudaStreamSupported,
      kOfxImageEffectPropMetalRenderSupported,
      kOfxImageEffectPropOpenCLRenderSupported,
  }) {
    if (enabled && std::strcmp(property, enabled) == 0) { continue; }
    if (effect.getProps().getStringProperty(property) == "needed") return true;
  }
  return false;
}

static bool admitsCpu(const OFX::Host::ImageEffect::Base& effect) {
  return effect.getProps().getStringProperty(kOfxImageEffectPropCPURenderSupported) == "true";
}

class DeviceQueues {
#ifdef MONDRIAN_OPENFX_METAL
  std::unique_ptr<MondrianOpenFx::MetalQueue> metal;
#endif
  std::unique_ptr<MondrianOpenFx::OpenClQueue> opencl;

public:
  bool open(MondrianOpenFx::Host& host, int backend,
            const MondrianOpenFxVulkanDevice* glDevice = nullptr, uint64_t dx12AdapterLuid = 0) {
    switch (backend) {
      case MONDRIAN_OPENFX_RENDER_CPU:
        return true;
#ifdef MONDRIAN_OPENFX_METAL
      case MONDRIAN_OPENFX_RENDER_METAL_BUFFERS:
        metal = std::make_unique<MondrianOpenFx::MetalQueue>();
        if (!metalHandle()) { return false; }
        break;
#endif
      case MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS:
        opencl = std::make_unique<MondrianOpenFx::OpenClQueue>(glDevice, dx12AdapterLuid);
        if (!opencl->handle()) { return false; }
        break;
      default:
        return false;
    }
    host.getProperties().setStringProperty(deviceCapability(backend), "true");
    return true;
  }

  void* metalHandle() const noexcept {
#ifdef MONDRIAN_OPENFX_METAL
    if (metal) { return metal->handle(); }
#endif
    return nullptr;
  }

#ifdef MONDRIAN_OPENFX_METAL
  const MondrianOpenFx::MetalQueue* metalQueue() const noexcept { return metal.get(); }
#endif
  MondrianOpenFx::OpenClQueue* openclQueue() const noexcept { return opencl.get(); }

  size_t idleFrameBytes() const noexcept {
    if (opencl) { return opencl->idleFrameBytes(); }
#ifdef MONDRIAN_OPENFX_METAL
    if (metal) { return metal->idleFrameBytes(); }
#endif
    return 0;
  }

  size_t idleFrameBytesFor(const MondrianOpenFx::DeviceFrameLayout& layout,
                           bool borrowedStaging) const noexcept {
    if (opencl) { return opencl->idleFrameBytesFor(layout, borrowedStaging); }
#ifdef MONDRIAN_OPENFX_METAL
    if (metal) { return metal->idleFrameBytesFor(layout); }
#endif
    return 0;
  }

  size_t releaseIdleFrame() noexcept {
    const size_t bytes = idleFrameBytes();
    if (opencl) { opencl->releaseIdleFrame(); }
#ifdef MONDRIAN_OPENFX_METAL
    if (metal) { metal->releaseIdleFrame(); }
#endif
    return bytes;
  }

  int backend() const noexcept {
    if (opencl && opencl->handle()) { return MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS; }
    if (metalHandle()) { return MONDRIAN_OPENFX_RENDER_METAL_BUFFERS; }
    return MONDRIAN_OPENFX_RENDER_CPU;
  }
};

extern "C" int mondrian_openfx_discovery_host_create(void** owner, const void** handle) noexcept {
  if (!owner || !handle) { return 2; }
  *owner = nullptr;
  *handle = nullptr;
  try {
    auto discovery = std::make_unique<MondrianOpenFxDiscoveryOwner>();
    *handle = discovery->host.getHandle();
    *owner = discovery.release();
    return 0;
  } catch (const ImageEffectHostBusy&) { return MONDRIAN_OPENFX_HOST_BUSY; }
  catch (...) { return 6; }
}

extern "C" void mondrian_openfx_discovery_host_destroy(void* owner) noexcept {
  delete static_cast<MondrianOpenFxDiscoveryOwner*>(owner);
}

static int stringMode(const OFX::Host::Property::Set& properties) {
  const auto& mode = properties.getStringProperty(kOfxParamPropStringMode);
  if (mode == kOfxParamStringIsSingleLine) { return 1; }
  if (mode == kOfxParamStringIsMultiLine) { return 2; }
  if (mode == kOfxParamStringIsFilePath) { return 3; }
  if (mode == kOfxParamStringIsDirectoryPath) { return 4; }
  if (mode == kOfxParamStringIsLabel) { return 5; }
  if (mode == kOfxParamStringIsRichTextFormat) { return 6; }
  return 0;
}

static bool admitsParameterDefaults(const OFX::Host::ImageEffect::Descriptor& descriptor) {
  size_t bytes = 0;
  if (descriptor.getParamList().size() > static_cast<size_t>(MondrianOpenFx::Host::kMaxParameters)) { return false; }
  for (const auto* parameter : descriptor.getParamList()) {
    if (MondrianOpenFx::doubleInterpretation(*parameter) == MondrianOpenFx::DoubleInterpretation::Unsupported ||
        MondrianOpenFx::spatialDefaultCoordinates(*parameter) == -2) { return false; }
    const auto& type = parameter->getType();
    if (type != kOfxParamTypeString && type != kOfxParamTypeStrChoice && type != kOfxParamTypeCustom) { continue; }
    const auto& props = parameter->getProperties();
    if (type == kOfxParamTypeCustom && parameter->getCanAnimate() &&
        (!descriptor.bytesStorageBudget() || !parameter->getIsPersistant() ||
         !props.getPointerProperty(kOfxParamPropCustomInterpCallbackV1))) return false;
    if (type == kOfxParamTypeString) {
      const int mode = stringMode(props);
      if (mode == 0) { return false; }
      if (mode == 3 || mode == 4) {
        const int exists = props.getIntProperty(kOfxParamPropStringFilePathExists);
        if (exists != 0 && exists != 1) { return false; }
      }
    }
    const auto& value = props.getStringProperty(kOfxParamPropDefault);
    if (value.size() > MONDRIAN_OPENFX_MAX_STRING_BYTES || value.find('\0') != std::string::npos ||
        value.size() > MONDRIAN_OPENFX_MAX_PARAMETER_STRING_BYTES - bytes) { return false; }
    bytes += value.size();
  }
  return true;
}

static OFX::Host::ImageEffect::ImageEffectPlugin* selectFilter(
    OFX::Host::ImageEffect::PluginCache& cache,
    OFX::Host::PluginBinary& binary,
    const char* identifier, uint32_t versionMajor, uint32_t versionMinor, int& selectionStatus)
{
  selectionStatus = 3;
  OFX::Host::ImageEffect::ImageEffectPlugin* selected = nullptr;
  for (int index = 0; index < binary.getNPlugins(); ++index) {
    OFX::Host::Plugin& candidate = binary.getPlugin(index);
    if (candidate.getIdentifier() != identifier ||
        static_cast<uint32_t>(candidate.getVersionMajor()) != versionMajor ||
        static_cast<uint32_t>(candidate.getVersionMinor()) != versionMinor) { continue; }
    // Exact duplicate headers are invalid. Selection never falls back to a
    // different version, and no foreign action precedes this decision.
    if (selected) { return nullptr; }
    selected = dynamic_cast<OFX::Host::ImageEffect::ImageEffectPlugin*>(&candidate);
    if (!selected) { return nullptr; }
  }
  if (!selected) { return nullptr; }
  if (!selected->getPluginHandle()) { selectionStatus = 7; return nullptr; }
  std::string reason;
  if (!cache.pluginSupported(selected, reason)) {
    std::cerr << reason << std::endl;
    return nullptr;
  }
  cache.confirmPlugin(selected);
  return selected;
}

static const char* selectedContextName(int context, bool namedInputs = false)
{
  switch (context) {
    case 0: return kOfxImageEffectContextFilter;
    case 1: return kOfxImageEffectContextGenerator;
    case 2: return kOfxImageEffectContextRetimer;
    case 3: return namedInputs ? kOfxImageEffectContextTransition : nullptr;
    case 4: return namedInputs ? kOfxImageEffectContextGeneral : nullptr;
    default: return nullptr;
  }
}

static bool accepted(OfxStatus status)
{
  return status == kOfxStatOK || status == kOfxStatReplyDefault;
}

static int frameOrder(const OFX::Host::ImageEffect::Base& effect)
{
  return effect.getProps().getIntProperty(kOfxImageEffectInstancePropSequentialRender);
}

static bool admitsFrameOrder(const OFX::Host::ImageEffect::Base& effect, bool allowsRequired)
{
  const int order = frameOrder(effect);
  return order == 0 || order == 2 || (order == 1 && allowsRequired);
}

static bool readInstancePolicy(const OFX::Host::ImageEffect::Base& effect,
                               MondrianOpenFxInstancePolicy& policy)
{
  const int single = effect.getProps().getIntProperty(kOfxImageEffectPluginPropSingleInstance);
  if (single != 0 && single != 1) return false;
  const auto& safety = effect.getRenderThreadSafety();
  const bool exclusive = safety == kOfxImageEffectRenderUnsafe;
  if (!exclusive && safety != kOfxImageEffectRenderInstanceSafe &&
      safety != kOfxImageEffectRenderFullySafe) return false;
  policy = {single, exclusive ? 1 : 0};
  return true;
}

static bool admitsDeviceDepth(int depth) noexcept {
  return depth == MONDRIAN_OPENFX_DEPTH_FLOAT || depth == MONDRIAN_OPENFX_DEPTH_HALF;
}

static bool admitsDeviceFilter(const OFX::Host::ImageEffect::Base& effect, int backend) {
  const char* capability = deviceCapability(backend);
  if (!capability) { return false; }
  const auto support = effect.getProps().getStringProperty(capability);
  return (support == "true" || support == "needed") && !requiresNativeGpu(effect, capability) &&
      !effect.temporalAccess() && admitsFrameOrder(effect, false) &&
      (effect.isPixelDepthSupported(kOfxBitDepthFloat) ||
       effect.isPixelDepthSupported(kOfxBitDepthHalf));
}

static bool admitsImageClips(const OFX::Host::ImageEffect::Base& effect,
                             const OFX::Host::ImageEffect::ClipBase* source,
                             const OFX::Host::ImageEffect::ClipBase* output,
                             bool generator)
{
  if (!output || output->temporalAccess()) { return false; }
  if (generator) { return !effect.temporalAccess() && (!source || source->isOptional()); }
  return output->isSupportedComponent(kOfxImageComponentRGBA) &&
      source && (!source->temporalAccess() || effect.temporalAccess());
}

template<class Lookup>
static bool admitsNamedTransition(const OFX::Host::ImageEffect::Base& effect,
                                 Lookup clip, const MondrianOpenFx::FrameState* frame = nullptr)
{
  const auto* output = clip(kOfxImageEffectOutputClipName);
  if (!output || output->temporalAccess() || !output->isSupportedComponent(kOfxImageComponentRGBA) ||
      (frame && frame->namedInputs.size() != 2)) { return false; }
  for (const char* name : {kOfxImageEffectTransitionSourceFromClipName, kOfxImageEffectTransitionSourceToClipName}) {
    const auto* source = clip(name);
    if (!source || (source->temporalAccess() && !effect.temporalAccess())) { return false; }
    // Description has declarations, not current pictures. Runtime admission
    // additionally checks the actual per-input representation and geometry.
    if (!frame) { continue; }
    const auto* metadata = frame->namedInputs.metadata(name);
    if (!metadata || metadata->components != MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA) { return false; }
    if (metadata->par != frame->info.pixel_aspect_ratio &&
        !effect.getProps().getIntProperty(kOfxImageEffectPropSupportsMultipleClipPARs)) { return false; }
    const auto& geometry = metadata->current;
    if (!effect.supportsMultiResolution() && (geometry.x != 0 || geometry.y != 0 ||
        geometry.width != frame->info.width || geometry.height != frame->info.height ||
        metadata->par != frame->info.pixel_aspect_ratio)) { return false; }
  }
  return true;
}

static bool admitsTransitionDescriptor(const OFX::Host::ImageEffect::Descriptor& effect,
                                      const MondrianOpenFx::FrameState* frame = nullptr)
{
  const auto& clips = effect.getClips();
  const auto lookup = [&clips](const char* name) -> const OFX::Host::ImageEffect::ClipBase* {
    const auto found = clips.find(name); return found == clips.end() ? nullptr : found->second;
  };
  if (!admitsNamedTransition(effect, lookup, frame)) { return false; }
  for (const auto& entry : clips) {
    if (entry.second->temporalAccess() && !effect.temporalAccess()) { return false; }
    if (entry.first != kOfxImageEffectOutputClipName &&
        entry.first != kOfxImageEffectTransitionSourceFromClipName &&
        entry.first != kOfxImageEffectTransitionSourceToClipName &&
        !entry.second->isOptional()) { return false; }
  }
  return true;
}

// The table binds declared Clip names; using it does not change the context's
// input role. Filter/Retimer still have exactly one Source, independently of
// the caller's output viewport and of whether current pixels are present.
static bool sourceTableMatchesFrameInfo(const MondrianOpenFxNamedInput* inputs, size_t count,
                                        const MondrianOpenFxFrameInfo& info) noexcept
{
  return inputs && count == 1 && inputs[0].clip_name && inputs[0].clip_name_length == 6 &&
      std::memcmp(inputs[0].clip_name, "Source", 6) == 0 && inputs[0].alpha == info.source_alpha &&
      inputs[0].components == MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA &&
      inputs[0].current.pixelAspectRatio == info.pixel_aspect_ratio;
}

static bool admitsSingleSourceBinding(const OFX::Host::ImageEffect::Base& effect,
                                     const MondrianOpenFx::FrameState* frame)
{
  if (!frame || !frame->namedInputs.configured()) { return true; }
  const auto* source = frame->namedInputs.metadata(kOfxImageEffectSimpleSourceClipName);
  if (frame->namedInputs.size() != 1 || !source || source->alpha != frame->info.source_alpha ||
      source->components != MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA || source->par != frame->info.pixel_aspect_ratio) { return false; }
  const auto& geometry = source->current;
  return effect.supportsMultiResolution() || (geometry.x == 0 && geometry.y == 0 &&
      geometry.width == frame->info.width && geometry.height == frame->info.height);
}

static bool admitsImageClips(const OFX::Host::ImageEffect::Descriptor& effect, bool generator = false,
                             const MondrianOpenFx::FrameState* frame = nullptr)
{
  // Admission runs after DescribeInContext. A Generator may declare optional
  // inputs; only Filter Source and Output acquire image bindings in this host.
  const auto& clips = effect.getClips();
  const auto source = clips.find(kOfxImageEffectSimpleSourceClipName);
  const auto output = clips.find(kOfxImageEffectOutputClipName);
  if (!admitsImageClips(effect,
      source == clips.end() ? nullptr : source->second,
      output == clips.end() ? nullptr : output->second, generator)) { return false; }
  for (const auto& entry : clips) {
    if (entry.second->temporalAccess() && !effect.temporalAccess()) { return false; }
    if (entry.first != kOfxImageEffectOutputClipName &&
        (generator || entry.first != kOfxImageEffectSimpleSourceClipName) &&
        !entry.second->isOptional()) { return false; }
  }
  return admitsSingleSourceBinding(effect, frame);
}

// General has no mandated input names/count. The immutable connected table,
// not packet order or a Transition convention, chooses each native clip.
// Missing optional clips remain disconnected; connected absence has metadata.
template<class NextClip>
static bool admitsNamedGeneral(const OFX::Host::ImageEffect::Base& effect,
                               size_t count, NextClip next,
                               const MondrianOpenFx::FrameState* frame = nullptr)
{
  if (frame && !frame->namedInputs.configured()) { return false; }
  bool output = false;
  size_t connected = 0;
  for (size_t index = 0; index < count; ++index) {
    const auto* clip = next();
    if (!clip || (clip->temporalAccess() && !effect.temporalAccess())) { return false; }
    if (clip->getName() == kOfxImageEffectOutputClipName) {
      if (clip->temporalAccess()) { return false; }
      output = true;
      continue;
    }
    if (!frame) { continue; } // Describe has declarations, not connected images.
    const auto* metadata = frame->namedInputs.metadata(clip->getName());
    if (!metadata) {
      if (!clip->isOptional()) { return false; }
      continue;
    }
    ++connected;
    const auto* components = MondrianOpenFx::componentName(metadata->components);
    if (!components || !clip->isSupportedComponent(components) ||
        (metadata->par != frame->info.pixel_aspect_ratio &&
         !effect.getProps().getIntProperty(kOfxImageEffectPropSupportsMultipleClipPARs))) { return false; }
    const auto& geometry = metadata->current;
    if (!effect.supportsMultiResolution() && (geometry.x != 0 || geometry.y != 0 ||
        geometry.width != frame->info.width || geometry.height != frame->info.height ||
        metadata->par != frame->info.pixel_aspect_ratio)) { return false; }
  }
  // Also refuse an input name absent from the descriptor, not just missing
  // required clips. The table already rejects duplicate names and Output.
  return output && (!frame || connected == frame->namedInputs.size());
}

static bool admitsGeneralDescriptor(const OFX::Host::ImageEffect::Descriptor& effect,
                                    const MondrianOpenFx::FrameState* frame = nullptr)
{
  const auto& clips = effect.getClips();
  auto next = clips.begin();
  return admitsNamedGeneral(effect, clips.size(), [&] { return (next++)->second; }, frame);
}

static bool admitsImageClips(OFX::Host::ImageEffect::Instance& effect,
                             const MondrianOpenFx::FrameState* frame = nullptr)
{
  if (effect.getContext() == kOfxImageEffectContextGeneral) {
    const int count = effect.getNClips();
    int index = 0;
    return frame && count >= 0 && admitsNamedGeneral(effect, size_t(count), [&] { return effect.getNthClip(index++); }, frame);
  }
  if (effect.getContext() == kOfxImageEffectContextTransition) {
    return frame && admitsNamedTransition(effect, [&effect](const char* name) { return effect.getClip(name); }, frame);
  }
  return admitsSingleSourceBinding(effect, frame) && admitsImageClips(effect,
      effect.getClip(kOfxImageEffectSimpleSourceClipName),
      effect.getClip(kOfxImageEffectOutputClipName), effect.getContext() == kOfxImageEffectContextGenerator);
}

static int loadFrame(MondrianOpenFx::FrameState& state, const void* input,
                     size_t frameBytes, const MondrianOpenFxFrameInfo& info, bool inputless = false)
{
  if ((inputless ? input != nullptr : input == nullptr) || info.source_alpha < 0 || info.source_alpha > 2 || info.width <= 0 || info.height <= 0 ||
      info.width > MondrianOpenFx::kMaximumRasterAxis ||
      info.height > MondrianOpenFx::kMaximumRasterAxis ||
      info.project_width == 0 || info.project_height == 0 ||
      !std::isfinite(info.project_pixel_aspect_ratio) || info.project_pixel_aspect_ratio <= 0.0 ||
      !std::isfinite(static_cast<double>(info.project_width) * info.project_pixel_aspect_ratio) ||
      !std::isfinite(info.frame_rate) ||
      !std::isfinite(info.pixel_aspect_ratio) || info.frame_rate <= 0.0 ||
      info.pixel_aspect_ratio <= 0.0 ||
      !MondrianOpenFx::admitsFrameSample(info.first_frame, info.last_frame, info.frame)) { return 2; }
  OfxRectD canonical{};
  if (!MondrianOpenFx::canonicalRegionOfDefinition({0, 0, info.width, info.height},
      info.pixel_aspect_ratio, {info.render_scale[0], info.render_scale[1]}, canonical)) { return 2; }
  const size_t pixels = size_t(info.width) * size_t(info.height);
  if (frameBytes != pixels * sizeof(OfxRGBAColourF)) { return 2; }
  if (reinterpret_cast<uintptr_t>(input) % alignof(OfxRGBAColourF) != 0) { return 2; }
  const auto* data = static_cast<const OfxRGBAColourF*>(input);
  if (!inputless && !MondrianOpenFx::admitsFloatRgbaInput(data, pixels, info.source_alpha)) { return 2; }
  state.input = data;
  state.pixelCount = pixels;
  state.info = info;
  state.outputRodReady = false;
  state.outputPixelCount = 0;
  return 0;
}



template<class Base, class T, size_t N>
static OfxStatus readTuple(OFX::Host::Param::Instance* parameter, std::array<double, 4>& output) {
  auto* tuple = dynamic_cast<Base*>(parameter);
  if (!tuple) { return kOfxStatErrValue; }
  std::array<T, N> value{};
  OfxStatus status;
  if constexpr (N == 2) { status = tuple->get(value[0], value[1]); }
  else if constexpr (N == 3) { status = tuple->get(value[0], value[1], value[2]); }
  else { status = tuple->get(value[0], value[1], value[2], value[3]); }
  if (status != kOfxStatOK) { return status; }
  for (size_t index = 0; index < N; ++index) { output[index] = value[index]; }
  return kOfxStatOK;
}

template<class Base, class T, size_t N>
static OfxStatus writeTuple(OFX::Host::Param::Instance* parameter, const std::array<double, 4>& values) {
  auto* tuple = dynamic_cast<Base*>(parameter);
  if (!tuple) { return kOfxStatErrValue; }
  std::array<T, N> value{};
  for (size_t index = 0; index < N; ++index) {
    if (!std::isfinite(values[index])) { return kOfxStatErrValue; }
    if constexpr (std::is_same_v<T, int>) {
      if (std::trunc(values[index]) != values[index] || values[index] < std::numeric_limits<int>::min() ||
          values[index] > std::numeric_limits<int>::max()) { return kOfxStatErrValue; }
    }
    value[index] = static_cast<T>(values[index]);
  }
  if constexpr (N == 2) { return tuple->set(value[0], value[1]); }
  else if constexpr (N == 3) { return tuple->set(value[0], value[1], value[2]); }
  else { return tuple->set(value[0], value[1], value[2], value[3]); }
}

static OfxStatus readCompound(OFX::Host::Param::Instance* parameter, int kind, std::array<double, 4>& values) {
  switch (kind) {
    case 7: return readTuple<OFX::Host::Param::Double2DInstance, double, 2>(parameter, values);
    case 8: return readTuple<OFX::Host::Param::Double3DInstance, double, 3>(parameter, values);
    case 9: return readTuple<OFX::Host::Param::RGBInstance, double, 3>(parameter, values);
    case 10: return readTuple<OFX::Host::Param::RGBAInstance, double, 4>(parameter, values);
    case 11: return readTuple<OFX::Host::Param::Integer2DInstance, int, 2>(parameter, values);
    case 12: return readTuple<OFX::Host::Param::Integer3DInstance, int, 3>(parameter, values);
    default: return kOfxStatErrValue;
  }
}

static OfxStatus writeCompound(OFX::Host::Param::Instance* parameter, int kind, const std::array<double, 4>& values) {
  switch (kind) {
    case 7: return writeTuple<OFX::Host::Param::Double2DInstance, double, 2>(parameter, values);
    case 8: return writeTuple<OFX::Host::Param::Double3DInstance, double, 3>(parameter, values);
    case 9: return writeTuple<OFX::Host::Param::RGBInstance, double, 3>(parameter, values);
    case 10: return writeTuple<OFX::Host::Param::RGBAInstance, double, 4>(parameter, values);
    case 11: return writeTuple<OFX::Host::Param::Integer2DInstance, int, 2>(parameter, values);
    case 12: return writeTuple<OFX::Host::Param::Integer3DInstance, int, 3>(parameter, values);
    default: return kOfxStatErrValue;
  }
}

enum class ParameterChange { Unchanged, Author, Time };

struct ParameterUpdate {
  OFX::Host::Param::Instance* parameter;
  int kind;
  std::array<double, 4> value;
  ParameterChange change;
  std::string stringValue;
  std::shared_ptr<const OFX::Host::Param::BytesStorage> stagedBytes;
#ifdef OFX_SUPPORTS_PARAMETRIC
  MondrianOpenFx::ParametricHandle stagedParametric{nullptr, mondrian_openfx_parametric_free};
#endif

  ParameterUpdate(OFX::Host::Param::Instance* parameter_, int kind_,
                  std::array<double, 4> value_, bool valueChanged,
                  std::string stringValue_ = {})
    : parameter(parameter_), kind(kind_), value(value_),
      change(valueChanged ? ParameterChange::Author : ParameterChange::Unchanged),
      stringValue(std::move(stringValue_)) {}
};

// Invocation-local metadata, not another image/resource owner. It becomes valid
// only after the same instance's parameter, preference and RoD actions succeed.
struct PreparedFrameDomain {
  int outputAlpha = MONDRIAN_OPENFX_ALPHA_INVALID;
  OfxRectD canonicalRod{};
  OfxRectI pixelRod{};
  size_t pixelCount = 0;
  MondrianOpenFxOutputDomain domain() const noexcept {
    return {{canonicalRod.x1, canonicalRod.y1, canonicalRod.x2, canonicalRod.y2},
            {pixelRod.x1, pixelRod.y1, pixelRod.x2, pixelRod.y2}};
  }
};

static bool hasTransitionSnapshot(const MondrianOpenFxParameter* parameters, int count) noexcept {
  if (!parameters || count <= 0 || count > MondrianOpenFx::Host::kMaxParameters) { return false; }
  bool found = false;
  for (int i = 0; i < count; ++i) {
    const auto& value = parameters[i];
    if (!value.name || std::strcmp(value.name, kOfxImageEffectTransitionParamName) != 0) { continue; }
    if (found || value.kind != 1 || value.query_mode < 0 || value.query_mode > 2 ||
        !std::isfinite(value.value[0]) || value.value[0] < 0.0 || value.value[0] > 1.0) { return false; }
    found = true;
  }
  return found;
}

struct AuxiliaryControlBorrow final {
  MondrianOpenFx::AuxSuite& suite;
  AuxiliaryControlBorrow(MondrianOpenFx::AuxSuite& value, const MondrianOpenFxInvocationControl* control) : suite(value) {
    suite.bindControl(control);
  }
  ~AuxiliaryControlBorrow() { suite.bindControl(nullptr); }
  AuxiliaryControlBorrow(const AuxiliaryControlBorrow&) = delete;
  AuxiliaryControlBorrow& operator=(const AuxiliaryControlBorrow&) = delete;
};

struct RenderAccess {
  const MondrianOpenFxInvocationControl* control;
  bool granted;
  RenderAccess(const MondrianOpenFxInvocationControl* invocation, bool exclusive)
      : control(exclusive && invocation && invocation->render_access ? invocation : nullptr),
        granted(!control || control->render_access(control->context, 1) == 1) {}
  ~RenderAccess() {
    if (control && granted) { control->render_access(control->context, 0); }
  }
  RenderAccess(const RenderAccess&) = delete;
  RenderAccess& operator=(const RenderAccess&) = delete;
};

// Only the synchronous action thread may borrow its session's idle suite.
// Callbacks already running on suite or plugin threads stay serial.
static thread_local MondrianOpenFx::Host* sourceScanOwner = nullptr;

extern "C" bool mondrian_openfx_scan_source(OfxThreadFunctionV1* scan, void* context) noexcept {
  return sourceScanOwner && sourceScanOwner->scanSource(scan, context);
}

// Declared in lifetime order: the instance dies before its plugin binary,
// API handler, cache, host and frame facts. No global cache keeps raw handlers.
struct MondrianOpenFxSession {
  class CallbackGrant {
    MondrianOpenFx::Host& host;
    const unsigned previous;
    MondrianOpenFx::Host* const outer = sourceScanOwner;
  public:
    CallbackGrant(MondrianOpenFx::Host& owner, unsigned width) noexcept
        : host(owner), previous(owner.exchangeCallbackWidth(width)) {
      sourceScanOwner = previous ? &host : nullptr;
    }
    explicit operator bool() const noexcept { return previous != 0; }
    ~CallbackGrant() {
      sourceScanOwner = outer;
      if (previous && host.exchangeCallbackWidth(previous) == 0) { std::terminate(); }
    }
  };
  struct SequentialRender {
    enum class Phase { Pending, Rendering, Closed };
    int64_t first;
    int64_t last;
    int64_t next;
    double frameRate;
    OfxPointD scale;
    Phase phase = Phase::Pending;
  };
  struct InteractiveRender {};
  using RenderState = std::variant<std::monostate, SequentialRender, InteractiveRender>;

  MondrianOpenFx::FrameState frame;
  MondrianOpenFx::Host host;
  OFX::Host::PluginCache cache;
  OwnedImageEffectCache imageCache;
  DeviceQueues queues;
  std::unique_ptr<SelectedBinaryBootstrap> bootstrap;
  std::unique_ptr<SelectedPluginBinary> binary;
  std::unique_ptr<MondrianOpenFx::LegacyGlSurface> legacyViewerSurface;
  bool discardPreparedLegacyViewer = false;
  std::unique_ptr<OFX::Host::ImageEffect::Instance> instance;
  RenderState renderState;
  const bool viewerOverlayActions;
  bool failed = false;
  bool exclusiveRender = false;
  bool generator = false;
  // A changed binding can precede a rejected parameter snapshot. The plugin
  // still needs this notification on the next accepted snapshot; the flag is
  // notification debt, not another source of image/parameter state.
  bool inputClipChangePending = false;
  // Authored values installed before Create may need change notifications on
  // the first frame when Create did not yet materialize a requested menu key.
  std::set<std::string> startupChoiceChanges;

  explicit MondrianOpenFxSession(
      MondrianOpenFx::Host::InputProfile profile = MondrianOpenFx::Host::InputProfile::SingleSource,
      MondrianOpenFx::Host::OverlaySupport overlays = MondrianOpenFx::Host::OverlaySupport::Disabled,
      bool viewerActions = false, unsigned callbackWorkers = 1, size_t parameterBytesBudget = 0,
      const MondrianOpenFxInvocationControl* control = nullptr)
      : host(profile, overlays, callbackWorkers, parameterBytesBudget,
             control ? control->context : nullptr, control ? control->acquire_suite_memory : nullptr),
        imageCache(host), viewerOverlayActions(viewerActions) {
    if (!host.exchangeCallbackWidth(1)) { std::terminate(); }
    cache.setCacheVersion("mondrian-openfx-v1");
    imageCache.get().registerInCache(cache);
  }

  void* metalQueueHandle() const noexcept { return queues.metalHandle(); }

  bool admitsImageBackend(const OFX::Host::ImageEffect::Base& effect) const {
    return queues.backend() != MONDRIAN_OPENFX_RENDER_CPU || admitsCpu(effect);
  }

  bool backendUnavailable(const OFX::Host::ImageEffect::Base& effect) const {
    const int backend = queues.backend();
    return backend == MONDRIAN_OPENFX_RENDER_CPU ?
        requiresNativeGpu(effect) : !admitsDeviceFilter(effect, backend);
  }

  bool allowsRequiredFrameOrder() const {
    return !std::holds_alternative<std::monostate>(renderState);
  }

  OfxStatus endSequentialRender(SequentialRender& render) {
    render.phase = SequentialRender::Phase::Closed;
    return instance->endRenderAction(render.first, render.last, 1.0,
                                     false, render.scale, true, false);
  }

  void finishSequentialRender() noexcept {
    // A stopped run can close between frames. FrameBorrow has released image
    // addresses; the native instance and query owners live through End.
    auto* sequential = std::get_if<SequentialRender>(&renderState);
    if (sequential && sequential->phase == SequentialRender::Phase::Rendering) {
      try { endSequentialRender(*sequential); } catch (...) { /* native teardown continues */ }
    }
  }

  template<class Action>
  OfxStatus withViewerContext(Action action) noexcept {
    if (!legacyViewerSurface) return action();
    struct Call {
      Action& action;
      OfxStatus result = kOfxStatFailed;
    } call{action};
    const bool called = legacyViewerSurface->withCurrent([](void* opaque) {
      auto& call = *static_cast<Call*>(opaque);
      call.result = call.action();
      return true;
    }, &call);
    return called ? call.result : kOfxStatFailed;
  }

  OfxStatus closeViewer(MondrianOpenFx::FilterEffectInstance& filter) noexcept {
    if (!filter.hasViewerOverlay()) {
      // No Interact was created by preparation. A selection change must
      // not wait on a driver call; the native session still owns its loan.
      discardPreparedLegacyViewer = legacyViewerSurface && legacyViewerSurface->isPreparing();
      if (!discardPreparedLegacyViewer) legacyViewerSurface.reset();
      return kOfxStatReplyDefault;
    }
    const auto status = withViewerContext([&] { return filter.closeViewerOverlay(); });
    if (!filter.hasViewerOverlay()) legacyViewerSurface.reset();
    return status;
  }

  void closeActions() noexcept {
    finishSequentialRender();
    if (legacyViewerSurface) {
      if (auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(instance.get())) {
        closeViewer(*filter);
      }
    }
    instance.reset();
    legacyViewerSurface.reset();
    // The selected binary dispatches Unload on destruction. The bootstrap
    // still pins the module and leaves the host alive for final loader release.
    binary.reset();
  }

  ~MondrianOpenFxSession() { closeActions(); }

  std::array<const char*, MondrianOpenFx::NamedInputs::maximumInputs + 1> connectedClipNames() const noexcept {
    std::array<const char*, MondrianOpenFx::NamedInputs::maximumInputs + 1> names{};
    size_t count = 0;
    if (frame.namedInputs.configured()) {
      for (size_t index = 0; index < frame.namedInputs.size(); ++index) {
        names[count++] = frame.namedInputs.metadataAt(index)->name.c_str();
      }
    } else if (!generator) {
      names[count++] = kOfxImageEffectSimpleSourceClipName;
    }
    names[count] = kOfxImageEffectOutputClipName;
    return names;
  }

  int applyParameters(const MondrianOpenFxParameter* parameters, int count,
                      bool notify, bool timeChanged, bool clipsChanged,
                      std::vector<ParameterUpdate>* beforeCreate = nullptr) {
    if (count < 0 || count > MondrianOpenFx::Host::kMaxParameters || (count != 0 && !parameters)) { return 2; }
    std::map<std::string, const MondrianOpenFxParameter*> authored;
    for (int index = 0; index < count; ++index) {
      const auto& value = parameters[index];
      if (!value.name || (value.query_mode < 0 || value.query_mode > 2) ||
          (value.query_mode == 2 && (!value.query || !value.query_context || value.query_revision == 0)) ||
          (value.query_mode != 2 && (value.query || value.query_context || value.query_revision != 0)) || !std::all_of(value.value, value.value + 4, [](double channel) { return std::isfinite(channel); }) ||
          !authored.emplace(value.name, &value).second ||
          !instance->getParam(value.name)) { return 4; }
    }
    std::map<std::string, MondrianOpenFx::ParameterSource> sources;
    std::map<std::string, MondrianOpenFx::ParameterSource> deferredSources;
    std::vector<ParameterUpdate> updates;
    std::vector<ParameterUpdate> deferredUpdates;
    size_t stringBytes = 0;
    bool confirmedPrivateSync = false;
    bool changed = clipsChanged;
    for (const auto& entry : instance->getParams()) {
      auto* parameter = entry.second;
      const auto& type = parameter->getType();
      if (type == kOfxParamTypeGroup || type == kOfxParamTypePage ||
          type == kOfxParamTypePushButton) {
        if (authored.count(entry.first)) { return 4; }
        continue;
      }
      const auto found = authored.find(entry.first);
      const auto* value = found == authored.end() ? nullptr : found->second;
      if (type == kOfxParamTypeCustom && !parameter->getIsPersistant()) {
        if (value) { return 4; }
        continue;
      }
      bool deferChoice = false;
      const auto& properties = parameter->getProperties();
      if (value && value->query_mode == 2 && !properties.getIntProperty(kOfxParamPropAnimates)) { return 4; }
      const int confirmation = value ? value->viewer_edit_confirmed : 0;
      if (confirmation < 0 || confirmation > 2) { return 4; }
      const bool keyReplay = confirmation != 0 &&
          ((value->kind == MONDRIAN_OPENFX_PARAMETER_BYTES && value->query_mode == 2) ||
           (value->kind == MONDRIAN_OPENFX_PARAMETER_PARAMETRIC &&
            (value->query_mode == 2 || frame.curveParameter(entry.first))));
      if (confirmation != 0 && !keyReplay && value->query_mode != 0) { return 4; }
      confirmedPrivateSync |= confirmation == 2 ||
          (confirmation == 1 && parameter->getType() == kOfxParamTypeCustom);
      if (auto* scalar = dynamic_cast<MondrianOpenFx::DoubleParameter*>(parameter)) {
        const double target = value ? value->value[0] : scalar->defaultValue();
        double current = 0.0;
        if ((value && value->kind != 1) || !std::isfinite(target) ||
            target < properties.getDoubleProperty(kOfxParamPropMin) ||
            target > properties.getDoubleProperty(kOfxParamPropMax) ||
            scalar->get(current) != kOfxStatOK) { return 4; }
        updates.push_back({parameter, 1, {target}, current != target});
      } else if (auto* scalar = dynamic_cast<OFX::Host::Param::BooleanInstance*>(parameter)) {
        const double target = value ? value->value[0] :
            properties.getIntProperty(kOfxParamPropDefault);
        bool current = false;
        if ((value && value->kind != 2) || (target != 0.0 && target != 1.0) ||
            scalar->get(current) != kOfxStatOK) { return 4; }
        updates.push_back({parameter, 2, {target}, current != (target == 1.0)});
      } else if (auto* scalar = dynamic_cast<OFX::Host::Param::IntegerInstance*>(parameter)) {
        const double target = value ? value->value[0] : properties.getIntProperty(kOfxParamPropDefault);
        int current = 0;
        if ((value && value->kind != 3) || !std::isfinite(target) || std::trunc(target) != target ||
            target < properties.getIntProperty(kOfxParamPropMin) || target > properties.getIntProperty(kOfxParamPropMax) ||
            scalar->get(current) != kOfxStatOK) { return 4; }
        updates.push_back({parameter, 3, {target}, current != target});
      } else if (auto* choice = dynamic_cast<MondrianOpenFx::ChoiceParameter*>(parameter)) {
        const double target = value ? value->value[0] : properties.getIntProperty(kOfxParamPropDefault);
        const int options = properties.getDimension(kOfxParamPropChoiceOption);
        if ((value && value->kind != 4) || !std::isfinite(target) || std::trunc(target) != target ||
            target < 0 || target >= MONDRIAN_OPENFX_MAX_CHOICE_OPTIONS) { return 4; }
        if (value && value->query_mode == 2 &&
            !frame.admitsChoiceDomain(options, value->query, value->query_context)) { return 7; }
        if (!choice->admitsOrdinal(static_cast<int>(target))) {
          if (!value) { return 4; }
          if (beforeCreate) {
            beforeCreate->emplace_back(parameter, 4, std::array<double, 4>{target}, false);
            continue;
          }
          if (!notify) { return 4; }
          deferChoice = true;
        }
        updates.push_back({parameter, 4, {target}, choice->currentOrdinal() != target});
      } else if (MondrianOpenFx::numericParameterLayout(type).kind >= 7) {
        const auto layout = MondrianOpenFx::numericParameterLayout(type);
        std::array<double, 4> target{}, current{};
        std::array<double, 2> defaults{};
        const bool usesProjectDefault = !value && layout.kind == 7 &&
            MondrianOpenFx::spatialDefaultCoordinates(*parameter) == 1;
        if (usesProjectDefault) {
          const auto* tuple = dynamic_cast<MondrianOpenFx::NumericTupleParameter<OFX::Host::Param::Double2DInstance, double, 2>*>(parameter);
          if (!tuple) { return 4; }
          defaults = tuple->defaults();
        }
        if ((value && value->kind != layout.kind) || readCompound(parameter, layout.kind, current) != kOfxStatOK) { return 4; }
        for (int index = 0; index < layout.dimensions; ++index) {
          const double minimum = layout.integer ? properties.getIntProperty(kOfxParamPropMin, index)
                                                : properties.getDoubleProperty(kOfxParamPropMin, index);
          const double maximum = layout.integer ? properties.getIntProperty(kOfxParamPropMax, index)
                                                : properties.getDoubleProperty(kOfxParamPropMax, index);
          target[index] = value ? value->value[index] : usesProjectDefault ? defaults[index] : layout.integer
              ? properties.getIntProperty(kOfxParamPropDefault, index)
              : properties.getDoubleProperty(kOfxParamPropDefault, index);
          if (!std::isfinite(target[index]) || target[index] < minimum || target[index] > maximum ||
              (layout.integer && std::trunc(target[index]) != target[index])) { return 4; }
        }
        updates.push_back({parameter, layout.kind, target, current != target});
      } else if (type == kOfxParamTypeStrChoice) {
        auto* choice = dynamic_cast<MondrianOpenFx::StrChoiceParameter*>(parameter);
        if (!choice || (value && (value->kind != 5 || !value->payload || value->payload_length > MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES))) { return 4; }
        std::string target = value ? std::string(static_cast<const char*>(value->payload), value->payload_length)
                                  : properties.getStringProperty(kOfxParamPropDefault);
        const int options = properties.getDimension(kOfxParamPropChoiceEnum);
        if (options < 1 || options != properties.getDimension(kOfxParamPropChoiceOption)) { return 4; }
        if (!value && target.empty()) { target = properties.getStringProperty(kOfxParamPropChoiceEnum, 0); }
        if (target.empty() || target.size() > MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES ||
            target.find('\0') != std::string::npos ||
            target.size() > MONDRIAN_OPENFX_MAX_PARAMETER_STRING_BYTES - stringBytes) { return 4; }
        if (!choice->admitsKey(target)) {
          if (!value) { return 4; }
          if (beforeCreate) {
            stringBytes += target.size();
            beforeCreate->emplace_back(parameter, 5, std::array<double, 4>{}, false, std::move(target));
            continue;
          }
          if (!notify) { return 4; }
          deferChoice = true;
        }
        updates.push_back({parameter, 5, {0.0}, choice->currentKey() != target, std::move(target)});
      } else if (type == kOfxParamTypeBytes ||
                 dynamic_cast<MondrianOpenFx::AnimatedCustomParameter*>(parameter)) {
        // A static Bytes packet may omit an unchanged value. Once a curve
        // retires, still publish the change of source and animation properties.
        if (!value && frame.constantParameter(entry.first)) continue;
        auto* bytes = dynamic_cast<OFX::Host::Param::BytesInstance*>(parameter);
        if (!bytes || (value && (value->kind != MONDRIAN_OPENFX_PARAMETER_BYTES ||
            value->query_mode == 1)) ||
            (confirmation != 0 && !parameter->getIsPersistant())) return 4;
        std::shared_ptr<const OFX::Host::Param::BytesStorage> staged;
        if (value) {
          const OfxBytes target{static_cast<const unsigned char*>(value->payload), value->payload_length};
          if (type == kOfxParamTypeCustom && (target.length > MONDRIAN_OPENFX_MAX_STRING_BYTES ||
              (target.length && (!target.data || std::memchr(target.data, 0, target.length))))) return 4;
          if (bytes->stageHostValue(target, staged, MONDRIAN_OPENFX_MAX_PARAMETER_BYTES) != kOfxStatOK) return 4;
        }
        updates.emplace_back(parameter, MONDRIAN_OPENFX_PARAMETER_BYTES, std::array<double, 4>{},
                             static_cast<bool>(staged));
        updates.back().stagedBytes = std::move(staged);
#ifdef OFX_SUPPORTS_PARAMETRIC
      } else if (auto* curve = dynamic_cast<MondrianOpenFx::ParametricParameter*>(parameter)) {
        if (value && (value->kind != MONDRIAN_OPENFX_PARAMETER_PARAMETRIC ||
            value->query_mode == 1 || !value->payload || value->payload_length)) return 4;
        const auto* target = value ? static_cast<const MondrianOpenFxParametricCurves*>(value->payload) :
            curve->defaults();
        if (!mondrian_openfx_parametric_matches(curve->defaults(), target, 0)) return 4;
        const bool changed = !mondrian_openfx_parametric_matches(curve->curves(), target, 1);
        updates.emplace_back(parameter, MONDRIAN_OPENFX_PARAMETER_PARAMETRIC,
                             std::array<double, 4>{}, changed);
        if (changed) {
          updates.back().stagedParametric.reset(mondrian_openfx_parametric_clone(target));
          if (!updates.back().stagedParametric) return 4;
        }
#endif
      } else if (type == kOfxParamTypeString || type == kOfxParamTypeCustom) {
        const bool custom = type == kOfxParamTypeCustom;
        auto* text = dynamic_cast<OFX::Host::Param::StringInstance*>(parameter);
        if (!text || (value && (value->kind != (custom ? 13 : 6) || !value->payload ||
            value->payload_length > MONDRIAN_OPENFX_MAX_STRING_BYTES ||
            (custom && value->query_mode != 0)))) { return 4; }
        std::string target = value ? std::string(static_cast<const char*>(value->payload), value->payload_length)
                                  : properties.getStringProperty(kOfxParamPropDefault);
        std::string current;
        if (target.size() > MONDRIAN_OPENFX_MAX_STRING_BYTES || target.find('\0') != std::string::npos ||
            text->get(current) != kOfxStatOK) { return 4; }
        updates.push_back({parameter, 6, {0.0}, current != target, std::move(target)});
      } else { return 7; }
      if (updates.back().kind == 5 || updates.back().kind == 6) {
        const size_t bytes = updates.back().stringValue.size();
        if (bytes > MONDRIAN_OPENFX_MAX_PARAMETER_STRING_BYTES - stringBytes) { return 4; }
        stringBytes += bytes;
      }
      const int mode = value ? value->query_mode : 0;
      const uint64_t revision = value ? value->query_revision : 0;
      if (mode != 0) { (deferChoice ? deferredSources : sources).emplace(entry.first, MondrianOpenFx::ParameterSource{
          mode, value->query, value->query_context, revision}); }
      const auto old = frame.parameterSources.find(entry.first);
      const int oldMode = old == frame.parameterSources.end() ? 0 : old->second.mode;
      const uint64_t oldRevision = old == frame.parameterSources.end() ? 0 : old->second.revision;
      // The assignment below still installs the committed value. Only
      // omit the notification already delivered by this exact Viewer edit.
      const bool replay = confirmation != 0 && oldMode == 0;
      const bool sourceChanged = oldMode != mode || oldRevision != revision;
      const bool startupChange = !deferChoice && startupChoiceChanges.count(entry.first) != 0;
      const bool parameterChanged = (!keyReplay &&
          ((updates.back().change != ParameterChange::Unchanged && !replay) || sourceChanged)) ||
          startupChange;
      // Transition progress reanchors its host query on every frame. An
      // authored curve, including a Retimer mapping, instead reuses its
      // source revision while only the sampled value changes.
      const bool transitionSample = !clipsChanged && instance->getContext() == kOfxImageEffectContextTransition &&
          entry.first == kOfxImageEffectTransitionParamName && oldMode == mode;
      const bool sampleOnly = timeChanged && mode != 0 && !startupChange &&
          (!sourceChanged || transitionSample);
      updates.back().change = !parameterChanged ? ParameterChange::Unchanged :
          sampleOnly ? ParameterChange::Time : ParameterChange::Author;
      if (deferChoice) {
        // The worker retains both generations of query owners throughout
        // this invocation. Drivers see the previous choice until its menu
        // can admit the new key together with its new query source.
        if (old != frame.parameterSources.end()) { sources.emplace(entry.first, old->second); }
        deferredUpdates.push_back(std::move(updates.back()));
        updates.pop_back();
      } else {
        changed = changed || parameterChanged;
      }
    }
    if (!deferredUpdates.empty() && !changed) { return 4; }
    // Validation above has neither assigned values nor invoked plugin actions.
    // Once native state can change, retain failure until a complete render
    // succeeds; callback failures cannot safely reuse a partially changed instance.
    if (notify) { failed = true; }
    if (!assignParameters(updates)) { return 4; }
    if (confirmedPrivateSync) MondrianOpenFx::FilterEffectInstance::markPrivateDataSynced(*instance);
    frame.parameterSources = std::move(sources);
    updateParameterAnimation(updates);
    if (beforeCreate && !beforeCreate->empty()) {
      for (const auto& update : updates) {
        if (update.change != ParameterChange::Unchanged) { startupChoiceChanges.insert(update.parameter->getName()); }
      }
    }
    if (!notify) { return 0; }
    startupChoiceChanges.clear();
    if (changed && !notifyParameterChanges(updates, clipsChanged)) { return 4; }
    if (host.auxiliary().fatal() || host.auxiliary().blocked(instance->getHandle())) {
      // A blocked reply may keep the instance. It cannot retain query pointers
      // into the preceding frame's packet after the worker promotes its arenas.
      for (const auto& update : deferredUpdates) {
        frame.parameterSources.erase(update.parameter->getName());
      }
      updateParameterAnimation(deferredUpdates);
      return 0;
    }
    if (!deferredUpdates.empty()) {
      // Resolve every pending choice before touching any. A bounded second
      // bracket announces the selections, without replaying the drivers.
      for (const auto& update : deferredUpdates) {
        if (!admitsChoiceValue(update)) { return 4; }
      }
      if (!assignParameters(deferredUpdates)) { return 4; }
      for (const auto& update : deferredUpdates) {
        frame.parameterSources.erase(update.parameter->getName());
      }
      frame.parameterSources.merge(deferredSources);
      updateParameterAnimation(deferredUpdates);
      if (!notifyParameterChanges(deferredUpdates, false)) { return 4; }
    }
    if (!admitsCurrentOrdinals(true)) { return 7; }
    if (changed && frame.choicePresentationChanged.load(std::memory_order_relaxed) &&
        !host.auxiliary().fatal() && !host.auxiliary().blocked(instance->getHandle())) {
      if (!admitsCurrentChoiceKeys(updates) || !admitsCurrentChoiceKeys(deferredUpdates)) { return 4; }
    }
    return 0;
  }

  bool assignParameters(std::vector<ParameterUpdate>& updates) {
    OfxStatus status = kOfxStatOK;
    // SDK notifications observe a complete assignment for each change bracket.
    {
      MondrianOpenFx::ParameterAssignment assigning(frame);
      for (auto& update : updates) {
        if (update.kind == 1) {
          status = static_cast<OFX::Host::Param::DoubleInstance*>(update.parameter)->set(update.value[0]);
        } else if (update.kind == 3) {
          status = static_cast<OFX::Host::Param::IntegerInstance*>(update.parameter)->set(static_cast<int>(update.value[0]));
        } else if (update.kind == 4) {
          status = static_cast<OFX::Host::Param::ChoiceInstance*>(update.parameter)->set(static_cast<int>(update.value[0]));
        } else if (update.kind == 5 || update.kind == 6) {
          status = static_cast<OFX::Host::Param::StringInstance*>(update.parameter)->set(update.stringValue.c_str());
        } else if (update.kind == MONDRIAN_OPENFX_PARAMETER_BYTES) {
          if (update.stagedBytes) {
            static_cast<OFX::Host::Param::BytesInstance*>(update.parameter)->commitHostValue(*update.stagedBytes);
          }
#ifdef OFX_SUPPORTS_PARAMETRIC
        } else if (update.kind == MONDRIAN_OPENFX_PARAMETER_PARAMETRIC) {
          if (update.stagedParametric) {
            static_cast<MondrianOpenFx::ParametricParameter*>(update.parameter)->set(
                std::move(update.stagedParametric));
          }
#endif
        } else if (update.kind >= 7) {
          status = writeCompound(update.parameter, update.kind, update.value);
        } else {
          status = static_cast<OFX::Host::Param::BooleanInstance*>(update.parameter)->set(update.value[0] == 1.0);
        }
        if (status != kOfxStatOK) { break; }
      }
    }
    return status == kOfxStatOK;
  }

  void updateParameterAnimation(const std::vector<ParameterUpdate>& updates) {
    // Instance animation state follows the same temporal source authority as
    // numeric queries, including a current-frame source without a full curve.
    for (const auto& update : updates) {
      update.parameter->getProperties().setIntProperty(kOfxParamPropIsAnimating,
          frame.constantParameter(update.parameter->getName()) ? 0 : 1);
    }
  }

  bool notifyParameterChanges(const std::vector<ParameterUpdate>& updates, bool clipsChanged) {
    // Ordinary updates are already assigned. Deliver both groups even if a
    // recoverable message blocks this frame; the next frame can reuse values.
    return notifyParameterChangeGroup(updates, ParameterChange::Author, clipsChanged) &&
        (host.auxiliary().fatal() || notifyParameterChangeGroup(updates, ParameterChange::Time, false));
  }

  bool notifyParameterChangeGroup(const std::vector<ParameterUpdate>& updates, ParameterChange change,
                                  bool clipsChanged) {
    if (!clipsChanged && std::none_of(updates.begin(), updates.end(), [change](const auto& update) {
          return update.change == change;
        })) { return true; }
    const bool author = change == ParameterChange::Author;
    const char* reason = author ? kOfxChangeUserEdited : kOfxChangeTime;
    if (!accepted(instance->beginInstanceChangedAction(reason))) { return false; }
    OfxStatus status = kOfxStatOK;
    const auto scale = frame.renderScale();
    {
      for (const auto& update : updates) {
        if (update.change != change) { continue; }
        {
          MondrianOpenFx::ImageAccess images(frame, author);
          status = instance->paramInstanceChangedAction(
              update.parameter->getName(), reason, frame.info.frame, scale);
        }
        if (!accepted(status) || frame.invalidImageLifetime) { break; }
      }
      if (accepted(status) && !frame.invalidImageLifetime && clipsChanged) {
        for (const char* name : connectedClipNames()) {
          if (!name) { break; }
          {
            MondrianOpenFx::ImageAccess images(frame, author);
            status = instance->clipInstanceChangedAction(name, reason, frame.info.frame, scale);
          }
          if (!accepted(status) || frame.invalidImageLifetime) { break; }
        }
      }
    }
    OfxStatus endStatus = kOfxStatOK;
    {
      MondrianOpenFx::ImageAccess images(frame, !frame.invalidImageLifetime && author);
      endStatus = instance->endInstanceChangedAction(reason);
    }
    return accepted(status) && accepted(endStatus) && !frame.invalidImageLifetime;
  }

  static bool admitsChoiceValue(const ParameterUpdate& update) {
    if (update.kind == MONDRIAN_OPENFX_PARAMETER_CHOICE) {
      const auto* choice = static_cast<const MondrianOpenFx::ChoiceParameter*>(update.parameter);
      return choice->admitsOrdinal(static_cast<int>(update.value[0]));
    }
    const auto* choice = static_cast<const MondrianOpenFx::StrChoiceParameter*>(update.parameter);
    return choice->admitsKey(update.stringValue);
  }

  bool admitsCurrentOrdinals(bool checkValues) const {
    if (!frame.choicePresentationChanged.load(std::memory_order_relaxed)) { return true; }
    for (const auto& [name, parameter] : instance->getParams()) {
      const auto* choice = dynamic_cast<const MondrianOpenFx::ChoiceParameter*>(parameter);
      if (!choice) { continue; }
      if (!frame.admitsChoiceDomain(name, choice->getProperties().getDimension(kOfxParamPropChoiceOption)) ||
          (checkValues && !choice->admitsOrdinal(choice->currentOrdinal()))) { return false; }
    }
    return true;
  }

  static bool admitsCurrentChoiceKeys(const std::vector<ParameterUpdate>& updates) {
    for (const auto& update : updates) {
      if (update.kind != MONDRIAN_OPENFX_PARAMETER_STR_CHOICE) { continue; }
      const auto* choice = static_cast<const MondrianOpenFx::StrChoiceParameter*>(update.parameter);
      if (choice->presentationChanged() && !choice->admitsKey(choice->currentKey())) { return false; }
    }
    return true;
  }

  int initialize(const char* path, const char* bundle, const char* identifier,
                 uint32_t versionMajor, uint32_t versionMinor,
                 MondrianOpenFx::FrameState& initial, int selectedContext,
                 const MondrianOpenFxParameter* parameters, int count,
                 const MondrianOpenFxSessionOptions* renderMode,
                 const MondrianOpenFxInvocationControl* control) {
    const CallbackGrant callbacks(host, initial.info.callback_workers);
    if (!callbacks) { return 2; }
    generator = selectedContext == 1;
    const char* contextName = selectedContextName(selectedContext, initial.namedInputs.configured());
    if (!contextName) { return 2; }
    if (renderMode && renderMode->backend != MONDRIAN_OPENFX_RENDER_CPU &&
        (selectedContext != 0 || renderMode->kind == MONDRIAN_OPENFX_RENDER_ORDERED ||
         !queues.open(host, renderMode->backend, &renderMode->vulkan_gl_device,
                      renderMode->dx12_adapter_luid))) {
      return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
    }
    MondrianOpenFx::FrameBorrow borrowed(frame);
    // The C admission boundary validated these borrowed frame facts before
    // acquiring a host owner. Do not rescan the complete raster during setup.
    frame.input = initial.input;
    frame.pixelCount = initial.pixelCount;
    frame.info = initial.info;
    if (renderMode && renderMode->kind == MONDRIAN_OPENFX_RENDER_ORDERED) {
      // Every coordinate between the endpoints must be exact in OFX doubles.
      constexpr int64_t maxExactFrame = int64_t{1} << 53;
      const auto first = renderMode->first_frame;
      const auto last = renderMode->last_frame;
      if (first < -maxExactFrame || last > maxExactFrame || first > last ||
          frame.info.frame != static_cast<double>(first)) { return 7; }
      renderState = SequentialRender{first, last, first, frame.info.frame_rate, frame.renderScale()};
    } else if (renderMode) {
      if (renderMode->first_frame != 0 || renderMode->last_frame != 0) { return 7; }
      if (renderMode->kind == MONDRIAN_OPENFX_RENDER_INTERACTIVE) {
        renderState = InteractiveRender{};
      } else if (renderMode->kind != 0) { return 7; }
    }
    frame.imageNamespace = initial.imageNamespace;
    frame.namedInputs = std::move(initial.namedInputs);
    if (!frame.beginImageBinding()) { return 2; }
    const auto canceled = [control] {
      return control && control->abort && control->abort(control->context);
    };
    if (canceled()) { return 6; }
    bootstrap = std::make_unique<SelectedBinaryBootstrap>(path);
    if (canceled()) { return 6; }
    const int bootstrapped = bootstrap->initialize(host);
    if (bootstrapped != 0) { return bootstrapped; }
    binary = std::make_unique<SelectedPluginBinary>(path, bundle);
    const int enumerated = binary->initialize(cache);
    if (enumerated != 0) { return enumerated; }
    if (canceled()) { return 6; }
    int selectionStatus;
    auto* plugin = selectFilter(imageCache.get(), *binary, identifier, versionMajor, versionMinor, selectionStatus);
    if (!plugin) { return selectionStatus; }
    if (canceled()) { return 6; }
    auto* descriptor = plugin->getContext(contextName);
    if (descriptor && backendUnavailable(*descriptor)) return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
    if (!descriptor || !MondrianOpenFx::FilterEffectInstance::prepareContextParameters(*descriptor, contextName) || !admitsImageBackend(*descriptor) ||
        !admitsFrameOrder(*descriptor, allowsRequiredFrameOrder()) ||
        !(selectedContext == 4 ? admitsGeneralDescriptor(*descriptor, &frame) :
          selectedContext == 3 ? admitsTransitionDescriptor(*descriptor, &frame) :
          admitsImageClips(*descriptor, generator, &frame)) ||
        !admitsParameterDefaults(*descriptor)) { return 7; }
    MondrianOpenFxInstancePolicy policy;
    if (!readInstancePolicy(*descriptor, policy)) return 7;
    exclusiveRender = policy.exclusive_render == 1;
    if (control && control->admit_instance) {
      const int admitted = control->admit_instance(control->context, policy.single, policy.exclusive_render);
      if (admitted == 0) return MONDRIAN_OPENFX_INSTANCE_BUSY;
      if (admitted == 2) return MONDRIAN_OPENFX_INCONSISTENT_RENDER_SAFETY;
      if (admitted != 1) return 6;
    }
    // A class grant can arrive after the request was superseded. It permits
    // construction but does not extend the lifetime of the request.
    if (canceled()) { return 6; }
    instance.reset(plugin->createInstance(contextName, &frame));
    if (!instance) { return 4; }
    std::vector<ParameterUpdate> deferredChoices;
    const int applied = applyParameters(parameters, count, false, false, false, &deferredChoices);
    if (applied != 0) { return applied; }
    if (canceled()) { return 6; }
    if (!accepted(instance->createInstanceAction())) { return 4; }
    if (canceled()) { return 6; }
    if (frame.invalidChoiceDomain.load(std::memory_order_relaxed) || !admitsCurrentOrdinals(false)) {
      failed = true;
      return 7;
    }
    // A menu built by Create needs no replay. Otherwise keep the real initial
    // edits to give InstanceChanged a chance to create the requested options.
    if (std::all_of(deferredChoices.begin(), deferredChoices.end(), admitsChoiceValue)) {
      startupChoiceChanges.clear();
    }
    if (backendUnavailable(*instance)) return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
    return admitsImageBackend(*instance) && admitsFrameOrder(*instance, allowsRequiredFrameOrder()) &&
        admitsImageClips(*instance, &frame) ? 0 : 7;
  }

  // The pre-DSP actions share this exact instance and invocation borrow. UserEdited
  // notifications may read current pixels from an initial span or the original
  // provider: metadata admission is not a promise of metadata-only actions.
  // Preserve that input's original port facts, provider and backing throughout.
  // Keep the diagnostic stamp borrowed so moving this boundary changes neither
  // action ordering nor the existing phase accounting.
  template<class Probe, class Stamp>
  int prepareFrame(const MondrianOpenFxFrameInfo& info,
                   const MondrianOpenFxFrameInfo& previous,
                   const MondrianOpenFxParameter* parameters, int count,
                   MondrianOpenFxRenderReport& report,
                   MondrianOpenFx::FilterClipInstance* outputClip,
                   PreparedFrameDomain& plan, OFX::Host::ImageEffect::RangeMap* declaredInputs,
                   Probe& probe, Stamp& phase) {
    phase = probe.start();
    if (host.auxiliary().beginInvocation(instance->getHandle(), info.frame, info.first_frame, info.last_frame) != kOfxStatOK) { failed = true; return 6; }
    auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(instance.get());
    if (!filter) { failed = true; return 5; }
    filter->prepareViewerParameterFrame(info);
    const OfxStatus guiStatus = filter->setInterfaceOpen(host.auxiliary().hasInteractiveControl());
    // Failed means plugin-private GUI setup/cleanup failed, not that Render
    // failed. The real host generic editor remains authoritative. Only a
    // fatal or invalid GUI action reply crosses the native failure boundary.
    if (!accepted(guiStatus) && guiStatus != kOfxStatFailed) {
      failed = true;
      return 5;
    }
    probe.finish(MONDRIAN_OPENFX_INVOCATION_SETUP, phase);
    phase = probe.start();
    const bool clipsChanged = inputClipChangePending || previous.frame_rate != info.frame_rate ||
        previous.first_frame != info.first_frame || previous.last_frame != info.last_frame ||
        previous.pixel_aspect_ratio != info.pixel_aspect_ratio ||
        previous.render_scale[0] != info.render_scale[0] || previous.render_scale[1] != info.render_scale[1];
    const int applied = applyParameters(parameters, count, true, previous.frame != info.frame, clipsChanged);
    if (applied != 0) {
      // A rejected snapshot did not reach the commit boundary. Restore the
      // last accepted timing facts so the next request observes the same state.
      if (!failed) { frame.info = previous; }
      return applied;
    }
    inputClipChangePending = false;
    probe.finish(MONDRIAN_OPENFX_PARAMETER_ACTIONS, phase);
    if (host.auxiliary().fatal()) { failed = true; return 6; }
    if (host.auxiliary().blocked(instance->getHandle())) {
      failed = false; // Authored-change lifecycle completed; Error is recoverable.
      report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED;
      return 0;
    }
    phase = probe.start();
    if (instance->getContext() == kOfxImageEffectContextGeneral) {
      OfxRangeD domain{};
      const auto status = filter->getTimeDomainAction(domain);
      if (!accepted(status)) { failed = true; return status == kOfxStatErrUnsupported ? 7 : 5; }
      if (host.auxiliary().fatal()) { failed = true; return 6; }
      if (host.auxiliary().blocked(instance->getHandle())) {
        failed = false; report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED; return 0;
      }
      frame.outputTimeDomain = domain;
      frame.outputTimeDomainReady = true;
    }
    // HostSupport marks preferences dirty at creation, clip change and
    // declared parameter change. Keep the previous negotiated properties
    // across ordinary frames while checking admission on every frame.
    if (instance->areClipPrefsDirty() && !instance->getClipPreferences()) { return 4; }
    if (host.auxiliary().fatal()) { failed = true; return 6; }
    if (host.auxiliary().blocked(instance->getHandle())) {
      failed = false;
      report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED;
      return 0;
    }
    if (backendUnavailable(*instance)) return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
    if (!admitsImageBackend(*instance) || !admitsFrameOrder(*instance, allowsRequiredFrameOrder()) ||
        !admitsImageClips(*instance, &frame)) { return 7; }
    for (const char* name : connectedClipNames()) {
      if (!name) { break; }
      if (std::strcmp(name, kOfxImageEffectOutputClipName) == 0) { continue; }
      const auto* clip = instance->getClip(name);
      if (!clip) { return 7; }
      const int mapped = MondrianOpenFx::componentsFromName(clip->getComponents());
      const int depth = MondrianOpenFx::depthFromName(clip->getPixelDepth());
      if (queues.backend() != MONDRIAN_OPENFX_RENDER_CPU &&
          (!admitsDeviceDepth(depth) || !instance->isPixelDepthSupported(clip->getPixelDepth()))) {
        return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
      }
      if (!clip->isSupportedComponent(clip->getComponents()) ||
          !frame.admitsInputLayout(name, mapped, depth) ||
          (instance->getContext() != kOfxImageEffectContextGeneral && mapped != frame.inputComponents(name))) {
        return 7;
      }
    }
    const auto& components = outputClip->getComponents();
    const int outputComponents = MondrianOpenFx::componentsFromName(components);
    const int outputDepth = MondrianOpenFx::depthFromName(outputClip->getPixelDepth());
    if (queues.backend() != MONDRIAN_OPENFX_RENDER_CPU &&
        (!admitsDeviceDepth(outputDepth) || !instance->isPixelDepthSupported(outputClip->getPixelDepth()))) {
      return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
    }
    if (!MondrianOpenFx::packedPixelBytes(outputComponents, outputDepth) ||
        !outputClip->isSupportedComponent(components)) { return 7; }
    frame.outputComponents = outputComponents;
    frame.outputDepth = outputDepth;
    const auto& premultiplication = instance->getOutputPreMultiplication();
    int representation = MONDRIAN_OPENFX_ALPHA_INVALID;
    if (premultiplication == kOfxImageUnPreMultiplied) { representation = MONDRIAN_OPENFX_ALPHA_STRAIGHT; }
    else if (premultiplication == kOfxImagePreMultiplied) { representation = MONDRIAN_OPENFX_ALPHA_PREMULTIPLIED; }
    else if (premultiplication == kOfxImageOpaque) { representation = MONDRIAN_OPENFX_ALPHA_OPAQUE; }
    else { return 7; }
    probe.finish(MONDRIAN_OPENFX_CLIP_PREFERENCES, phase);
    phase = probe.start();
    if (instance->temporalAccess()) {
      OFX::Host::ImageEffect::RangeMap dependencies;
      const auto status = instance->getFrameNeededAction(info.frame, dependencies);
      if (!accepted(status)) { failed = true; return status == kOfxStatErrUnsupported ? 7 : 5; }
      for (const auto& input : dependencies) {
        if (!input.first->getConnected()) { continue; }
        for (const auto& range : input.second) {
          if ((range.min != info.frame || range.max != info.frame) &&
              (!input.first->temporalAccess() ||
                (!frame.namedInputs.configured() ? (!frame.sourceFrameCount && !frame.sourceProvider) :
                  !frame.namedInputs.hasTemporalSource(input.first->getName(), info.frame)))) { failed = true; return 7; }
        }
      }
      if (frame.invalidImageLifetime) { failed = true; return 5; }
      if (host.auxiliary().fatal()) { failed = true; return 6; }
      if (host.auxiliary().blocked(instance->getHandle())) {
        failed = false;
        report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED;
        return 0;
      }
      if (declaredInputs) { *declaredInputs = std::move(dependencies); }
    }
    // Clear the retained allocation and require a new fetch for this render.
    // Change/preference callbacks cannot make an old output appear completed.
    outputClip->resetOutputInitialization();
    const OfxRectI viewport{0, 0, info.width, info.height};
    const auto region = outputClip->getRegionOfDefinition(info.frame);
    OfxRectI window{};
    size_t domainPixels = 0;
    if (!MondrianOpenFx::pixelRegionOfDefinition(region, info.pixel_aspect_ratio, frame.renderScale(), window, domainPixels)) { return 7; }
    if (!instance->supportsMultiResolution() && domainPixels != 0 && !MondrianOpenFx::sameRegion(window, viewport)) { return 7; }
    frame.outputCanonicalRod = region;
    frame.outputPixelRod = window;
    frame.outputPixelCount = domainPixels;
    frame.outputRodReady = true;
    if (frame.invalidImageLifetime) { failed = true; return 5; }
    if (host.auxiliary().fatal()) { failed = true; return 6; }
    if (host.auxiliary().blocked(instance->getHandle())) {
      failed = false; report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED; return 0;
    }
    plan = PreparedFrameDomain{representation, region, window, domainPixels};
    return 0;
  }

  template<class Probe>
  int render(const void* input, void* output, size_t bytes,
             const MondrianOpenFxFrameInfo& info,
             const MondrianOpenFxParameter* parameters, int count, MondrianOpenFxRenderReport& report,
             const MondrianOpenFxInvocationControl* control, Probe& probe,
             const MondrianOpenFxSourceFrame* sources, size_t sourceCount,
              const MondrianOpenFxSourceProvider* provider,
              const MondrianOpenFxNamedInput* namedInputs = nullptr, size_t namedCount = 0,
                bool namedInvocation = false, MondrianOpenFxOutputDomain* domainQuery = nullptr,
                const MondrianOpenFxOutputTargetProvider* target = nullptr,
                MondrianOpenFxOutputImageSpec* image = nullptr) {
    auto phase = probe.start();
    if (failed) { return 2; }
    const CallbackGrant callbacks(host, info.callback_workers);
    if (!callbacks) { return 2; }
    auto* sequential = std::get_if<SequentialRender>(&renderState);
    const bool ordered = sequential != nullptr;
    if (ordered && (sequential->phase == SequentialRender::Phase::Closed ||
        host.auxiliary().hasInteractiveControl() || host.auxiliary().hasUserEditedControl() ||
        info.frame != static_cast<double>(sequential->next) ||
        info.frame_rate != sequential->frameRate ||
        info.render_scale[0] != sequential->scale.x || info.render_scale[1] != sequential->scale.y)) {
      failed = true;
      return 7;
    }
    void* const metal = metalQueueHandle();
    auto* openclQueue = queues.openclQueue();
    void* const opencl = openclQueue ? openclQueue->handle() : nullptr;
    const bool device = metal || opencl;
    const bool imageOutput = target && image;
    if (device && (sourceCount || (provider && !provider->repack_only) || instance->temporalAccess())) {
      return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
    }
    if ((target == nullptr) != (image == nullptr) ||
        (imageOutput && (!target->acquire || domainQuery))) { return 2; }
    const int* requestedRegion = imageOutput ? target->requested_region : nullptr;
    if (requestedRegion && (ordered || requestedRegion[0] > requestedRegion[2] ||
                           requestedRegion[1] > requestedRegion[3])) { return 7; }
    const bool named = frame.namedInputs.configured();
    const bool singleSource = instance->getContext() == kOfxImageEffectContextFilter ||
        instance->getContext() == kOfxImageEffectContextRetimer;
    if (named != namedInvocation || (namedCount && !namedInputs) ||
        (named && (input || sources || sourceCount || provider)) ||
        (!named && (namedInputs || namedCount))) { return 2; }
    if (named && singleSource && !sourceTableMatchesFrameInfo(namedInputs, namedCount, info)) { return 2; }
    if (instance->getContext() == kOfxImageEffectContextTransition && !hasTransitionSnapshot(parameters, count)) { return 2; }
    // Project geometry is an immutable owner binding, independent of image
    // PAR and raster extent. Refuse a changed binding before loadFrame or any
    // native callback; the original instance and output remain usable.
    if (info.project_width != frame.info.project_width ||
        info.project_height != frame.info.project_height ||
        info.project_pixel_aspect_ratio != frame.info.project_pixel_aspect_ratio) { return 2; }
    // A prepared session has a fixed image-storage contract. Violating it is
    // a transport fault, unlike an author snapshot rejected before assignment.
    if ((!output && !domainQuery && !imageOutput) || info.width != frame.info.width || info.height != frame.info.height || info.source_alpha != frame.info.source_alpha ||
        reinterpret_cast<uintptr_t>(output) % alignof(OfxRGBAColourF) != 0 || (!domainQuery && !imageOutput && output == input)) {
      failed = true;
      return 2;
    }
    const auto previous = frame.info;
    MondrianOpenFx::FrameBorrow borrowed(frame);
    const int loaded = loadFrame(frame, input, bytes, info, generator || named);
    if (loaded != 0) { failed = true; return loaded; }
    bool metadataChanged = false;
    if (named && !frame.namedInputs.bind(namedInputs, namedCount, info.frame, frame.renderScale(), control, output, output ? bytes : 0, &metadataChanged)) {
      frame.info = previous;
      return control && control->abort && control->abort(control->context) ? 6 : 2;
    }
    inputClipChangePending = inputClipChangePending || metadataChanged;
    if (!frame.beginImageBinding()) { failed = true; return 2; }
    if (sourceCount && !frame.bindSourceFrames(sources, sourceCount, control)) { failed = true; return 2; }
    frame.sourceProvider = provider;
    frame.output = static_cast<OfxRGBAColourF*>(output);
    frame.outputStorageBytes = output ? bytes : 0;
    auto* outputClip = dynamic_cast<MondrianOpenFx::FilterClipInstance*>(instance->getClip("Output"));
    if (!outputClip) { failed = true; return 5; }
    probe.finish(MONDRIAN_OPENFX_SESSION_ADMISSION, phase);
    PreparedFrameDomain plan{};
    OFX::Host::ImageEffect::RangeMap declaredInputs;
    const bool prefetchSerialInputs = exclusiveRender && !device && !domainQuery &&
                                     control && control->render_access;
    const int prepared = prepareFrame(info, previous, parameters, count, report,
                                      outputClip, plan,
                                      prefetchSerialInputs ? &declaredInputs : nullptr, probe, phase);
    if (prepared != 0 || report.completion == MONDRIAN_OPENFX_RENDER_USER_BLOCKED) {
      return prepared;
    }
    if (domainQuery) {
      *domainQuery = plan.domain();
      report.output_alpha = plan.outputAlpha;
      report.completion = MONDRIAN_OPENFX_OUTPUT_DOMAIN;
      failed = false;
      return 0;
    }
    int representation = plan.outputAlpha;
    const auto& storageBounds = plan.pixelRod;
    const size_t domainPixels = plan.pixelCount;
    const size_t nativePixelBytes = frame.outputPixelBytes();
    const bool rgba = frame.outputComponents == MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
    const bool floatOutput = frame.outputDepth == MONDRIAN_OPENFX_DEPTH_FLOAT;
    const bool halfOutput = frame.outputDepth == MONDRIAN_OPENFX_DEPTH_HALF;
    const size_t domainBytes = domainPixels * nativePixelBytes;
    const auto intersect = [&](const OfxRectI& bounds) {
      const OfxRectI intersection{std::max(storageBounds.x1, bounds.x1), std::max(storageBounds.y1, bounds.y1),
                                  std::min(storageBounds.x2, bounds.x2), std::min(storageBounds.y2, bounds.y2)};
      return intersection.x1 < intersection.x2 && intersection.y1 < intersection.y2
          ? intersection : OfxRectI{};
    };
    const auto publication = requestedRegion ?
        intersect({requestedRegion[0], requestedRegion[1], requestedRegion[2], requestedRegion[3]}) : storageBounds;
    const size_t rowBytes = size_t(int64_t(publication.x2) - publication.x1) * nativePixelBytes;
    const size_t publicationBytes = rowBytes * size_t(int64_t(publication.y2) - publication.y1);
    const OfxRectI viewport{0, 0, info.width, info.height};
    int deviceSourceDepth = 0;
    std::optional<MondrianOpenFx::DeviceFrameLayout> deviceLayout;
    if (device) {
      const auto* sourceClip = instance->getClip(kOfxImageEffectSimpleSourceClipName);
      if (!sourceClip || !rgba || !admitsDeviceDepth(frame.outputDepth) ||
          !MondrianOpenFx::sameRegion(storageBounds, viewport)) {
        return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
      }
      deviceSourceDepth = MondrianOpenFx::depthFromName(sourceClip->getPixelDepth());
      if (!admitsDeviceDepth(deviceSourceDepth)) { return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED; }
      const size_t sourcePixelBytes = MondrianOpenFx::packedPixelBytes(
          MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA, deviceSourceDepth);
      deviceLayout.emplace(size_t(info.width) * sourcePixelBytes,
                           size_t(info.width) * nativePixelBytes, info.height);
#ifdef MONDRIAN_OPENFX_METAL
      if (metal && publicationBytes && !queues.metalQueue()->admitsFrame(*deviceLayout)) {
        failed = true;
        std::cerr << "OpenFX Metal frame exceeds device buffer limits" << std::endl;
        return MONDRIAN_OPENFX_METAL_STAGING_FAILED;
      }
#endif
      if (opencl && publicationBytes && !openclQueue->admitsFrame(*deviceLayout)) {
        failed = true;
        std::cerr << "OpenFX OpenCL frame exceeds device buffer limits" << std::endl;
        return MONDRIAN_OPENFX_OPENCL_STAGING_FAILED;
      }
    }
    // Complete-image publication holds a private write loan through native
    // settlement. Use it for segmented Source upload and the full readback.
    const bool borrowOpenClStaging = openclQueue && imageOutput && deviceLayout &&
        MondrianOpenFx::sameRegion(publication, storageBounds) &&
        publicationBytes >= deviceLayout->sourceRowBytes();
    const size_t deviceBytes = deviceLayout && publicationBytes ?
        (opencl ? deviceLayout->openClBytes(borrowOpenClStaging) : deviceLayout->metalBytes()) : 0;
    uint64_t metalDeviceRegistryId = 0;
#ifdef MONDRIAN_OPENFX_METAL
    if (metal && imageOutput && deviceBytes && floatOutput &&
        MondrianOpenFx::sameRegion(publication, storageBounds)) {
      metalDeviceRegistryId = queues.metalQueue()->deviceRegistryId();
    }
#endif
    MondrianOpenFxOpenClBufferInterop openClBufferInterop{};
    if (opencl && imageOutput && deviceBytes && floatOutput &&
        MondrianOpenFx::sameRegion(publication, storageBounds)) {
      openClBufferInterop = openclQueue->bufferInterop();
    }
    const MondrianOpenFxOutputImageSpec selectedImage{
        plan.domain(), {publication.x1, publication.y1, publication.x2, publication.y2},
        publicationBytes, rowBytes, representation, frame.outputComponents,
        frame.outputDepth, deviceBytes ? deviceSourceDepth : 0, deviceBytes,
        metalDeviceRegistryId, openClBufferInterop};
    const bool mayRetainDevice = imageOutput && deviceBytes;
    const size_t reusableDeviceBytes =
        mayRetainDevice ? queues.idleFrameBytesFor(*deviceLayout, borrowOpenClStaging) : 0;
    if (deviceBytes && reusableDeviceBytes == 0) {
      const size_t released = queues.releaseIdleFrame();
      if (released && control && control->device_backing_released &&
          control->device_backing_released(control->context, released) != 1) {
        failed = true; return 6;
      }
    }
    bool retainDeviceBacking = false;
    void* metalTarget = nullptr;
    const MondrianOpenFxOpenClOutput* openclTarget = nullptr;
    const auto acquireImageTarget = [&](void*& data, const MondrianOpenFx::SourceFrameView* source) {
      size_t capacity = 0;
      const int granted =
          target->acquire(target->context, &selectedImage, &data, reusableDeviceBytes, &capacity);
      retainDeviceBacking = mayRetainDevice && granted == 2;
      if (control && control->abort && control->abort(control->context)) { return 6; }
      if (host.auxiliary().fatal()) { failed = true; return 6; }
      if (host.auxiliary().blocked(instance->getHandle())) {
        failed = false; report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED; return 0;
      }
      if (granted == 0) {
        failed = false; report.required_transient_bytes = publicationBytes;
        report.completion = MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED; return 0;
      }
      if (granted != 1 && !retainDeviceBacking) { failed = true; return 2; }
      metalTarget = target->metal_surface ? target->metal_surface(target->context) : nullptr;
      openclTarget = target->opencl_output ? target->opencl_output(target->context) : nullptr;
      if (metalTarget || openclTarget) {
        if (data || capacity ||
            (metalTarget && (!metalDeviceRegistryId || openclTarget)) ||
            (openclTarget && (!openClBufferInterop.import_handle || retainDeviceBacking))) {
          failed = true; return 2;
        }
        return 0;
      }
      const auto address = reinterpret_cast<uintptr_t>(data);
      if (!data || capacity < publicationBytes ||
          address % alignof(OfxRGBAColourF) != 0 ||
          publicationBytes > std::numeric_limits<uintptr_t>::max() - address ||
          (source && !MondrianOpenFx::separateOutput(*source, data, publicationBytes)) ||
          !frame.bindOutputTarget(data, publicationBytes)) { failed = true; return 2; }
      return 0;
    };
    const auto& premultiplication = instance->getOutputPreMultiplication();
    const auto scale = frame.renderScale();
    const bool effectTiles = instance->supportsTiles();
    auto renderWindow = storageBounds;
    if (!device && !ordered && effectTiles && outputClip->supportsTiles()) {
      if (!imageOutput) { renderWindow = intersect(viewport); }
      else if (requestedRegion) { renderWindow = publication; }
    }
    // With no demanded pixels, no Output storage or Render bracket is needed.
    if ((imageOutput && publicationBytes == 0) || renderWindow.x1 >= renderWindow.x2 || renderWindow.y1 >= renderWindow.y2) {
      if (ordered) { failed = true; return 7; }
      if (imageOutput) {
        *image = selectedImage;
        failed = false; report.output_alpha = representation;
        report.completion = MONDRIAN_OPENFX_RENDER_IMAGE;
        probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
        return 0;
      }
      auto* published = static_cast<OfxRGBAColourF*>(output);
      std::fill_n(published, frame.pixelCount, OfxRGBAColourF{0, 0, 0, 0});
      failed = false;
      report.output_alpha = representation == MONDRIAN_OPENFX_ALPHA_OPAQUE ? MONDRIAN_OPENFX_ALPHA_STRAIGHT : representation;
      report.completion = MONDRIAN_OPENFX_RENDER_FRAME;
      probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
      return 0;
    }
    OfxRectD renderRegion = plan.canonicalRod;
    // ROI planning sees the canonical extent of the actual pixel window, while
    // Output image metadata continues to describe the original support.
    if (effectTiles && !MondrianOpenFx::canonicalRegionOfDefinition(
            renderWindow, info.pixel_aspect_ratio, scale, renderRegion)) { return 7; }
    const OfxRectD viewportCanonical{0.0, 0.0, info.width * info.pixel_aspect_ratio / scale.x,
                                    info.height / scale.y};
    const bool interactive = std::holds_alternative<InteractiveRender>(renderState);
    const bool interactiveBracket = interactive || host.auxiliary().hasInteractiveControl();
    const bool interactiveRender = interactive || host.auxiliary().hasUserEditedControl();
    // Ask before admitting device buffers or retrieving lazy Source pixels.
    // An identity-only plugin need not obtain Output in its Render action.
    const OfxRGBAColourF* identityInput = frame.input;
    if (named) {
      identityInput = nullptr;
      const auto* source = singleSource ? frame.namedInputs.boundFrame("Source", info.frame) : nullptr;
      if (source && source->x == 0 && source->y == 0 && source->width == info.width &&
          source->height == info.height && source->bytes == bytes &&
          source->alpha == info.source_alpha && source->pixelAspectRatio == info.pixel_aspect_ratio) {
        identityInput = static_cast<const OfxRGBAColourF*>(source->pixels);
      }
    }
    const auto currentSourceIdentityCompatible = [&]() {
      if (generator || representation != info.source_alpha) { return false; }
      for (const char* name : {"Source", "Output"}) {
        const auto* clip = instance->getClip(name);
        if (!clip || !clip->getConnected() || clip->getPixelDepth() != kOfxBitDepthFloat ||
            clip->getComponents() != kOfxImageComponentRGBA ||
            clip->getPremult() != premultiplication || clip->getAspectRatio() != info.pixel_aspect_ratio ||
            clip->getFieldOrder() != kOfxImageFieldNone) { return false; }
        const auto rod = clip->getRegionOfDefinition(info.frame);
        if (rod.x1 != viewportCanonical.x1 || rod.y1 != viewportCanonical.y1 ||
            rod.x2 != viewportCanonical.x2 || rod.y2 != viewportCanonical.y2) { return false; }
      }
      return true;
    };
    if (!ordered && (imageOutput ? !device && singleSource : identityInput != nullptr) &&
        currentSourceIdentityCompatible()) {
      probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
      phase = probe.start();
      double identityTime = info.frame;
      std::string identityClip;
      const auto identityStatus = instance->isIdentityAction(identityTime, kOfxImageFieldNone,
                                                            renderWindow, scale, identityClip);
      // This optional query is frame setup, never a plugin Render action.
      probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
      phase = probe.start();
      if (frame.invalidImageLifetime) {
        probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
        failed = true; return 5;
      }
      if (host.auxiliary().fatal()) {
        probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
        failed = true; return 6;
      }
      if (identityStatus != kOfxStatOK && identityStatus != kOfxStatReplyDefault) {
        probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
        return 5;
      }
      if (identityStatus == kOfxStatOK &&
          (identityClip != "Source" || !std::isfinite(identityTime) ||
           (identityTime != info.frame &&
            (!instance->temporalAccess() || !instance->getClip("Source")->temporalAccess())) ||
           !currentSourceIdentityCompatible())) {
        probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
        return 7;
      }
      probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
      phase = probe.start();
      if (host.auxiliary().blocked(instance->getHandle())) {
        failed = false;
        report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED;
        probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
        return 0;
      }
      if (identityStatus == kOfxStatOK && (identityTime == info.frame || imageOutput)) {
        if (imageOutput) {
          MondrianOpenFx::SourceFrameView source{};
          size_t index = 0;
          int failure = kOfxStatFailed;
          if (!frame.sourceFrame("Source", identityTime, source, index, &failure, &publication,
                                 MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA, MONDRIAN_OPENFX_DEPTH_FLOAT)) {
            failed = true;
            return (control && control->abort && control->abort(control->context)) ||
                failure == kOfxStatErrMemory ? 6 : 5;
          }
          const int64_t left = int64_t(publication.x1) - source.x;
          const int64_t row = int64_t(source.y) + source.height - publication.y2;
          const int64_t width = int64_t(publication.x2) - publication.x1;
          const int64_t height = int64_t(publication.y2) - publication.y1;
          if (!source.pixels || source.alpha != representation ||
              !MondrianOpenFx::sameRegion({source.rod.x1, source.rod.y1, source.rod.x2, source.rod.y2}, viewport) ||
              left < 0 || row < 0 || left + width > source.width || row + height > source.height) {
            failed = true;
            return 7;
          }
          void* data = nullptr;
          const int acquired = acquireImageTarget(data, &source);
          if (acquired != 0 || report.completion != MONDRIAN_OPENFX_RENDER_UNSET) return acquired;
          const auto* pixels = static_cast<const OfxRGBAColourF*>(source.pixels);
          auto* destination = static_cast<unsigned char*>(data);
          for (int64_t offset = 0; offset < height; ++offset) {
            if (control && control->abort && control->abort(control->context)) return 6;
            std::memcpy(destination, pixels + (row + offset) * source.width + left, rowBytes);
            destination += rowBytes;
          }
          *image = selectedImage;
          report.completion = MONDRIAN_OPENFX_RENDER_IMAGE;
        } else {
          // The direct viewport binding has already admitted the full pixels.
          std::memmove(frame.output, identityInput, bytes);
          report.completion = MONDRIAN_OPENFX_RENDER_FRAME;
        }
        probe.finish(MONDRIAN_OPENFX_OUTPUT_VALIDATION, phase);
        phase = probe.start();
        failed = false;
        report.output_alpha = representation;
        probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
        return 0;
      }
      // Identity is optional. A declared temporal Source identity can use the
      // normal Render path and original input service; do not copy the current
      // image or create another execution path for the returned source time.
    } else {
      probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
    }
    // Output views keep the complete RoD coordinates and native stride. A
    // full viewport can write directly to publication. Staging and any added
    // pages are admitted by the parent bank before they become writable.
    MondrianOpenFx::DeviceImageBinding deviceImages;
    if (device) {
      int failure = kOfxStatFailed;
      auto& source = deviceImages.source;
      if (!frame.sourceFrame(kOfxImageEffectSimpleSourceClipName, info.frame, source,
                             deviceImages.sourceIndex, &failure, nullptr, MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA,
                             deviceSourceDepth)) {
        if ((control && control->abort && control->abort(control->context)) || failure == kOfxStatErrMemory) {
          return 6;
        }
        return 5;
      }
      if (!source.pixels || source.x != viewport.x1 || source.y != viewport.y1 ||
          source.width != info.width || source.height != info.height ||
          !MondrianOpenFx::sameRegion({source.rod.x1, source.rod.y1, source.rod.x2, source.rod.y2}, viewport) ||
          source.bytes != deviceLayout->sourceBytes()) {
        return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
      }
    }
    std::unique_ptr<unsigned char[]> domainStorage;
    std::optional<MondrianOpenFx::SparseOutputRaster> sparseOutput;
    unsigned char* regionalTarget = nullptr;
    if (imageOutput) {
      void* data = nullptr;
      const int acquired = acquireImageTarget(data, device ? &deviceImages.source : nullptr);
      if (acquired != 0 || report.completion != MONDRIAN_OPENFX_RENDER_UNSET) return acquired;
      if (!device && !MondrianOpenFx::sameRegion(publication, storageBounds)) {
        // The publication loan is packed. Price the full-stride native
        // staging separately so only exposed pages need backing.
        regionalTarget = static_cast<unsigned char*>(data);
      }
    }
    if (!device && (regionalTarget ||
        (!imageOutput && (!rgba || !floatOutput || !MondrianOpenFx::sameRegion(storageBounds, viewport))))) {
      if (control && control->acquire_memory &&
          !MondrianOpenFx::sameRegion(renderWindow, storageBounds)) {
        sparseOutput.emplace(storageBounds, nativePixelBytes, domainBytes,
                             control->context, control->acquire_memory);
        if (!sparseOutput->savesBacking(renderWindow)) { sparseOutput.reset(); }
      }
      int granted;
      size_t transientBytes;
      if (sparseOutput) {
        sparseOutput->expose(renderWindow);
        transientBytes = sparseOutput->required();
        granted = sparseOutput->outcome();
      } else {
        transientBytes = domainBytes;
        granted = control && control->acquire_memory ?
            control->acquire_memory(control->context, 0, transientBytes) : 0;
      }
      if (granted != 0 && granted != 1) { return 6; }
      if (control && control->abort && control->abort(control->context)) { return 6; }
      if (host.auxiliary().fatal()) { failed = true; return 6; }
      if (host.auxiliary().blocked(instance->getHandle())) {
        failed = false; report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED; return 0;
      }
      if (!granted) {
        // Parameter/RoD preflight ran, but no allocation, Begin or Render did.
        // Preserve this valid instance; only the parent resource bank retains it.
        failed = false;
        report.required_transient_bytes = transientBytes;
        report.completion = MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED;
        return 0;
      }
      if (!sparseOutput) { domainStorage.reset(new unsigned char[domainBytes]); }
      if (!frame.bindOutputTarget(sparseOutput ? sparseOutput->data() : domainStorage.get(), domainBytes)) {
        failed = true; return 2;
      }
      if (sparseOutput) { frame.sparseOutput = &*sparseOutput; }
    }
    phase = probe.start();
    std::map<OFX::Host::ImageEffect::ClipInstance*, OfxRectD> rois;
    std::map<std::string, OfxRectD> namedRois;
    OfxStatus status = instance->getRegionOfInterestAction(info.frame, scale, renderRegion, rois);
    const OfxRectD* sourceRoi = nullptr;
    // The standard's ReplyDefault ROI equals this action's input render
    // region. For regional publication use that default, ignoring any
    // residual outArgs from an action that declined to supply an ROI.
    const bool useDefaultRoi = requestedRegion && status == kOfxStatReplyDefault;
    if (status == kOfxStatOK || useDefaultRoi) {
      for (const char* name : connectedClipNames()) {
        if (!name || std::strcmp(name, kOfxImageEffectOutputClipName) == 0) { continue; }
        auto* sourceClip = instance->getClip(name);
        if (!sourceClip || !sourceClip->getConnected() ||
            !effectTiles || !sourceClip->supportsTiles()) { continue; }
        const auto found = rois.find(sourceClip);
        const auto* inputRoi = useDefaultRoi ? &renderRegion
            : found != rois.end() ? &found->second : nullptr;
        if (!inputRoi) { continue; }
        if (!MondrianOpenFx::validCanonicalRegion(*inputRoi)) { status = kOfxStatErrValue; break; }
        if (named) { namedRois.emplace(name, *inputRoi); }
        else { sourceRoi = inputRoi; }
      }
    }
    probe.finish(MONDRIAN_OPENFX_REGION_OF_INTEREST, phase);
    if (accepted(status) && !declaredInputs.empty()) {
      phase = probe.start();
      for (const auto& [clip, ranges] : declaredInputs) {
        if (!clip->getConnected() || !frame.hasInput(clip->getName())) { continue; }
        auto* source = static_cast<MondrianOpenFx::FilterClipInstance*>(clip);
        const auto namedRoi = namedRois.find(clip->getName());
        const auto* roi = named ? (namedRoi != namedRois.end() ? &namedRoi->second : nullptr)
                                : sourceRoi;
        for (const auto& range : ranges) {
          // A singleton is an exact demand, even at fractional time. A
          // continuous interval alone does not identify sample coordinates.
          if (range.min != range.max) { continue; }
          if (control->abort && control->abort(control->context)) { return 6; }
          source->prefetchSource(range.min, roi);
        }
      }
      probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
      if (control->abort && control->abort(control->context)) { return 6; }
    }
    if (device && !imageOutput && accepted(status)) {
      const int granted = control && control->acquire_memory ?
          control->acquire_memory(control->context, 0, deviceBytes) : 0;
      if ((granted != 0 && granted != 1) ||
          (control && control->abort && control->abort(control->context))) { return 6; }
      if (host.auxiliary().fatal()) { failed = true; return 6; }
      if (host.auxiliary().blocked(instance->getHandle())) {
        failed = false; report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED; return 0;
      }
      if (!granted) {
        failed = false;
        report.required_transient_bytes = deviceBytes;
        report.completion = MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED;
        return 0;
      }
    }
    bool readbackInTarget = borrowOpenClStaging;
    std::unique_ptr<MondrianOpenFx::OpenClFrame> openclFrame;
#ifdef MONDRIAN_OPENFX_METAL
    std::unique_ptr<MondrianOpenFx::MetalFrame> metalFrame;
#endif
    if (device && accepted(status)) {
      phase = probe.start();
      try {
        if (opencl) {
          openclFrame = std::make_unique<MondrianOpenFx::OpenClFrame>(
              *openclQueue, deviceImages.source.pixels, *deviceLayout, retainDeviceBacking,
              borrowOpenClStaging && !openclTarget ? static_cast<unsigned char*>(frame.output) : nullptr,
              openclTarget);
          deviceImages.sourceBuffer = openclFrame->source();
          deviceImages.outputBuffer = openclFrame->output();
        }
#ifdef MONDRIAN_OPENFX_METAL
        else {
          const int fd = !metalTarget && imageOutput && target->backing_fd &&
              MondrianOpenFx::sameRegion(publication, storageBounds) ?
              target->backing_fd(target->context) : -1;
          metalFrame = std::make_unique<MondrianOpenFx::MetalFrame>(
              *queues.metalQueue(), deviceImages.source.pixels, *deviceLayout, fd,
              retainDeviceBacking, metalTarget);
          readbackInTarget = metalFrame->usesPublicationBacking();
          deviceImages.sourceBuffer = metalFrame->source();
          deviceImages.outputBuffer = metalFrame->output();
        }
      } catch (const MondrianOpenFx::MetalStagingFailure& error) {
        failed = true;
        std::cerr << error.what() << std::endl;
        probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
        return MONDRIAN_OPENFX_METAL_STAGING_FAILED;
#endif
      } catch (const MondrianOpenFx::OpenClStagingFailure& error) {
        failed = true;
        std::cerr << error.what() << std::endl;
        probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
        return MONDRIAN_OPENFX_OPENCL_STAGING_FAILED;
      }
      probe.finish(MONDRIAN_OPENFX_FRAME_SETUP, phase);
    }
    bool completed = false;
    int readbackStatus = 0;
    const unsigned char* deviceReadback = nullptr;
    bool interactiveFrameUnavailable = false;
    bool purgeAvailable = !device && !ordered && !interactiveBracket;
    while (accepted(status)) {
      if (!ordered || sequential->phase == SequentialRender::Phase::Pending) {
        // The first actual Render opens the bracket after input admission.
        phase = probe.start();
        const auto first = ordered ? static_cast<double>(sequential->first) : info.frame;
        const auto last = ordered ? static_cast<double>(sequential->last) : info.frame;
        const auto beginStatus = instance->beginRenderAction(first, last, 1.0,
                                                             interactiveBracket, scale, ordered, interactiveRender, metal, opencl);
        if (!accepted(beginStatus)) { return 5; }
        if (ordered) { sequential->phase = SequentialRender::Phase::Rendering; }
        probe.finish(MONDRIAN_OPENFX_BEGIN_SEQUENCE, phase);
      }
      phase = probe.start();
      // Do not clip against the current frame: temporal Source queries have
      // their own RoD. Each input's tiling declaration still applies.
      if (!admitsCurrentOrdinals(true)) { return 7; }
      {
        frame.outputRenderWindow = renderWindow;
        MondrianOpenFx::ImageAccess images(frame, true, true, sourceRoi, named ? &namedRois : nullptr,
                                           device ? &deviceImages : nullptr);
        MondrianOpenFx::RenderParameterWriteBlock parameterWrites(frame);
        const RenderAccess access(control, exclusiveRender);
        status = access.granted
            ? instance->renderAction(info.frame, kOfxImageFieldNone, renderWindow,
                                     scale, ordered, interactiveRender, false, metal, opencl)
            : kOfxStatFailed;
      }
      probe.finish(MONDRIAN_OPENFX_PLUGIN_RENDER, phase);
      phase = probe.start();
      bool written = status == kOfxStatOK && !frame.invalidImageLifetime && outputClip->outputFetched()
          && (!sparseOutput || sparseOutput->outcome() == 1);
      if (!device && written && (floatOutput || halfOutput)) {
        written = frame.visitOutputRows(renderWindow, [&](const auto* first, size_t count) noexcept {
          if (halfOutput) { return MondrianOpenFx::finiteHalfSpan(first, count * nativePixelBytes); }
          if (rgba) {
            return MondrianOpenFx::finiteFloatRgbaSpan(first, count);
          }
          for (size_t offset = 0; offset < count * nativePixelBytes; offset += sizeof(float)) {
            float value;
            std::memcpy(&value, first + offset, sizeof(value));
            if (!MondrianOpenFx::finiteFloatSample(value)) { return false; }
          }
          return true;
        });
      }
      if (!device) { probe.finish(MONDRIAN_OPENFX_OUTPUT_VALIDATION, phase); }
      completed = written;
      if (!ordered || !written || host.auxiliary().fatal() ||
          host.auxiliary().blocked(instance->getHandle()) ||
          sequential->next == sequential->last) {
        phase = probe.start();
        const auto endStatus = ordered ? endSequentialRender(*sequential) :
            instance->endRenderAction(info.frame, info.frame, 1.0, interactiveBracket, scale,
                                      false, interactiveRender, metal, opencl);
        probe.finish(MONDRIAN_OPENFX_END_SEQUENCE, phase);
        completed = written && accepted(endStatus);
        interactiveFrameUnavailable = interactive && status == kOfxStatFailed &&
            accepted(endStatus) && !host.auxiliary().blocked(instance->getHandle());
        if (status == kOfxStatErrMemory && purgeAvailable && accepted(endStatus) &&
            (!sparseOutput || sparseOutput->outcome() == 1) &&
            !frame.invalidImageLifetime && !frame.sourceMemoryRefused.load(std::memory_order_relaxed) &&
            !host.auxiliary().fatal() && !host.auxiliary().blocked(instance->getHandle())) {
          if (control && control->abort && control->abort(control->context)) { return 6; }
          // End closed the failed bracket and released all image loans. Give
          // the same independent instance one chance to release private caches
          // within this invocation and its original allocation and time budget.
          MondrianOpenFx::ImageAccess noImages(frame, false);
          MondrianOpenFx::RenderParameterWriteBlock parameterWrites(frame);
          const auto purged = instance->purgeCachesAction();
          if (purged == kOfxStatErrFatal || host.auxiliary().fatal()) { failed = true; return 6; }
          if (control && control->abort && control->abort(control->context)) { return 6; }
          if (purged == kOfxStatOK && !host.auxiliary().blocked(instance->getHandle())) {
            if (sparseOutput) { sparseOutput->clearExposed(); }
            outputClip->resetOutputInitialization();
            status = kOfxStatOK;
            purgeAvailable = false;
            continue;
          }
        }
      }
      if (device && completed) {
        // Settle the supplied queue after the whole render bracket. Both
        // backends own their backing through this boundary and through early exits.
        phase = probe.start();
        if (openclFrame) {
          if (openclTarget) {
            if (!openclFrame->finishExternal(control)) { readbackStatus = MONDRIAN_OPENFX_OPENCL_READBACK_FAILED; }
          } else {
            deviceReadback = openclFrame->finish();
            if (!deviceReadback) { readbackStatus = MONDRIAN_OPENFX_OPENCL_READBACK_FAILED; }
          }
        }
#ifdef MONDRIAN_OPENFX_METAL
        else {
          if (metalTarget) {
            if (!metalFrame->finishSurface()) { readbackStatus = MONDRIAN_OPENFX_METAL_READBACK_FAILED; }
          } else {
            deviceReadback = metalFrame->finish();
            if (!deviceReadback) { readbackStatus = MONDRIAN_OPENFX_METAL_READBACK_FAILED; }
          }
        }
#endif
        // The device writes the full domain even for a regional publication.
        const bool externalTarget = metalTarget || openclTarget;
        completed = externalTarget ? readbackStatus == 0 :
            deviceReadback && (halfOutput ?
              MondrianOpenFx::finiteHalfSpan(deviceReadback, domainBytes) :
              MondrianOpenFx::finiteFloatRgbaSpan(deviceReadback, domainPixels));
        // A surface receipt proves GPU settlement. Its consumer validates pixels.
        probe.finish(externalTarget ? MONDRIAN_OPENFX_DISPOSITION : MONDRIAN_OPENFX_OUTPUT_VALIDATION, phase);
      }
      break;
    }
    phase = probe.start();
    if (frame.invalidImageLifetime) { failed = true; return 5; }
    if (host.auxiliary().fatal()) { failed = true; return 6; }
    if (sparseOutput && sparseOutput->outcome() != 1) {
      failed = true;
      probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
      return sparseOutput->outcome() == 0 ? MONDRIAN_OPENFX_OUTPUT_GROWTH_REFUSED : 6;
    }
    if (readbackStatus != 0) {
      failed = true;
      probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
      return readbackStatus;
    }
    // A failed native action or incomplete frame cannot become recoverable Error.
    // Preserve invalid-image and auxiliary-fatal priority before this refusal.
    if (!completed) {
      if (ordered) { failed = true; }
      probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
      if (interactiveFrameUnavailable) { return MONDRIAN_OPENFX_INTERACTIVE_FRAME_UNAVAILABLE; }
      return 5;
    }
    if (host.auxiliary().blocked(instance->getHandle())) {
      // EndSequenceRender has finished, but staged pixels are unpublished.
      if (ordered) { failed = true; return 5; }
      report.completion = MONDRIAN_OPENFX_RENDER_USER_BLOCKED;
      failed = false;
      return 0;
    }
    if ((deviceReadback || metalTarget || openclTarget) && control && control->abort &&
        control->abort(control->context)) { return 6; }
    if (deviceReadback && !readbackInTarget && (imageOutput || floatOutput)) {
      const auto& region = imageOutput ? publication : storageBounds;
      const size_t width = size_t(int64_t(region.x2) - region.x1);
      const size_t stride = deviceLayout->outputRowBytes();
      auto* destination = static_cast<unsigned char*>(frame.output);
      // Device-backed image targets keep the native bottom-up layout, including
      // directly borrowed targets that already contain these rows. The legacy
      // viewport still publishes top-down pixels.
      const int64_t rows = int64_t(region.y2) - region.y1;
      for (int64_t row = 0; row < rows; ++row) {
        if (control && control->abort && control->abort(control->context)) { return 6; }
        const int64_t y = imageOutput ? int64_t(region.y1) + row : int64_t(region.y2) - 1 - row;
        const auto* samples = deviceReadback + size_t(y - storageBounds.y1) * stride +
            size_t(int64_t(region.x1) - storageBounds.x1) * nativePixelBytes;
        const size_t bytes = width * nativePixelBytes;
        std::memcpy(destination, samples, bytes);
        destination += bytes;
      }
    }
    if (ordered && sequential->phase == SequentialRender::Phase::Rendering) { ++sequential->next; }
    if (completed) {
      if (imageOutput) {
        if (regionalTarget && !frame.visitOutputRows(publication, [&](const auto* first, size_t count) noexcept {
          const size_t chunkPixels = 64 * 1024 / nativePixelBytes;
          for (size_t offset = 0; offset < count; offset += chunkPixels) {
            if (control && control->abort && control->abort(control->context)) { return false; }
            const size_t length = std::min(chunkPixels, count - offset);
            const size_t lengthBytes = length * nativePixelBytes;
            std::memcpy(regionalTarget, first + offset * nativePixelBytes, lengthBytes);
            regionalTarget += lengthBytes;
          }
          return true;
        })) { return 6; }
        if (retainDeviceBacking) {
          bool retained = false;
          if (openclFrame) { retained = std::move(*openclFrame).retain(); }
#ifdef MONDRIAN_OPENFX_METAL
          else if (metalFrame) { retained = std::move(*metalFrame).retain(); }
#endif
          if (!retained) { failed = true; return 6; }
        }
        *image = selectedImage;
        failed = false; report.output_alpha = representation;
        report.completion = MONDRIAN_OPENFX_RENDER_IMAGE;
        probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
        return 0;
      }
      if (domainStorage || sparseOutput || (deviceReadback && halfOutput)) {
        const auto* raster = deviceReadback ? deviceReadback : static_cast<unsigned char*>(frame.output);
        auto* published = static_cast<OfxRGBAColourF*>(output);
        const size_t domainWidth = size_t(int64_t(storageBounds.x2) - storageBounds.x1);
        const size_t scalarBytes = MondrianOpenFx::sampleBytes(frame.outputDepth);
        const auto sample = [&](const unsigned char* pixel, size_t lane) noexcept {
          const auto* address = pixel + lane * scalarBytes;
          if (frame.outputDepth == MONDRIAN_OPENFX_DEPTH_BYTE) {
            return static_cast<float>(*address) / std::numeric_limits<uint8_t>::max();
          }
          if (frame.outputDepth == MONDRIAN_OPENFX_DEPTH_HALF) {
            return MondrianOpenFx::promoteFiniteHalf(address);
          }
          if (frame.outputDepth == MONDRIAN_OPENFX_DEPTH_SHORT) {
            uint16_t value;
            std::memcpy(&value, address, sizeof(value));
            return static_cast<float>(value) / std::numeric_limits<uint16_t>::max();
          }
          float value;
          std::memcpy(&value, address, sizeof(value));
          return value;
        };
        for (int y = 0; y < info.height; ++y) {
          if (deviceReadback && control && control->abort && control->abort(control->context)) { return 6; }
          for (int x = 0; x < info.width; ++x) {
            auto& target = published[size_t(info.height - 1 - y) * info.width + x];
            target = {0, 0, 0, 0};
            if (x >= storageBounds.x1 && x < storageBounds.x2 && y >= storageBounds.y1 && y < storageBounds.y2) {
              // CPU staging is top-down and device readback is bottom-up.
              const size_t row = deviceReadback ? size_t(y - storageBounds.y1) :
                  size_t(int64_t(storageBounds.y2) - 1 - y);
              const size_t index = row * domainWidth + size_t(int64_t(x) - storageBounds.x1);
              const auto* pixel = raster + index * nativePixelBytes;
              if (rgba && floatOutput) {
                std::memcpy(&target, pixel, sizeof(target));
              } else if (frame.outputComponents == MONDRIAN_OPENFX_FLOAT_COMPONENT_ALPHA) {
                target.a = sample(pixel, 0);
              } else {
                target = {sample(pixel, 0), sample(pixel, 1), sample(pixel, 2),
                          rgba ? sample(pixel, 3) : 1.0f};
              }
              if (representation == MONDRIAN_OPENFX_ALPHA_OPAQUE) { target.a = 1.0f; }
            }
          }
        }
        if (representation == MONDRIAN_OPENFX_ALPHA_OPAQUE &&
            (storageBounds.x1 > 0 || storageBounds.y1 > 0 || storageBounds.x2 < info.width || storageBounds.y2 < info.height)) {
          // Opaque describes the native image's own support, not the transparent
          // area introduced when placing that image in the requested viewport.
          representation = MONDRIAN_OPENFX_ALPHA_STRAIGHT;
        }
      }
      failed = false; report.output_alpha = representation; report.completion = MONDRIAN_OPENFX_RENDER_FRAME;
    }
    probe.finish(MONDRIAN_OPENFX_DISPOSITION, phase);
    return completed ? 0 : 5;
  }
};

// The property set owns all strings in the resulting views. Read it only
// between plugin actions, and consume the views before mutating the set.
static bool readChoiceOptions(const OFX::Host::Property::Set& properties, bool stringChoice,
                              std::vector<MondrianOpenFxChoiceOption>& choices) {
  const int count = properties.getDimension(kOfxParamPropChoiceOption);
  const int ranks = properties.getDimension(kOfxParamPropChoiceOrder);
  if (count < 1 || count > 4096 || (ranks != 0 && ranks != count) ||
      (stringChoice && properties.getDimension(kOfxParamPropChoiceEnum) != count)) { return false; }

  std::set<std::string_view> seenKeys;
  std::set<int> seenRanks;
  choices.reserve(count);
  for (int index = 0; index < count; ++index) {
    const auto& caption = properties.getStringProperty(kOfxParamPropChoiceOption, index);
    if (caption.empty() || caption.size() > 256) { return false; }
    const int rank = ranks ? properties.getIntProperty(kOfxParamPropChoiceOrder, index) : 0;
    if (ranks && !seenRanks.insert(rank).second) { return false; }
    const std::string_view key = stringChoice
        ? std::string_view(properties.getStringProperty(kOfxParamPropChoiceEnum, index))
        : std::string_view{};
    if (stringChoice && (key.empty() || key.size() > MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES ||
                         !seenKeys.insert(key).second)) { return false; }
    choices.push_back({caption.data(), caption.size(), ranks ? 1 : 0, rank, key.data(), key.size()});
  }
  return true;
}

extern "C" int mondrian_openfx_session_parameter_presentation(
    const MondrianOpenFxSession* session, size_t optionLimit,
    MondrianOpenFxParameterPresentationCallback callback, void* context) noexcept {
  if (!session || !session->instance || session->failed || !callback) { return 2; }
  const bool choicesChanged = session->frame.choicePresentationChanged.load(std::memory_order_relaxed);
  const bool enabledChanged = session->frame.parameterEnabledChanged.load(std::memory_order_relaxed);
  const bool secretChanged = session->frame.groupSecretChanged.load(std::memory_order_relaxed);
  const bool markerChanged = session->frame.timeMarkerPresentationChanged.load(std::memory_order_relaxed);
  if (!choicesChanged && !enabledChanged && !secretChanged && !markerChanged) { return 0; }
  try {
    std::vector<MondrianOpenFxChoiceOption> choices;
    const auto& descriptors = session->instance->getDescriptor().getParams();
    for (const auto& [name, parameter] : session->instance->getParams()) {
      int enabled = -1;
      int secret = -1;
      int marker = -1;
      const bool group = parameter->getType() == kOfxParamTypeGroup;
      const bool markerParameter = markerChanged && parameter->getType() == kOfxParamTypeDouble &&
          MondrianOpenFx::doubleInterpretation(*parameter) == MondrianOpenFx::DoubleInterpretation::AbsoluteTime;
      if (enabledChanged || (group && secretChanged) || markerParameter) {
        const auto descriptor = descriptors.find(name);
        if (descriptor != descriptors.end()) {
          if (enabledChanged && descriptor->second->getEnabled() != parameter->getEnabled()) {
            enabled = parameter->getEnabled() ? 1 : 0;
          }
          if (group && secretChanged && descriptor->second->getSecret() != parameter->getSecret()) {
            secret = parameter->getSecret() ? 1 : 0;
          }
          if (markerParameter) {
            const auto key = kOfxParamPropShowTimeMarker;
            const int current = parameter->getProperties().getIntProperty(key);
            const int initial = descriptor->second->getProperties().getIntProperty(key);
            if (current != initial && (current == 0 || current == 1)) marker = current;
          }
        }
      }
      choices.clear();
      const auto* ordinal = choicesChanged ? dynamic_cast<const MondrianOpenFx::ChoiceParameter*>(parameter) : nullptr;
      const auto* string = choicesChanged ? dynamic_cast<const MondrianOpenFx::StrChoiceParameter*>(parameter) : nullptr;
      if ((ordinal && ordinal->presentationChanged()) || (string && string->presentationChanged())) {
        const auto& properties = parameter->getProperties();
        const int count = properties.getDimension(kOfxParamPropChoiceOption);
        if (count < 1 || static_cast<size_t>(count) > optionLimit ||
            !readChoiceOptions(properties, string != nullptr, choices)) { return 7; }
      }
      if (enabled < 0 && secret < 0 && marker < 0 && choices.empty()) { continue; }
      optionLimit -= choices.size();
      if (callback(context, name.data(), name.size(), choices.data(), choices.size(),
                   string ? 1 : 0, enabled, group ? 1 : 0, secret, marker) != 0) { return 8; }
    }
    return 0;
  } catch (...) {
    return 7;
  }
}

static int rejectNumericDescription(MondrianOpenFxDescribeNumericIssue* issue,
                                    uint32_t kind, const std::string& name, uint32_t component) noexcept
{
  if (issue) {
    issue->kind = kind;
    issue->component = component;
    if (name.size() <= sizeof(issue->name)) {
      issue->name_length = static_cast<uint32_t>(name.size());
      std::memcpy(issue->name, name.data(), name.size());
    }
  }
  return 7;
}

static int describe(MondrianOpenFx::Host& host, const char* binary, const char* bundle,
                    const char* identifier, uint32_t versionMajor, uint32_t versionMinor, int selectedContext,
                    char* label, size_t labelCapacity, size_t* labelLength,
                    MondrianOpenFxParameterCallback callback, MondrianOpenFxClipCallback clipCallback,
                    void* context, int* selectedFrameOrder, int backend,
                    MondrianOpenFxDescribeNumericIssue* numericIssue, int* singleSourceCpuContexts,
                    MondrianOpenFxInstancePolicy* selectedInstancePolicy)
{
  OFX::Host::PluginCache cache;
  cache.setCacheVersion("mondrian-openfx-v1");
  OwnedImageEffectCache imageEffectPluginCache(host);
  imageEffectPluginCache.get().registerInCache(cache);
  SelectedBinaryBootstrap bootstrap(binary);
  const int bootstrapped = bootstrap.initialize(host);
  if (bootstrapped != 0) { return bootstrapped; }
  SelectedPluginBinary selectedBinary(binary, bundle);
  const int enumerated = selectedBinary.initialize(cache);
  if (enumerated != 0) { return enumerated; }
  int selectionStatus;
  auto* plugin = selectFilter(imageEffectPluginCache.get(), selectedBinary, identifier, versionMajor, versionMinor, selectionStatus);
  if (!plugin) { return selectionStatus; }
  const bool cpu = backend == MONDRIAN_OPENFX_RENDER_CPU;
  // Only these three contexts share the same discovery Host profile. A
  // declaration from a named-input or device profile cannot exclude them.
  if (singleSourceCpuContexts && cpu && selectedContext >= 0 && selectedContext <= 2) {
    const auto& declared = plugin->getContexts();
    *singleSourceCpuContexts = 0;
    for (int index = 0; index <= 2; ++index) {
      if (declared.count(selectedContextName(index))) {
        *singleSourceCpuContexts |= 1 << index;
      }
    }
  }
  const bool generator = selectedContext == 1;
  const char* contextName = selectedContextName(selectedContext, selectedContext == 3 || selectedContext == 4);
  auto* descriptor = plugin->getContext(contextName);
  if (!cpu && (!descriptor || !admitsDeviceFilter(*descriptor, backend))) {
    return MONDRIAN_OPENFX_DEVICE_PROFILE_UNAVAILABLE;
  }
  if (descriptor && cpu && requiresNativeGpu(*descriptor)) return MONDRIAN_OPENFX_NATIVE_GPU_REQUIRED;
  if (!descriptor || !MondrianOpenFx::FilterEffectInstance::prepareContextParameters(*descriptor, contextName) ||
      (cpu && !admitsCpu(*descriptor)) || !admitsParameterDefaults(*descriptor) ||
      !admitsFrameOrder(*descriptor, selectedFrameOrder != nullptr) ||
      !(selectedContext == 3 ? admitsTransitionDescriptor(*descriptor) :
        selectedContext == 4 ? admitsGeneralDescriptor(*descriptor) : admitsImageClips(*descriptor, generator))) { return 7; }
  MondrianOpenFxInstancePolicy policy;
  if (!readInstancePolicy(*descriptor, policy)) return 7;
  const std::string& displayName = descriptor->getLabel();
  if (displayName.size() > labelCapacity) { return 7; }
  std::memcpy(label, displayName.data(), displayName.size());
  *labelLength = displayName.size();
  int count = 0;
  for (const auto* parameter : descriptor->getParamList()) {
    const std::string& type = parameter->getType();
    // The values-only ABI is used by native frame qualification. Complete
    // Product descriptions also emit layout-only Group descriptors.
    if (type == kOfxParamTypePage || (type == kOfxParamTypeGroup && !clipCallback) ||
        (type == kOfxParamTypeCustom && !parameter->getIsPersistant())) { continue; }
    if (++count > MondrianOpenFx::Host::kMaxParameters) { return 7; }
    MondrianOpenFxParameterInfo info{};
#ifdef OFX_SUPPORTS_PARAMETRIC
    MondrianOpenFx::ParametricHandle parametricDefault{nullptr, mondrian_openfx_parametric_free};
    std::vector<MondrianOpenFxText> parametricLabels;
#endif
    info.string_file_path_exists = -1;
    info.spatial_default_coordinates = -1;
    std::vector<MondrianOpenFxChoiceOption> choices;
    // All borrowed description storage must outlive the callback below.
    std::string stringDefault;
    const std::string& name = parameter->getName();
    const std::string& label = parameter->getLabel();
    const std::string& hint = parameter->getHint();
    info.name = name.data();
    info.name_length = name.size();
    info.label = label.data();
    info.label_length = label.size();
    info.hint = hint.data();
    info.hint_length = hint.size();
    info.secret = parameter->getSecret();
    info.enabled = parameter->getEnabled();
    const auto& parent = parameter->getParentName();
    info.parent = parent.data();
    info.parent_length = parent.size();
    if (type == kOfxParamTypeGroup) {
      info.kind = MONDRIAN_OPENFX_DESCRIPTION_GROUP;
      info.group_open = parameter->getProperties().getIntProperty(kOfxParamPropGroupOpen);
      if (callback(context, &info) != 0) { return 8; }
      continue;
    }
    if (type == kOfxParamTypePushButton) {
      info.kind = MONDRIAN_OPENFX_DESCRIPTION_PUSH_BUTTON;
      if (callback(context, &info) != 0) { return 8; }
      continue;
    }
    info.can_animate = parameter->getCanAnimate();
    info.persistent = parameter->getIsPersistant();
    const auto& properties = parameter->getProperties();
    const auto layout = MondrianOpenFx::numericParameterLayout(type);
#ifdef OFX_SUPPORTS_PARAMETRIC
    if (auto* curve = dynamic_cast<const MondrianOpenFx::ParametricDescriptor*>(parameter)) {
      info.kind = MONDRIAN_OPENFX_PARAMETER_PARAMETRIC;
      info.double_type = -1;
      parametricDefault = curve->snapshot();
      info.parametric_default = parametricDefault.get();
      const int labels = std::clamp(properties.getDimension(kOfxParamPropDimensionLabel), 0,
          properties.getIntProperty(kOfxParamPropParametricDimension));
      parametricLabels.reserve(labels);
      for (int index = 0; index < labels; ++index) {
        const auto& label = properties.getStringProperty(kOfxParamPropDimensionLabel, index);
        parametricLabels.push_back({label.data(), label.size()});
      }
      info.parametric_channel_labels = parametricLabels.data();
      info.parametric_channel_label_count = parametricLabels.size();
      info.parametric_background = curve->getProperties().getPointerProperty(
          kOfxParamPropParametricInteractBackground) != nullptr;
    } else
#endif
    if (layout.kind != 0) {
      info.kind = layout.kind;
      info.double_type = -1;
      if (layout.kind == 1 || layout.kind == 7 || layout.kind == 8) {
        info.double_type = static_cast<int>(MondrianOpenFx::doubleInterpretation(*parameter));
        info.spatial_default_coordinates = MondrianOpenFx::spatialDefaultCoordinates(*parameter);
        if (info.double_type < 0 || info.spatial_default_coordinates == -2) { return 7; }
        if (info.double_type == static_cast<int>(MondrianOpenFx::DoubleInterpretation::AbsoluteTime)) {
          info.show_time_marker = properties.getIntProperty(kOfxParamPropShowTimeMarker);
          if (info.show_time_marker != 0 && info.show_time_marker != 1) { return 7; }
        }
      }
      const char* names[] = {kOfxParamPropDefault, kOfxParamPropMin, kOfxParamPropMax,
                             kOfxParamPropDisplayMin, kOfxParamPropDisplayMax};
      double* values[] = {info.default_value, info.minimum, info.maximum, info.display_minimum, info.display_maximum};
      for (int index = 0; index < layout.dimensions; ++index) {
        for (int field = 0; field < 5; ++field) {
          values[field][index] = layout.integer ? properties.getIntProperty(names[field], index)
                                               : properties.getDoubleProperty(names[field], index);
          if (!std::isfinite(values[field][index])) {
            return rejectNumericDescription(numericIssue, MONDRIAN_OPENFX_DESCRIBE_NONFINITE, name, index);
          }
        }
        if (info.minimum[index] > info.maximum[index]) {
          return rejectNumericDescription(numericIssue, MONDRIAN_OPENFX_DESCRIBE_INVERTED_BOUNDS, name, index);
        }
        if (info.display_minimum[index] > info.display_maximum[index]) {
          return rejectNumericDescription(numericIssue, MONDRIAN_OPENFX_DESCRIBE_INVERTED_DISPLAY_BOUNDS, name, index);
        }
        if (info.spatial_default_coordinates != 1 &&
            (info.default_value[index] < info.minimum[index] || info.default_value[index] > info.maximum[index])) {
          return rejectNumericDescription(numericIssue, MONDRIAN_OPENFX_DESCRIBE_DEFAULT_OUTSIDE_BOUNDS, name, index);
        }
      }
    } else if (type == kOfxParamTypeBoolean) {
      info.kind = 2;
      info.double_type = -1;
      const int value = properties.getIntProperty(kOfxParamPropDefault);
      if (value != 0 && value != 1) { return 7; }
      info.default_value[0] = value;
      info.minimum[0] = 0.0;
      info.maximum[0] = 1.0;
      info.display_minimum[0] = 0.0;
      info.display_maximum[0] = 1.0;
    } else if (type == kOfxParamTypeString || type == kOfxParamTypeCustom) {
      info.kind = type == kOfxParamTypeCustom ? 13 : 6;
      info.double_type = -1;
      if (type == kOfxParamTypeString) {
        info.string_mode = stringMode(properties);
        if (info.string_mode == 0) { return 7; }
        if (info.string_mode == 3 || info.string_mode == 4) {
          info.string_file_path_exists = properties.getIntProperty(kOfxParamPropStringFilePathExists);
          if (info.string_file_path_exists != 0 && info.string_file_path_exists != 1) { return 7; }
        }
      }
      stringDefault = properties.getStringProperty(kOfxParamPropDefault);
      if (stringDefault.size() > MONDRIAN_OPENFX_MAX_STRING_BYTES ||
          stringDefault.find('\0') != std::string::npos) { return 7; }
      info.string_default = stringDefault.data();
      info.string_default_length = stringDefault.size();
    } else if (type == kOfxParamTypeBytes) {
      info.kind = MONDRIAN_OPENFX_PARAMETER_BYTES;
      info.double_type = -1;
      const auto* value = static_cast<const OfxBytes*>(properties.getPointerProperty(kOfxParamPropDefault));
      if (value) {
        info.bytes_default = value->data;
        info.bytes_default_length = value->length;
      }
    } else if (type == kOfxParamTypeChoice || type == kOfxParamTypeStrChoice) {
      const bool stringChoice = type == kOfxParamTypeStrChoice;
      info.kind = stringChoice ? 5 : 4;
      info.double_type = -1;
      if (!readChoiceOptions(properties, stringChoice, choices)) { return 7; }
      if (stringChoice) {
        stringDefault = properties.getStringProperty(kOfxParamPropDefault);
        if (stringDefault.empty()) {
          stringDefault.assign(choices.front().key, choices.front().key_length);
        }
        if (std::none_of(choices.begin(), choices.end(), [&](const auto& option) {
              return stringDefault == std::string_view(option.key, option.key_length);
            })) { return 7; }
        info.string_default = stringDefault.data();
        info.string_default_length = stringDefault.size();
      } else {
        const int defaultIndex = properties.getIntProperty(kOfxParamPropDefault);
        if (defaultIndex < 0 || static_cast<size_t>(defaultIndex) >= choices.size()) { return 7; }
        info.default_value[0] = defaultIndex;
      }
      info.choices = choices.data();
      info.choice_count = choices.size();
    } else {
      std::cerr << "unsupported parameter type: " << type << std::endl;
      return 7;
    }
    if (layout.kind != 0) {
      const auto& interpolation = properties.getStringProperty(kOfxParamInterpType);
      if (interpolation == kOfxParamInterpTypeConstantStep) { info.preferred_interpolation = 0; }
      else if (interpolation == kOfxParamInterpTypeLinear) { info.preferred_interpolation = 1; }
      else if (interpolation == kOfxParamInterpTypeSmooth) { info.preferred_interpolation = 2; }
      else { return 7; }
    }
    if (callback(context, &info) != 0) { return 8; }
  }
  if (clipCallback) {
    const auto& clips = descriptor->getClipsByOrder();
    // One Output plus the domain's representable u16 input-slot count. This
    // bounds metadata traversal, independently of the current connected budget.
    if (clips.size() > size_t(std::numeric_limits<uint16_t>::max()) + 1) { return 7; }
    for (const auto* clip : clips) {
      if (!clip) { return 7; }
      const auto& name = clip->getName();
      if (name.empty() || name.size() > 256 || name.find('\0') != std::string::npos) { return 7; }
      MondrianOpenFxClipInfo info{};
      info.name = name.data(); info.name_length = name.size();
      info.optional = clip->isOptional(); info.temporal_access = clip->temporalAccess(); info.is_mask = clip->isMask();
      if (clip->isSupportedComponent(kOfxImageComponentRGBA)) { info.supported_components |= MONDRIAN_OPENFX_COMPONENT_RGBA; }
      if (clip->isSupportedComponent(kOfxImageComponentRGB)) { info.supported_components |= MONDRIAN_OPENFX_COMPONENT_RGB; }
      if (clip->isSupportedComponent(kOfxImageComponentAlpha)) { info.supported_components |= MONDRIAN_OPENFX_COMPONENT_ALPHA; }
      if (clipCallback(context, &info) != 0) { return 8; }
    }
  }
  if (selectedFrameOrder) { *selectedFrameOrder = frameOrder(*descriptor); }
  if (selectedInstancePolicy) { *selectedInstancePolicy = policy; }
  return 0;
}

static int describeEntry(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t versionMajor, uint32_t versionMinor, int selectedContext,
    char* label, size_t labelCapacity, size_t* labelLength,
    MondrianOpenFxParameterCallback callback, MondrianOpenFxClipCallback clipCallback, void* context,
    MondrianOpenFxDescribeNotices* notices, int* selectedFrameOrder,
    bool advertiseOverlayV2, int backend, size_t descriptorBytes,
    MondrianOpenFxDescribeNumericIssue* numericIssue, int* singleSourceCpuContexts,
    MondrianOpenFxInstancePolicy* instancePolicy) noexcept
{
  if (!notices) { return 2; }
  *notices = {};
  try {
    if (!selectedContextName(selectedContext, selectedContext == 3 || selectedContext == 4) || !binary || !bundle || !identifier || !label || !labelLength ||
        !callback || !context) { return 2; }
    DeviceQueues queues;
    MondrianOpenFx::Host host(selectedContext == 3 ? MondrianOpenFx::Host::InputProfile::NamedTransition :
        selectedContext == 4 ? MondrianOpenFx::Host::InputProfile::NamedGeneral : MondrianOpenFx::Host::InputProfile::SingleSource,
        advertiseOverlayV2 ? MondrianOpenFx::Host::OverlaySupport::ViewerV2 : MondrianOpenFx::Host::OverlaySupport::Disabled,
        1, descriptorBytes);
    int status;
    try {
      const auto describeSelected = [&] {
        return describe(host, binary, bundle, identifier, versionMajor, versionMinor, selectedContext,
                        label, labelCapacity, labelLength, callback, clipCallback, context,
                        selectedFrameOrder, backend, numericIssue, singleSourceCpuContexts, instancePolicy);
      };
      if (!queues.open(host, backend)) {
        // An unavailable device has issued no plug-in callbacks.
        notices->complete = 1;
        return MONDRIAN_OPENFX_DEVICE_PROFILE_UNAVAILABLE;
      }
#ifdef MONDRIAN_OPENFX_METAL
      status = queues.metalHandle() ?
          MondrianOpenFx::withMetalAutoreleasePool(describeSelected) : describeSelected();
#else
      status = describeSelected();
#endif
    } catch (const ImageEffectHostBusy&) { status = MONDRIAN_OPENFX_HOST_BUSY; }
    catch (const std::exception& error) {
      std::cerr << "OpenFX description failed: " << error.what() << std::endl;
      status = 6;
    } catch (...) { status = 6; }
    // describe's cache/bootstrap/module owners have retired, including Unload
    // callbacks they actually issued. Callbacks after this snapshot (Host's
    // destruction) are deliberately outside the whole-request observation.
    try { host.auxiliary().describeNotices(*notices); }
    catch (...) { *notices = {}; } // Observation failure never replaces native status.
    return status;
  } catch (const ImageEffectHostBusy&) { return MONDRIAN_OPENFX_HOST_BUSY; }
  catch (...) { return 6; }
}

extern "C" int mondrian_openfx_describe(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t versionMajor, uint32_t versionMinor, int selectedContext,
    char* label, size_t labelCapacity, size_t* labelLength,
    MondrianOpenFxParameterCallback callback, void* context,
    MondrianOpenFxDescribeNotices* notices) noexcept
{
  return describeEntry(binary, bundle, identifier, versionMajor, versionMinor, selectedContext,
                        label, labelCapacity, labelLength, callback, nullptr, context, notices, nullptr, false, MONDRIAN_OPENFX_RENDER_CPU, 0, nullptr, nullptr, nullptr);
}

extern "C" int mondrian_openfx_describe_with_clips(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t versionMajor, uint32_t versionMinor, int selectedContext,
    char* label, size_t labelCapacity, size_t* labelLength,
    MondrianOpenFxParameterCallback callback, MondrianOpenFxClipCallback clipCallback, void* context,
    MondrianOpenFxDescribeNotices* notices, int* selectedFrameOrder,
    int advertiseOverlayV2, int describeBackend, size_t descriptorBytes,
    MondrianOpenFxDescribeNumericIssue* numericIssue, int* singleSourceCpuContexts,
    MondrianOpenFxInstancePolicy* instancePolicy) noexcept
{
  if (numericIssue) { *numericIssue = {}; }
  if (singleSourceCpuContexts) { *singleSourceCpuContexts = -1; }
  if (instancePolicy) { *instancePolicy = {-1, -1}; }
  if (!clipCallback || !selectedFrameOrder || (advertiseOverlayV2 != 0 && advertiseOverlayV2 != 1) ||
      (describeBackend != MONDRIAN_OPENFX_RENDER_CPU &&
        (!deviceCapability(describeBackend) || selectedContext != 0))) {
    if (notices) { *notices = {}; }
    return 2;
  }
  *selectedFrameOrder = -1;
  return describeEntry(binary, bundle, identifier, versionMajor, versionMinor, selectedContext,
                        label, labelCapacity, labelLength, callback, clipCallback, context, notices,
                        selectedFrameOrder, advertiseOverlayV2 != 0, describeBackend,
                        descriptorBytes, numericIssue, singleSourceCpuContexts, instancePolicy);
}

static bool validSessionOptions(const MondrianOpenFxSessionOptions* options) {
  if (!options) return true;
  if (options->parameter_bytes_budget > static_cast<size_t>(std::numeric_limits<ptrdiff_t>::max())) return false;
  if (MondrianOpenFx::ThreadSuite::residentBytes(options->callback_workers) == 0) { return false; }
  if (options->backend != MONDRIAN_OPENFX_RENDER_CPU &&
      !deviceCapability(options->backend)) { return false; }
  const auto& gl = options->vulkan_gl_device;
  const auto hasUuid = [](const uint8_t (&uuid)[16]) {
    return std::any_of(uuid, uuid + sizeof(uuid), [](uint8_t byte) { return byte != 0; });
  };
  if (hasUuid(gl.device_uuid) != hasUuid(gl.driver_uuid) ||
      ((hasUuid(gl.device_uuid) || options->dx12_adapter_luid) &&
       options->backend != MONDRIAN_OPENFX_RENDER_OPENCL_BUFFERS) ||
      (hasUuid(gl.device_uuid) && options->dx12_adapter_luid)) return false;
#ifndef _WIN32
  if (options->dx12_adapter_luid) return false;
#endif
  switch (options->overlay) {
    case MONDRIAN_OPENFX_OVERLAY_DISABLED:
    case MONDRIAN_OPENFX_OVERLAY_ADVERTISE_V2:
      return true;
    case MONDRIAN_OPENFX_OVERLAY_DRAW_V2:
      return options->kind != MONDRIAN_OPENFX_RENDER_ORDERED;
    default:
      return false;
  }
}

static MondrianOpenFx::Host::OverlaySupport overlaySupport(const MondrianOpenFxSessionOptions* options) {
  using Support = MondrianOpenFx::Host::OverlaySupport;
  return options && options->overlay != MONDRIAN_OPENFX_OVERLAY_DISABLED
      ? Support::ViewerV2 : Support::Disabled;
}

static bool allowsViewerOverlayActions(const MondrianOpenFxSessionOptions* options) {
  return options && options->overlay == MONDRIAN_OPENFX_OVERLAY_DRAW_V2;
}

template<class Initialize>
static int initializeSession(const MondrianOpenFxSessionOptions* options, Initialize initialize) {
#ifdef MONDRIAN_OPENFX_METAL
  if (options && options->backend == MONDRIAN_OPENFX_RENDER_METAL_BUFFERS) {
    return MondrianOpenFx::withMetalAutoreleasePool(initialize);
  }
#else
  (void)options;
#endif
  return initialize();
}

static int finishSessionCreation(std::unique_ptr<MondrianOpenFxSession>& session, int status,
    const MondrianOpenFxSessionOptions* options, const MondrianOpenFxInvocationControl* control,
    MondrianOpenFxSession** output, MondrianOpenFxSession** retired) noexcept {
  if (status == 0) {
    session->host.auxiliary().bindControl(nullptr);
    session->host.settleConstructionMemory();
    *output = session.release();
  } else if (retired &&
      (!options || (options->kind == 0 && options->backend == MONDRIAN_OPENFX_RENDER_CPU)) &&
      control && control->abort && control->abort(control->context)) {
    // Close all actions while borrowed construction inputs and callbacks are live.
    // The bootstrap still pins the module until the worker publishes completion.
    session->closeActions();
    session->host.auxiliary().bindControl(nullptr);
    session->host.settleConstructionMemory();
    *retired = session.release();
  }
  return status;
}

extern "C" int mondrian_openfx_session_create(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t versionMajor, uint32_t versionMinor, int selectedContext,
    const uint8_t* image_namespace,
    const void* input, size_t bytes, const MondrianOpenFxFrameInfo* info,
    const MondrianOpenFxParameter* parameters, int count,
    const MondrianOpenFxSessionOptions* renderMode,
    MondrianOpenFxSession** output, const MondrianOpenFxInvocationControl* control,
    MondrianOpenFxSession** retired) noexcept
{
  if (!output || output == retired) { return 2; }
  *output = nullptr;
  if (retired) { *retired = nullptr; }
  if (!image_namespace || !validSessionOptions(renderMode)) { return 2; }
  std::array<uint8_t, 16> namespaceCopy{};
  std::copy_n(image_namespace, namespaceCopy.size(), namespaceCopy.begin());
  if (std::all_of(namespaceCopy.begin(), namespaceCopy.end(), [](uint8_t byte) { return byte == 0; })) { return 2; }
  try {
    if (!selectedContextName(selectedContext) || !binary || !bundle || !identifier || !info || count < 0 || count > MondrianOpenFx::Host::kMaxParameters ||
        (count != 0 && !parameters)) { return 2; }
    MondrianOpenFx::FrameState initial;
    initial.imageNamespace = namespaceCopy;
    const int loaded = loadFrame(initial, input, bytes, *info, selectedContext == 1);
    if (loaded != 0) { return loaded; }
    return initializeSession(renderMode, [&]() {
      auto session = std::make_unique<MondrianOpenFxSession>(
          MondrianOpenFx::Host::InputProfile::SingleSource, overlaySupport(renderMode),
          allowsViewerOverlayActions(renderMode), renderMode ? renderMode->callback_workers : 1,
          renderMode ? renderMode->parameter_bytes_budget : 0, control);
      const int status = session->initialize(binary, bundle, identifier, versionMajor, versionMinor, initial,
                                             selectedContext, parameters, count, renderMode, control);
      return finishSessionCreation(session, status, renderMode, control, output, retired);
    });
  } catch (const ImageEffectHostBusy&) { return MONDRIAN_OPENFX_HOST_BUSY; }
  catch (const std::exception& error) {
    std::cerr << "OpenFX session creation failed: " << error.what() << std::endl;
    return 6;
  } catch (...) { return 6; }
}

extern "C" int mondrian_openfx_session_create_named(
    const char* binary, const char* bundle, const char* identifier,
    uint32_t versionMajor, uint32_t versionMinor, int selectedContext,
    const uint8_t* imageNamespace, size_t bytes, const MondrianOpenFxFrameInfo* info,
    const MondrianOpenFxNamedInput* inputs, size_t inputCount,
    const MondrianOpenFxParameter* parameters, int count,
    const MondrianOpenFxInvocationControl* control, const MondrianOpenFxSessionOptions* renderMode,
    MondrianOpenFxSession** output, MondrianOpenFxSession** retired) noexcept
{
  if (!output || output == retired) { return 2; }
  *output = nullptr;
  if (retired) { *retired = nullptr; }
  try {
    if ((selectedContext != 0 && selectedContext != 2 && selectedContext != 3 && selectedContext != 4) ||
        !binary || !bundle || !identifier || !imageNamespace || !info ||
        count < 0 || count > MondrianOpenFx::Host::kMaxParameters || (count && !parameters) ||
        (selectedContext == 3 && !hasTransitionSnapshot(parameters, count)) || !validSessionOptions(renderMode)) { return 2; }
    MondrianOpenFx::FrameState initial;
    std::copy_n(imageNamespace, initial.imageNamespace.size(), initial.imageNamespace.begin());
    if (std::all_of(initial.imageNamespace.begin(), initial.imageNamespace.end(), [](uint8_t byte) { return byte == 0; }) ||
        loadFrame(initial, nullptr, bytes, *info, true) != 0) { return 2; }
    if (!initial.namedInputs.configure(inputs, inputCount, info->frame, initial.renderScale(), control,
        selectedContext == 0 || selectedContext == 2 ?
        MondrianOpenFx::NamedInputs::SamplingBinding::CurrentSource :
        MondrianOpenFx::NamedInputs::SamplingBinding::FixedPorts)) {
      return control && control->abort && control->abort(control->context) ? 6 : 2;
    }
    // Single-image contexts retain their mandated Source. Transition retains
    // its mandatory pair; General uses the actual context descriptor.
    if (selectedContext == 0 || selectedContext == 2) {
      if (!sourceTableMatchesFrameInfo(inputs, inputCount, *info)) { return 2; }
    }
    if (selectedContext == 3 && (initial.namedInputs.size() != 2 ||
        !initial.namedInputs.metadata(kOfxImageEffectTransitionSourceFromClipName) ||
        !initial.namedInputs.metadata(kOfxImageEffectTransitionSourceToClipName))) { return 2; }
    return initializeSession(renderMode, [&]() {
      auto session = std::make_unique<MondrianOpenFxSession>(selectedContext == 3 ?
          MondrianOpenFx::Host::InputProfile::NamedTransition : selectedContext == 4 ?
          MondrianOpenFx::Host::InputProfile::NamedGeneral : MondrianOpenFx::Host::InputProfile::SingleSource,
          overlaySupport(renderMode), allowsViewerOverlayActions(renderMode),
          renderMode ? renderMode->callback_workers : 1,
          renderMode ? renderMode->parameter_bytes_budget : 0, control);
      session->host.auxiliary().bindControl(control);
      const int status = session->initialize(binary, bundle, identifier, versionMajor, versionMinor,
                                             initial, selectedContext, parameters, count, renderMode, control);
      return finishSessionCreation(session, status, renderMode, control, output, retired);
    });
  } catch (const ImageEffectHostBusy&) { return MONDRIAN_OPENFX_HOST_BUSY; }
  catch (const std::exception& error) {
    std::cerr << "OpenFX named session creation failed: " << error.what() << std::endl;
    return 6;
  } catch (...) { return 6; }
}

template<class Probe>
static int renderSessionEntry(
    MondrianOpenFxSession* session, const void* input, void* output, size_t bytes,
    const MondrianOpenFxFrameInfo* info, const MondrianOpenFxParameter* parameters,
    int count, MondrianOpenFxRenderReport* report,
    const MondrianOpenFxInvocationControl* control,
    MondrianOpenFxNativeDiagnostic* diagnostic, Probe& probe,
    const MondrianOpenFxSourceFrame* sources, size_t sourceCount,
    const MondrianOpenFxSourceProvider* provider,
    const MondrianOpenFxNamedInput* namedInputs = nullptr, size_t namedCount = 0,
    bool namedInvocation = false, MondrianOpenFxOutputDomain* domainQuery = nullptr,
    const MondrianOpenFxOutputTargetProvider* target = nullptr,
    MondrianOpenFxOutputImageSpec* image = nullptr) noexcept
{
  if (report) {
    report->completion = MONDRIAN_OPENFX_RENDER_UNSET;
    report->output_alpha = MONDRIAN_OPENFX_ALPHA_INVALID;
    report->required_transient_bytes = 0;
    report->retained_parameter_bytes = 0;
    report->retained_device_bytes = 0;
    report->retained_suite_memory_bytes = 0;
  }
  if (!session) { return 2; }
  try {
    if (!report) { session->failed = true; return 2; }
    if (!info) { session->failed = true; return 2; }
    AuxiliaryControlBorrow borrowed(session->host.auxiliary(), control);
    OFX::Host::Memory::SuiteBudget::GrantScope suiteMemory(
        session->host.suiteMemoryBudget(), control ? control->context : nullptr,
        control ? control->acquire_suite_memory : nullptr);
    struct DiagnosticBorrow final {
      MondrianOpenFx::FrameState& frame;
      DiagnosticBorrow(MondrianOpenFx::FrameState& value, MondrianOpenFxNativeDiagnostic* diagnostic) : frame(value) {
        frame.renderDiagnostic = diagnostic;
      }
      ~DiagnosticBorrow() { frame.renderDiagnostic = nullptr; }
    } diagnosticBorrow(session->frame, diagnostic);
    const auto render = [&]() {
      return session->render(input, output, bytes, *info, parameters, count, *report, control, probe,
                             sources, sourceCount, provider, namedInputs, namedCount, namedInvocation,
                             domainQuery, target, image);
    };
#ifdef MONDRIAN_OPENFX_METAL
    int status = session->metalQueueHandle() ? MondrianOpenFx::withMetalAutoreleasePool(render) : render();
#else
    int status = render();
#endif
    // This single publication boundary also covers Identity/UserBlocked and
    // EndSequenceRender. A plugin cannot publish by ignoring a query error.
    if (session->frame.invalidChoiceDomain.load(std::memory_order_relaxed) ||
        (status == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME &&
         !session->admitsCurrentOrdinals(true))) {
      session->failed = true;
      if (status == 0) {
        report->completion = MONDRIAN_OPENFX_RENDER_UNSET;
        report->output_alpha = MONDRIAN_OPENFX_ALPHA_INVALID;
        status = 7;
      }
    }
    const auto phase = probe.start();
    report->retained_parameter_bytes = session->host.retainedParameterBytes();
    report->retained_device_bytes = session->queues.idleFrameBytes();
    report->retained_suite_memory_bytes = suiteMemory.close();
    session->host.auxiliary().report(report->feedback);
    probe.finish(MONDRIAN_OPENFX_AUXILIARY_REPORT, phase);
    return status;
  } catch (const std::exception& error) {
    session->failed = true;
    std::cerr << "OpenFX session render failed: " << error.what() << std::endl;
    return 6;
  } catch (...) { session->failed = true; return 6; }
}

extern "C" int mondrian_openfx_canonical_region_from_pixel_bounds(
    const MondrianOpenFxSourceBounds* pixels, double par, double sx, double sy,
    double* canonical) noexcept {
  if (!pixels || !canonical) { return 0; }
  OfxRectD region{};
  if (!MondrianOpenFx::canonicalRegionOfDefinition(
      {pixels->x1, pixels->y1, pixels->x2, pixels->y2}, par, {sx, sy}, region)) { return 0; }
  canonical[0] = region.x1; canonical[1] = region.y1;
  canonical[2] = region.x2; canonical[3] = region.y2;
  return 1;
}

extern "C" int mondrian_openfx_source_support_matches_pixel_bounds(
    const MondrianOpenFxSourceBounds* pixels, const double* canonical,
    double par, double sx, double sy) noexcept {
  return pixels && canonical && MondrianOpenFx::sourceSupportMatches(
      {pixels->x1,pixels->y1,pixels->x2,pixels->y2}, canonical, par, {sx,sy}) ? 1 : 0;
}

extern "C" int mondrian_openfx_output_domain_matches_sampling(
    const MondrianOpenFxOutputDomain* domain, double par, double sx, double sy) noexcept
{
  if (!domain) { return 0; }
  const auto* r = domain->canonical_rod;
  const auto* p = domain->pixel_rod;
  OfxRectI pixels{}; size_t count = 0;
  return MondrianOpenFx::pixelRegionOfDefinition({r[0], r[1], r[2], r[3]}, par, {sx, sy}, pixels, count) &&
      MondrianOpenFx::sameRegion(pixels, {p[0], p[1], p[2], p[3]});
}

extern "C" int mondrian_openfx_session_render_image(
    MondrianOpenFxSession* session, const void* input, size_t bytes,
    const MondrianOpenFxFrameInfo* info, const MondrianOpenFxParameter* parameters,
    int count, MondrianOpenFxRenderReport* report,
    const MondrianOpenFxInvocationControl* control, MondrianOpenFxNativeDiagnostic* diagnostic,
    const MondrianOpenFxSourceFrame* sources, size_t sourceCount,
    const MondrianOpenFxSourceProvider* provider,
    const MondrianOpenFxNamedInput* namedInputs, size_t namedCount,
    const MondrianOpenFxOutputTargetProvider* target,
    MondrianOpenFxOutputImageSpec* image) noexcept
{
  if (image) { *image = {}; }
  const bool named = session && session->frame.namedInputs.configured();
  const auto invoke = [&](auto& probe) {
    const int status = renderSessionEntry(session, input, nullptr, bytes, info, parameters, count,
        report, control, diagnostic, probe, sources, sourceCount, provider, namedInputs, namedCount,
        named, nullptr, target, image);
    if (image && (status != 0 || !report || report->completion != MONDRIAN_OPENFX_RENDER_IMAGE)) {
      *image = {};
    }
    return status;
  };
  if (diagnostic) {
    MondrianOpenFx::TimedRenderProbe probe(*diagnostic);
    return invoke(probe);
  }
  MondrianOpenFx::NoRenderProbe probe;
  return invoke(probe);
}

extern "C" int mondrian_openfx_session_query_output_domain(
    MondrianOpenFxSession* session, const void* input, size_t bytes,
    const MondrianOpenFxFrameInfo* info, const MondrianOpenFxParameter* parameters,
    int count, MondrianOpenFxRenderReport* report,
    const MondrianOpenFxInvocationControl* control, MondrianOpenFxNativeDiagnostic* diagnostic,
    const MondrianOpenFxSourceFrame* sources, size_t sourceCount,
    const MondrianOpenFxSourceProvider* provider,
    const MondrianOpenFxNamedInput* namedInputs, size_t namedCount,
    MondrianOpenFxOutputDomain* domain) noexcept
{
  if (!domain) { return 2; }
  *domain = {};
  const bool named = session && session->frame.namedInputs.configured();
  if (diagnostic) {
    MondrianOpenFx::TimedRenderProbe probe(*diagnostic);
    return renderSessionEntry(session, input, nullptr, bytes, info, parameters, count, report, control,
        diagnostic, probe, sources, sourceCount, provider, namedInputs, namedCount, named, domain);
  }
  MondrianOpenFx::NoRenderProbe probe;
  return renderSessionEntry(session, input, nullptr, bytes, info, parameters, count, report, control,
      nullptr, probe, sources, sourceCount, provider, namedInputs, namedCount, named, domain);
}

extern "C" int mondrian_openfx_session_render(
    MondrianOpenFxSession* session, const void* input, void* output, size_t bytes,
    const MondrianOpenFxFrameInfo* info, const MondrianOpenFxParameter* parameters,
    int count, MondrianOpenFxRenderReport* report,
    const MondrianOpenFxInvocationControl* control,
    MondrianOpenFxNativeDiagnostic* diagnostic) noexcept
{
  return mondrian_openfx_session_render_sources(session, input, output, bytes, info,
      parameters, count, report, control, diagnostic, nullptr, 0);
}

extern "C" int mondrian_openfx_session_render_sources(
    MondrianOpenFxSession* session, const void* input, void* output, size_t bytes,
    const MondrianOpenFxFrameInfo* info, const MondrianOpenFxParameter* parameters,
    int count, MondrianOpenFxRenderReport* report,
    const MondrianOpenFxInvocationControl* control,
    MondrianOpenFxNativeDiagnostic* diagnostic,
    const MondrianOpenFxSourceFrame* sources, size_t sourceCount) noexcept
{
  return mondrian_openfx_session_render_resolved(session, input, output, bytes, info,
      parameters, count, report, control, diagnostic, sources, sourceCount, nullptr);
}

extern "C" int mondrian_openfx_session_render_resolved(
    MondrianOpenFxSession* session, const void* input, void* output, size_t bytes,
    const MondrianOpenFxFrameInfo* info, const MondrianOpenFxParameter* parameters,
    int count, MondrianOpenFxRenderReport* report,
    const MondrianOpenFxInvocationControl* control,
    MondrianOpenFxNativeDiagnostic* diagnostic,
    const MondrianOpenFxSourceFrame* sources, size_t sourceCount,
    const MondrianOpenFxSourceProvider* provider) noexcept
{
  if (diagnostic) {
    MondrianOpenFx::TimedRenderProbe probe(*diagnostic);
    return renderSessionEntry(session, input, output, bytes, info, parameters, count, report, control, diagnostic, probe, sources, sourceCount, provider);
  }
  MondrianOpenFx::NoRenderProbe probe;
  return renderSessionEntry(session, input, output, bytes, info, parameters, count, report, control, nullptr, probe, sources, sourceCount, provider);
}

extern "C" int mondrian_openfx_session_render_named(
    MondrianOpenFxSession* session, void* output, size_t bytes, const MondrianOpenFxFrameInfo* info,
    const MondrianOpenFxNamedInput* inputs, size_t inputCount,
    const MondrianOpenFxParameter* parameters, int count, MondrianOpenFxRenderReport* report,
    const MondrianOpenFxInvocationControl* control, MondrianOpenFxNativeDiagnostic* diagnostic) noexcept
{
  if (!session || !session->frame.namedInputs.configured()) {
    if (report) {
      report->completion = MONDRIAN_OPENFX_RENDER_UNSET;
      report->output_alpha = MONDRIAN_OPENFX_ALPHA_INVALID;
      report->required_transient_bytes = 0;
    }
    return 2;
  }
  if (diagnostic) {
    MondrianOpenFx::TimedRenderProbe probe(*diagnostic);
    return renderSessionEntry(session, nullptr, output, bytes, info, parameters, count, report, control,
                               diagnostic, probe, nullptr, 0, nullptr, inputs, inputCount, true);
  }
  MondrianOpenFx::NoRenderProbe probe;
  return renderSessionEntry(session, nullptr, output, bytes, info, parameters, count, report, control,
                             nullptr, probe, nullptr, 0, nullptr, inputs, inputCount, true);
}

extern "C" int mondrian_openfx_session_close_gui(MondrianOpenFxSession* session,
    MondrianOpenFxFeedback* feedback, int* invoked) noexcept {
  if (!session || session->failed || !feedback || !invoked) { return 2; }
  *invoked = 0;
  try {
    auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(session->instance.get());
    if (!filter) { session->failed = true; return 6; }
    const bool wasOpen = filter->isInterfaceOpen();
    const OfxStatus status = filter->setInterfaceOpen(false);
    if (wasOpen) {
      // This action did not begin another Render invocation. Drain its notices
      // now so neither a later frame nor destruction can relabel/lose them.
      session->host.auxiliary().report(*feedback);
      *invoked = 1;
    }
    // A failed plugin-private UI teardown is a legal action reply. The real
    // generic GUI has nevertheless closed and End has been paired once.
    if (status == kOfxStatOK || status == kOfxStatReplyDefault || status == kOfxStatFailed) { return 0; }
    session->failed = true;
    return 5;
  } catch (...) { session->failed = true; return 6; }
}

namespace {
MondrianOpenFx::OverlayView overlayView(const MondrianOpenFxSession& session,
    const MondrianOpenFxOverlayGeometry& geometry) noexcept {
  MondrianOpenFx::OverlayView view{
      session.frame.info.frame, session.frame.renderScale(),
      {geometry.pixel_scale[0], geometry.pixel_scale[1]},
      {geometry.viewport_size[0], geometry.viewport_size[1]}, {}};
  static_assert(std::extent_v<decltype(geometry.palette)> == std::tuple_size_v<decltype(view.palette)>);
  for (size_t i = 0; i < view.palette.size(); ++i) {
    const auto& c = geometry.palette[i];
    view.palette[i] = {c[0], c[1], c[2], c[3]};
  }
  return view;
}
}

extern "C" int mondrian_openfx_session_overlay_content(MondrianOpenFxSession* session) noexcept {
  if (!session || session->failed || !session->instance || !session->viewerOverlayActions) {
    return MONDRIAN_OPENFX_OVERLAY_NONE;
  }
  if (session->discardPreparedLegacyViewer && !session->legacyViewerSurface->isPreparing()) {
    session->legacyViewerSurface.reset();
    session->discardPreparedLegacyViewer = false;
  }
  try {
    return session->host.viewerOverlayContent(session->instance->getDescriptor());
  } catch (...) {
    return MONDRIAN_OPENFX_OVERLAY_NONE;
  }
}

extern "C" int mondrian_openfx_session_draw_overlay(MondrianOpenFxSession* session,
    const MondrianOpenFxOverlayGeometry* geometry, void* context, MondrianOpenFxOverlayEmit emit,
    size_t commands, size_t points, size_t textBytes, int* redraw,
    MondrianOpenFxFeedback* feedback, int* reported) noexcept {
  if (!reported) { return kOfxStatErrValue; }
  *reported = 0;
  if (!session || session->failed || !session->instance) { return kOfxStatErrBadHandle; }
  if (mondrian_openfx_session_overlay_content(session) != MONDRIAN_OPENFX_OVERLAY_COMMANDS) {
    return kOfxStatErrUnsupported;
  }
  if (!geometry || !emit || !redraw || !feedback) { return kOfxStatErrValue; }
  auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(session->instance.get());
  if (!filter) { return kOfxStatErrBadHandle; }
  *redraw = 0;
  const auto view = overlayView(*session, *geometry);
  struct Callback {
    void* context;
    MondrianOpenFxOverlayEmit emit;
  } callback{context, emit};
  const MondrianOpenFx::OverlayDrawSink sink{&callback,
    [](void* opaque, const MondrianOpenFx::OverlayCommand& source) noexcept {
      static_assert(sizeof(OfxPointD) == 2 * sizeof(double) &&
          alignof(OfxPointD) == alignof(double) && offsetof(OfxPointD, y) == sizeof(double));
      auto& target = *static_cast<Callback*>(opaque);
      const MondrianOpenFxOverlayCommand command{
          {source.colour.r, source.colour.g, source.colour.b, source.colour.a},
          source.lineWidth, source.stipple, source.primitive, source.points, source.pointCount,
          source.text, source.textBytes, source.textAlignment};
      return target.emit(target.context, &command) != 0;
    }, commands, points, textBytes};
  bool requestsRedraw = false;
  const auto status = filter->drawViewerOverlay(view, &sink, requestsRedraw);
  *redraw = status == kOfxStatOK && requestsRedraw;
  // Draw shares persistent state with the effect. Drain transient notices
  // before another Render or teardown can acquire their provenance.
  session->host.auxiliary().report(*feedback);
  *reported = 1;
  return status;
}

extern "C" int mondrian_openfx_session_draw_parametric_background(MondrianOpenFxSession* session,
    const char* name, size_t nameBytes, const MondrianOpenFxParametricView* geometry,
    uint8_t* rgba, size_t bytes, int* redraw, MondrianOpenFxFeedback* feedback,
    int* reported) noexcept {
  if (!reported) return kOfxStatErrValue;
  *reported = 0;
  if (!session || session->failed || !session->instance) return kOfxStatErrBadHandle;
  if (!session->viewerOverlayActions) return kOfxStatErrUnsupported;
  if (!name || !nameBytes || nameBytes > 1024 || std::memchr(name, 0, nameBytes) ||
      !geometry || !rgba || !redraw || !feedback) return kOfxStatErrValue;
  *redraw = 0;
#ifdef OFX_SUPPORTS_PARAMETRIC
  auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(session->instance.get());
  if (!filter) return kOfxStatErrBadHandle;
  MondrianOpenFx::ParametricBackgroundView view{
      {geometry->bounds[0], geometry->bounds[1], geometry->bounds[2], geometry->bounds[3]},
      geometry->width, geometry->height, session->frame.info.frame, session->frame.renderScale(),
  };
  bool requestsRedraw = false;
  const auto status = filter->drawParametricBackground({name, nameBytes}, view, rgba, bytes,
                                                      requestsRedraw);
  *redraw = status == kOfxStatOK && requestsRedraw;
  session->host.auxiliary().report(*feedback);
  *reported = 1;
  return status;
#else
  return kOfxStatErrUnsupported;
#endif
}

extern "C" int mondrian_openfx_session_prepare_legacy_overlay(MondrianOpenFxSession* session) noexcept {
  if (mondrian_openfx_session_overlay_content(session) != MONDRIAN_OPENFX_OVERLAY_LEGACY_RASTER)
    return kOfxStatErrUnsupported;
  try {
    using Surface = MondrianOpenFx::LegacyGlSurface;
    if (!session->legacyViewerSurface)
      session->legacyViewerSurface = std::make_unique<Surface>(Surface::Backing::Invocation);
    session->discardPreparedLegacyViewer = false;
    switch (session->legacyViewerSurface->prepare()) {
      case Surface::Preparation::Ready: return kOfxStatOK;
      case Surface::Preparation::Pending: return kOfxStatReplyDefault;
      case Surface::Preparation::Unavailable: return kOfxStatErrUnsupported;
    }
  } catch (const std::bad_alloc&) {
    return kOfxStatErrMemory;
  } catch (...) {
    return kOfxStatFailed;
  }
  return kOfxStatFailed;
}

extern "C" int mondrian_openfx_session_draw_legacy_overlay(MondrianOpenFxSession* session,
    const MondrianOpenFxOverlayGeometry* geometry, const double projection[6],
    uint32_t width, uint32_t height, uint8_t* rgba, size_t bytes, int* redraw,
    MondrianOpenFxFeedback* feedback, int* reported) noexcept {
  if (!reported) return kOfxStatErrValue;
  *reported = 0;
  if (!session || session->failed || !session->instance) return kOfxStatErrBadHandle;
  if (mondrian_openfx_session_overlay_content(session) != MONDRIAN_OPENFX_OVERLAY_LEGACY_RASTER) {
    return kOfxStatErrUnsupported;
  }
  if (!geometry || !projection || !redraw || !feedback ||
      geometry->viewport_size[0] != width || geometry->viewport_size[1] != height) {
    return kOfxStatErrValue;
  }
  *redraw = 0;
  auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(session->instance.get());
  if (!filter) return kOfxStatErrBadHandle;
  const auto view = overlayView(*session, *geometry);
  if (!MondrianOpenFx::validOverlayView(view)) return kOfxStatErrValue;
  try {
    using Surface = MondrianOpenFx::LegacyGlSurface;
    if (!session->legacyViewerSurface) {
      session->legacyViewerSurface = std::make_unique<Surface>(Surface::Backing::Invocation);
    }
    Surface::ClipProjection clip{};
    std::copy_n(projection, clip.size(), clip.begin());
    struct Call {
      MondrianOpenFx::FilterEffectInstance& filter;
      const MondrianOpenFx::OverlayView& view;
      bool redraw = false;
      OfxStatus status = kOfxStatFailed;
    } call{*filter, view};
    const bool drawn = session->legacyViewerSurface->drawProjected(width, height, clip, rgba, bytes,
        [](void* opaque) {
          auto& call = *static_cast<Call*>(opaque);
          call.status = call.filter.drawViewerOverlay(call.view, nullptr, call.redraw);
          return call.status == kOfxStatOK;
        }, &call);
    *redraw = drawn && call.redraw;
    session->host.auxiliary().report(*feedback);
    *reported = 1;
    return !drawn && call.status == kOfxStatOK ? kOfxStatFailed : call.status;
  } catch (const std::bad_alloc&) {
    return kOfxStatErrMemory;
  } catch (...) {
    return kOfxStatFailed;
  }
}

extern "C" int mondrian_openfx_session_input_overlay(MondrianOpenFxSession* session,
    const MondrianOpenFxOverlayGeometry* geometry, const MondrianOpenFxOverlayInput* input,
    void* editContext, MondrianOpenFxOverlayEditEmit emitEdit, MondrianOpenFxBytesEditEmit emitBytes,
    MondrianOpenFxOverlayLabelEmit emitLabel, int captureKeyframes, int* redraw,
    int* keyEditGroup, MondrianOpenFxFeedback* feedback, int* reported) noexcept {
  if (!reported) return kOfxStatErrValue;
  *reported = 0;
  if (!session || session->failed || !session->instance) return kOfxStatErrBadHandle;
  if (!session->viewerOverlayActions) return kOfxStatErrUnsupported;
  if (!geometry || !input || !redraw || !keyEditGroup || !feedback) return kOfxStatErrValue;
  auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(session->instance.get());
  if (!filter) return kOfxStatErrBadHandle;
  if (!filter->hasViewerOverlay()) return kOfxStatReplyDefault;
  bool requestsRedraw = false;
  const auto status = session->withViewerContext([&] {
    return filter->inputViewerOverlay(overlayView(*session, *geometry), *input,
        editContext, emitEdit, emitBytes, emitLabel, captureKeyframes != 0, requestsRedraw, *keyEditGroup);
  });
  *redraw = requestsRedraw;
  session->host.auxiliary().report(*feedback);
  *reported = 1;
  return status;
}

static int capturePrivateParameterEdits(MondrianOpenFxSession* session, std::string_view button,
    void* context, MondrianOpenFxOverlayEditEmit emit, MondrianOpenFxBytesEditEmit emitBytes,
    MondrianOpenFxFeedback* feedback, int* reported) noexcept {
  if (!reported || !feedback) return kOfxStatErrValue;
  *reported = 0;
  if (!session || session->failed || !session->instance) return kOfxStatErrBadHandle;
  auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(session->instance.get());
  if (!filter) return kOfxStatErrBadHandle;
  const auto status = filter->capturePrivateState(context, emit, emitBytes, button);
  session->host.auxiliary().report(*feedback);
  *reported = 1;
  return status;
}

extern "C" int mondrian_openfx_session_capture_private_state(MondrianOpenFxSession* session,
    void* context, MondrianOpenFxOverlayEditEmit emit, MondrianOpenFxBytesEditEmit emitBytes,
    MondrianOpenFxFeedback* feedback, int* reported) noexcept {
  return capturePrivateParameterEdits(session, {}, context, emit, emitBytes, feedback, reported);
}

extern "C" int mondrian_openfx_session_press_button(MondrianOpenFxSession* session,
    const char* name, size_t nameLength, void* context, MondrianOpenFxOverlayEditEmit emit,
    MondrianOpenFxBytesEditEmit emitBytes, MondrianOpenFxFeedback* feedback, int* reported) noexcept {
  if (!name || nameLength == 0 || nameLength > 1024 || std::memchr(name, 0, nameLength)) {
    if (reported) *reported = 0;
    return kOfxStatErrValue;
  }
  return capturePrivateParameterEdits(session, {name, nameLength}, context, emit, emitBytes, feedback, reported);
}

extern "C" int mondrian_openfx_session_close_overlay(MondrianOpenFxSession* session,
    MondrianOpenFxFeedback* feedback, int* reported) noexcept {
  if (!reported || !feedback) { return kOfxStatErrValue; }
  *reported = 0;
  if (!session || !session->instance) { return kOfxStatErrBadHandle; }
  if (!session->viewerOverlayActions) { return kOfxStatErrUnsupported; }
  auto* filter = dynamic_cast<MondrianOpenFx::FilterEffectInstance*>(session->instance.get());
  if (!filter) { return kOfxStatErrBadHandle; }
  if (!filter->hasViewerOverlay() && !session->legacyViewerSurface) { return kOfxStatReplyDefault; }
  const auto status = session->closeViewer(*filter);
  session->host.auxiliary().report(*feedback);
  *reported = 1;
  return status;
}

extern "C" void mondrian_openfx_session_close_actions(MondrianOpenFxSession* session) noexcept
{
#ifdef MONDRIAN_OPENFX_METAL
  if (session->metalQueueHandle()) {
    MondrianOpenFx::withMetalAutoreleasePool([&]() {
      session->closeActions();
      return 0;
    });
    return;
  }
#endif
  session->closeActions();
}

extern "C" size_t mondrian_openfx_session_release_idle_device_backing(
    MondrianOpenFxSession* session) noexcept
{
  return session ? session->queues.releaseIdleFrame() : 0;
}

extern "C" void mondrian_openfx_session_destroy(MondrianOpenFxSession* session) noexcept
{
#ifdef MONDRIAN_OPENFX_METAL
  if (session && session->metalQueueHandle()) {
    MondrianOpenFx::withMetalAutoreleasePool([&]() {
      delete session;
      return 0;
    });
    return;
  }
#endif
  delete session;
}

extern "C" size_t mondrian_openfx_session_resident_bytes(void) noexcept {
  return MondrianOpenFx::AuxSuite::residentBytes() + MondrianOpenFx::Host::generalMemoryResidentBytes() +
      sizeof(OFX::Host::Memory::SuiteBudget) + sizeof(OFX::Host::Memory::Pool) +
      sizeof(OFX::Host::Memory::SuiteBudget::GrantScope) +
      sizeof(MondrianOpenFxSession::RenderState) + sizeof(MondrianOpenFx::OverlayParameterEdits) +
      2 * MONDRIAN_OPENFX_MAX_STRING_BYTES;
}

extern "C" bool mondrian_openfx_session_begin_idle_suite_grant(
    MondrianOpenFxSession* session, size_t limit) noexcept
{
  try {
    return session && session->host.suiteMemoryBudget().setLimit(limit);
  } catch (...) { return false; }
}

extern "C" bool mondrian_openfx_session_settle_idle_suite_grant(
    MondrianOpenFxSession* session, size_t* retained) noexcept
{
  try {
    return session && retained && session->host.suiteMemoryBudget().settleLimit(*retained);
  } catch (...) { return false; }
}
