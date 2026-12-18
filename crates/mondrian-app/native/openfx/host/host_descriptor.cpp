// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause

#include <iostream>
#include <fstream>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <stdexcept>
#include <memory>
#include <utility>

// ofx
#include "ofxCore.h"
#include "ofxImageEffect.h"
#include "ofxGPURender.h"
#include "ofxInteract.h"
#include "ofxMemory.h"
#include "ofxPixels.h"
#ifdef OFX_SUPPORTS_PARAMETRIC
#include "ofxParametricParam.h"
#endif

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

namespace MondrianOpenFx
{
  // The exclusive SDK host lifetime lease covers load, callbacks and unload.
  static Host* activeHost() noexcept {
    return dynamic_cast<Host*>(OFX::Host::ImageEffect::gImageEffectHost);
  }

  AuxSuite* activeAuxSuite() noexcept {
    auto* host = activeHost();
    return host ? &host->auxiliary() : nullptr;
  }

  Host::GeneralMemory::~GeneralMemory() {
    for (const auto& [address, charge] : live) {
      std::free(address);
    }
  }

  OfxStatus Host::allocateMemory(void* handle, std::size_t bytes, void** output) noexcept {
    if (!output) {
      return kOfxStatErrValue;
    }
    *output = nullptr;
    auto* host = activeHost();
    if (!host) {
      return kOfxStatErrBadHandle;
    }
    try {
      // A resident Host owns its sole effect instance. Keep its allocations
      // available through DestroyInstance and module unload for plugin cleanup.
      if (handle && !host->_aux.ownsInstance(handle)) {
        return kOfxStatErrBadHandle;
      }
      const auto payload = bytes ? bytes : 1;
      auto charge = host->suiteMemoryBudget().reserve(payload);
      std::unique_ptr<void, decltype(&std::free)> storage(std::malloc(payload), &std::free);
      if (!storage) {
        return kOfxStatErrMemory;
      }
      std::lock_guard<std::mutex> lock(host->_memory.gate);
      host->_memory.live.try_emplace(storage.get(), std::move(charge));
      *output = storage.release();
      return kOfxStatOK;
    } catch (const std::bad_alloc&) {
      return kOfxStatErrMemory;
    } catch (...) {
      return kOfxStatFailed;
    }
  }

  OfxStatus Host::releaseMemory(void* address) noexcept {
    auto* host = activeHost();
    if (!host || !address) {
      return kOfxStatErrBadHandle;
    }
    try {
      // Keep the charge through free, but release it outside the registry lock.
      const auto entry = [host, address] {
        std::lock_guard<std::mutex> lock(host->_memory.gate);
        return host->_memory.live.extract(address);
      }();
      if (entry.empty()) {
        return kOfxStatErrBadHandle;
      }
      std::free(address);
      return kOfxStatOK;
    } catch (...) {
      return kOfxStatFailed;
    }
  }

  class AuxiliaryDescriptor final : public AuxRegistrationGuard,
                                    public OFX::Host::ImageEffect::Descriptor {
    std::unique_ptr<OFX::Host::Interact::Descriptor> _viewerOverlay;

  public:
    AuxiliaryDescriptor(AuxSuite& suite, OFX::Host::ImageEffect::ImageEffectPlugin* plugin)
        : AuxRegistrationGuard(suite, false), OFX::Host::ImageEffect::Descriptor(plugin) {
      bindAuxiliary(getHandle());
    }
    AuxiliaryDescriptor(AuxSuite& suite, const OFX::Host::ImageEffect::Descriptor& source,
                        OFX::Host::ImageEffect::ImageEffectPlugin* plugin)
        : AuxRegistrationGuard(suite, false), OFX::Host::ImageEffect::Descriptor(source, plugin) {
      bindAuxiliary(getHandle());
    }
    AuxiliaryDescriptor(AuxSuite& suite, const std::string& bundle,
                        OFX::Host::ImageEffect::ImageEffectPlugin* plugin)
        : AuxRegistrationGuard(suite, false), OFX::Host::ImageEffect::Descriptor(bundle, plugin) {
      bindAuxiliary(getHandle());
    }

    auto viewerOverlayEntry() {
      const auto entry = getProps().getPointerProperty(kOfxImageEffectPluginPropOverlayInteractV2);
      if (entry) return std::make_pair(MONDRIAN_OPENFX_OVERLAY_COMMANDS,
          reinterpret_cast<OfxPluginEntryPoint*>(entry));
      if (auto* legacy = getOverlayInteractMainEntry()) {
        return std::make_pair(MONDRIAN_OPENFX_OVERLAY_LEGACY_RASTER, legacy);
      }
      return std::make_pair(MONDRIAN_OPENFX_OVERLAY_NONE, static_cast<OfxPluginEntryPoint*>(nullptr));
    }

    OFX::Host::Interact::Descriptor* viewerOverlayDescription(MondrianOpenFxOverlayContent expected) {
      const auto [content, entry] = viewerOverlayEntry();
      if (content != expected || !entry) return nullptr;
      if (!_viewerOverlay) {
        _viewerOverlay = std::make_unique<OFX::Host::Interact::Descriptor>();
        _viewerOverlay->setEntryPoint(entry);
      }
      return _viewerOverlay.get();
    }
  };

  MondrianOpenFxOverlayContent Host::viewerOverlayContent(OFX::Host::ImageEffect::Descriptor& effect) {
    auto* descriptor = _viewerOverlayV2 ? dynamic_cast<AuxiliaryDescriptor*>(&effect) : nullptr;
    return descriptor ? descriptor->viewerOverlayEntry().first : MONDRIAN_OPENFX_OVERLAY_NONE;
  }

  OFX::Host::Interact::Descriptor* Host::viewerOverlayDescription(
      OFX::Host::ImageEffect::Descriptor& effect, MondrianOpenFxOverlayContent expected) {
    auto* descriptor = _viewerOverlayV2 ? dynamic_cast<AuxiliaryDescriptor*>(&effect) : nullptr;
    return descriptor ? descriptor->viewerOverlayDescription(expected) : nullptr;
  }

  OFX::Host::ImageEffect::Base* Host::effectFromHandle(OfxImageEffectHandle handle) {
    // Base::getHandle publishes the Base address. Membership authenticates
    // the reverse cast for the duration of the live Host/SDK callback scope.
    return _aux.ownsEffect(handle) ? reinterpret_cast<OFX::Host::ImageEffect::Base*>(handle) : nullptr;
  }

  const void* Host::fetchSuite(const char* name, int version) {
    if (!name) {
      return nullptr;
    }
    if (std::strcmp(name, kOfxMemorySuite) == 0) {
      static const OfxMemorySuiteV1 suite{allocateMemory, releaseMemory};
      return version == 1 ? &suite : nullptr;
    }
    if (std::strcmp(name, kOfxInteractSuite) == 0) {
      return _viewerOverlayV2 ? OFX::Host::Interact::GetSuite(version) : nullptr;
    }
    if (std::strcmp(name, kOfxDrawSuite) == 0) {
      return _viewerOverlayV2 && version == 1 ? viewerDrawSuite() : nullptr;
    }
    if (std::strcmp(name, kOfxMessageSuite) == 0 ||
        std::strcmp(name, kOfxProgressSuite) == 0 ||
        std::strcmp(name, kOfxTimeLineSuite) == 0) {
      return _aux.fetchSuite(name, version);
    }
    return OFX::Host::ImageEffect::Host::fetchSuite(name, version);
  }

  Host::Host(InputProfile profile, OverlaySupport overlays, unsigned callbackWorkers,
             std::size_t descriptorBytes, const void* memoryContext,
             OFX::Host::Memory::SuiteBudget::GrantScope::Acquire acquireMemory)
      : OFX::Host::ImageEffect::Host(memoryContext, acquireMemory),
        _threads(callbackWorkers), _viewerOverlayV2(overlays == OverlaySupport::ViewerV2)
  {
    if (descriptorBytes) {
      _descriptorBytesBudget = OFX::Host::Param::SetDescriptor::makeBytesStorageBudget(descriptorBytes);
    }
    _properties.setIntProperty(kOfxPropAPIVersion, 1, 0);
    _properties.setIntProperty(kOfxPropAPIVersion, _viewerOverlayV2 ? 5 : 4, 1);
    _properties.setStringProperty(kOfxPropName, "Mondrian");
    _properties.setStringProperty(kOfxPropLabel, "Mondrian");
    _properties.setIntProperty(kOfxPropVersion, 1, 0);
    _properties.setIntProperty(kOfxPropVersion, 0, 1);
    _properties.setStringProperty(kOfxPropVersionLabel, "1.0");
    _properties.setIntProperty(kOfxImageEffectHostPropIsBackground, 0);
    _properties.setIntProperty(kOfxImageEffectPropSupportsOverlays, _viewerOverlayV2 ? 1 : 0);
    _properties.setIntProperty(kOfxImageEffectPropSupportsMultiResolution, 1);
    // Explicit Source image regions are views of admitted backing. Output may
    // remain full RoD; this capability does not promise upstream tile pruning.
    _properties.setIntProperty(kOfxImageEffectPropSupportsTiles, true);
    // Source images are resolved inside the current invocation by the original
    // graph owner. Output remains current-time.
    _properties.setIntProperty(kOfxImageEffectPropTemporalClipAccess, true);
    // The offline complete-image route can prove an ordered range. Other
    // routes admit only instances whose result does not depend on frame order.
    _properties.setIntProperty(kOfxImageEffectInstancePropSequentialRender, 2);
    _properties.setStringProperty(kOfxImageEffectPropSupportedComponents, kOfxImageComponentRGBA, 0);
    _properties.setStringProperty(kOfxImageEffectPropSupportedComponents, kOfxImageComponentAlpha, 1);
    _properties.setStringProperty(kOfxImageEffectPropSupportedComponents, kOfxImageComponentRGB, 2);
    _properties.setStringProperty(kOfxImageEffectPropSupportedPixelDepths, kOfxBitDepthFloat, 0);
    _properties.setStringProperty(kOfxImageEffectPropSupportedPixelDepths, kOfxBitDepthShort, 1);
    _properties.setStringProperty(kOfxImageEffectPropSupportedPixelDepths, kOfxBitDepthByte, 2);
    _properties.setStringProperty(kOfxImageEffectPropSupportedPixelDepths, kOfxBitDepthHalf, 3);
    _properties.createProperty({kOfxImageEffectPropCPURenderSupported,
                               OFX::Host::Property::eString, 1, true, "true"});
    _properties.setStringProperty(kOfxImageEffectPropSupportedContexts, kOfxImageEffectContextFilter, 0);
    _properties.setStringProperty(kOfxImageEffectPropSupportedContexts, kOfxImageEffectContextGenerator, 1);
    _properties.setStringProperty(kOfxImageEffectPropSupportedContexts, kOfxImageEffectContextRetimer, 2);
    // Only the additive named-input entry points can uphold this profile.
    // Discovery and legacy owners retain their existing capability contract.
    if (profile == InputProfile::NamedTransition) {
      _properties.setStringProperty(kOfxImageEffectPropSupportedContexts, kOfxImageEffectContextTransition, 3);
    } else if (profile == InputProfile::NamedGeneral) {
      _properties.setStringProperty(kOfxImageEffectPropSupportedContexts, kOfxImageEffectContextGeneral, 3);
    }
    _properties.setIntProperty(kOfxImageEffectPropSupportsMultipleClipDepths, 1);
    _properties.setIntProperty(kOfxImageEffectPropSupportsMultipleClipPARs,
        profile != InputProfile::SingleSource ? 1 : 0);
    _properties.setIntProperty(kOfxImageEffectPropSetableFrameRate, 0);
    _properties.setIntProperty(kOfxImageEffectPropSetableFielding, 0);
    _properties.setIntProperty(kOfxParamHostPropSupportsCustomInteract, 0 );
    _properties.setIntProperty(kOfxParamHostPropSupportsStringAnimation, 0 );
    _properties.setIntProperty(kOfxParamHostPropSupportsChoiceAnimation, 1 );
    _properties.setIntProperty(kOfxParamHostPropSupportsStrChoice, 1);
    _properties.setIntProperty(kOfxParamHostPropSupportsStrChoiceAnimation, 1);
    _properties.setIntProperty(kOfxParamHostPropSupportsBooleanAnimation, 1 );
#ifdef OFX_SUPPORTS_PARAMETRIC
    _properties.setIntProperty(kOfxParamHostPropSupportsParametricAnimation, 1);
#endif
    _properties.setIntProperty(kOfxParamHostPropSupportsCustomAnimation, descriptorBytes != 0);
    _properties.setIntProperty(kOfxParamHostPropMaxParameters, kMaxParameters);
    _properties.setIntProperty(kOfxParamHostPropMaxPages, 0);
    _properties.setIntProperty(kOfxParamHostPropPageRowColumnCount, 0, 0 );
    _properties.setIntProperty(kOfxParamHostPropPageRowColumnCount, 0, 1 );
  }

  OFX::Host::ImageEffect::Instance* Host::newInstance(void* clientData,
                                                      OFX::Host::ImageEffect::ImageEffectPlugin* plugin,
                                                      OFX::Host::ImageEffect::Descriptor& desc,
                                                      const std::string& context)
  {
    if (!clientData) { throw std::invalid_argument("filter frame state is missing"); }
    return new FilterEffectInstance(plugin, desc, context,
        *static_cast<FrameState*>(clientData), _aux);
  }

  void Host::initDescriptor(OFX::Host::ImageEffect::Descriptor* desc)
  {
    auto& properties = desc->getProps();
    properties.createProperty({kOfxImageEffectPropCPURenderSupported,
                               OFX::Host::Property::eString, 1, false, "true"});
    // A plugin can declare its V2 entry even when this host cannot open it.
    // createProperty leaves the plugin's value intact on context copies.
    properties.createProperty({kOfxImageEffectPluginPropOverlayInteractV2,
                               OFX::Host::Property::ePointer, 1, false, nullptr});
  }

  OFX::Host::ImageEffect::Descriptor* Host::admitDescriptor(
      std::unique_ptr<OFX::Host::ImageEffect::Descriptor> descriptor) {
    if (_descriptorBytesBudget) descriptor->offerBytesStorage(_descriptorBytesBudget);
    return descriptor.release();
  }

  /// Override this to create a descriptor, this makes the 'root' descriptor
  OFX::Host::ImageEffect::Descriptor *Host::makeDescriptor(OFX::Host::ImageEffect::ImageEffectPlugin* plugin)
  {
    return admitDescriptor(std::make_unique<AuxiliaryDescriptor>(_aux, plugin));
  }

  /// used to construct a context description, rootContext is the main context
  OFX::Host::ImageEffect::Descriptor *Host::makeDescriptor(const OFX::Host::ImageEffect::Descriptor &rootContext,
                                                           OFX::Host::ImageEffect::ImageEffectPlugin *plugin)
  {
    return admitDescriptor(std::make_unique<AuxiliaryDescriptor>(_aux, rootContext, plugin));
  }

  /// used to construct populate the cache
  OFX::Host::ImageEffect::Descriptor *Host::makeDescriptor(const std::string &bundlePath,
                                                           OFX::Host::ImageEffect::ImageEffectPlugin *plugin)
  {
    return admitDescriptor(std::make_unique<AuxiliaryDescriptor>(_aux, bundlePath, plugin));
  }

  /// message
  OfxStatus Host::vmessage(const char* type,
                           const char* id,
                           const char* format,
                           va_list args)
  {
    return _aux.message(nullptr, type, id, format, args);
  }

  OfxStatus Host::setPersistentMessage(const char* type,
                                       const char* id,
                                       const char* format,
                                       va_list args)
  {
    return _aux.persistent(nullptr, type, id, format, args);
  }

  OfxStatus Host::clearPersistentMessage()
  {
    return _aux.clear(nullptr);
  }
}
