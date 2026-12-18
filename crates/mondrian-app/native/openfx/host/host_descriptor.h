// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause
#ifndef HOST_DEMO_HOST_DESCRIPTOR_H
#define HOST_DEMO_HOST_DESCRIPTOR_H

#include "thread_suite.h"
#include "aux_suite.h"
#include "render.h"
#include <memory>
#include <mutex>
#include <map>

namespace MondrianOpenFx {

  /// a host combines several things...
  ///    - a factory to create a new instance of your plugin
  ///      - it also gets to filter some calls during in the
  ///        API to check for validity and perform custom
  ///        operations (eg: add extra properties).
  ///    - it provides a description of the host application
  ///      which is passed back to the plugin.
  class Host : public OFX::Host::ImageEffect::Host
  {
    struct GeneralMemory {
      explicit GeneralMemory(OFX::Host::Memory::SuiteBudget& budget) : live(&budget) {}
      ~GeneralMemory();
      std::mutex gate;
      std::pmr::map<void*, OFX::Host::Memory::SuiteBudget::Reservation> live;
    };

    // Reverse destruction joins callback computation before reclaiming
    // suite allocations and auxiliary facts.
    AuxSuite _aux;
    GeneralMemory _memory{suiteMemoryBudget()};
    ThreadSuite _threads;
    static OfxStatus allocateMemory(void*, std::size_t, void**) noexcept;
    static OfxStatus releaseMemory(void*) noexcept;
    bool _viewerOverlayV2;
    std::shared_ptr<OFX::Host::Param::BytesStorageBudget> _descriptorBytesBudget;
    OFX::Host::ImageEffect::Descriptor* admitDescriptor(
        std::unique_ptr<OFX::Host::ImageEffect::Descriptor> descriptor);
  public:
    // Per descriptor (and its instance), including Group, Page and PushButton.
    static constexpr int kMaxParameters = 4096;
    enum class InputProfile { SingleSource, NamedTransition, NamedGeneral };
    enum class OverlaySupport { Disabled, ViewerV2 };
    explicit Host(InputProfile = InputProfile::SingleSource,
                  OverlaySupport = OverlaySupport::Disabled, unsigned callbackWorkers = 1,
                  std::size_t descriptorBytes = 0, const void* memoryContext = nullptr,
                  OFX::Host::Memory::SuiteBudget::GrantScope::Acquire acquireMemory = nullptr);
    MondrianOpenFxOverlayContent viewerOverlayContent(OFX::Host::ImageEffect::Descriptor&);
    OFX::Host::Interact::Descriptor* viewerOverlayDescription(OFX::Host::ImageEffect::Descriptor&,
        MondrianOpenFxOverlayContent);
    AuxSuite& auxiliary() noexcept { return _aux; }
    std::size_t retainedParameterBytes() const noexcept {
      return OFX::Host::Param::SetDescriptor::reservedBytes(_descriptorBytesBudget.get());
    }
    static std::size_t generalMemoryResidentBytes() noexcept { return sizeof(GeneralMemory); }
    OFX::Host::ImageEffect::Base* effectFromHandle(OfxImageEffectHandle) override;
    const void* fetchSuite(const char*, int) override;
    void initDescriptor(OFX::Host::ImageEffect::Descriptor*) override;
    unsigned exchangeCallbackWidth(unsigned workers) noexcept { return _threads.exchangeActionWidth(workers); }
    bool scanSource(OfxThreadFunctionV1* function, void* context) noexcept {
      return _threads.run(function, ThreadSuite::maxWorkers, context, true) == kOfxStatOK;
    }
    OfxStatus multiThread(OfxThreadFunctionV1 function, unsigned count, void* argument) override { return _threads.run(function, count, argument); }
    OfxStatus multiThreadNumCPUS(unsigned* output) const override { return _threads.numCPUs(output); }
    OfxStatus multiThreadIndex(unsigned* output) const override { return _threads.index(output); }
    int multiThreadIsSpawnedThread() const override { return _threads.isSpawned(); }
    OfxStatus mutexCreate(OfxMutexHandle* output, int count) override { return _threads.createMutex(output, count); }
    OfxStatus mutexDestroy(OfxMutexHandle handle) override { return _threads.destroyMutex(handle); }
    OfxStatus mutexLock(OfxMutexHandle handle) override { return _threads.lockMutex(handle); }
    OfxStatus mutexUnLock(OfxMutexHandle handle) override { return _threads.unlockMutex(handle); }
    OfxStatus mutexTryLock(OfxMutexHandle handle) override { return _threads.tryMutex(handle); }

    /// Create a new instance of an image effect plug-in.
    ///
    /// It is called by ImageEffectPlugin::createInstance which the
    /// client code calls when it wants to make a new instance.
    ///
    ///   \arg clientData - the clientData passed into the ImageEffectPlugin::createInstance
    ///   \arg plugin - the plugin being created
    ///   \arg desc - the descriptor for that plugin
    ///   \arg context - the context to be created in
    virtual OFX::Host::ImageEffect::Instance* newInstance(void* clientData,
                                                          OFX::Host::ImageEffect::ImageEffectPlugin* plugin,
                                                          OFX::Host::ImageEffect::Descriptor& desc,
                                                          const std::string& context);

    /// Override this to create a descriptor, this makes the 'root' descriptor
    virtual OFX::Host::ImageEffect::Descriptor *makeDescriptor(OFX::Host::ImageEffect::ImageEffectPlugin* plugin);

    /// used to construct a context description, rootContext is the main context
    virtual OFX::Host::ImageEffect::Descriptor *makeDescriptor(const OFX::Host::ImageEffect::Descriptor &rootContext,
                                                               OFX::Host::ImageEffect::ImageEffectPlugin *plug);

    /// used to construct populate the cache
    virtual OFX::Host::ImageEffect::Descriptor *makeDescriptor(const std::string &bundlePath,
                                                               OFX::Host::ImageEffect::ImageEffectPlugin *plug);

    /// vmessage
    virtual OfxStatus vmessage(const char* type,
                               const char* id,
                               const char* format,
                               va_list args);

    /// vmessage
    virtual OfxStatus setPersistentMessage(const char* type,
                                           const char* id,
                                           const char* format,
                                           va_list args);
    /// vmessage
    virtual OfxStatus clearPersistentMessage();

#ifdef OFX_SUPPORTS_OPENGLRENDER
    /// @see OfxImageEffectOpenGLRenderSuiteV1.flushResources()
    virtual OfxStatus flushOpenGLResources() const { return kOfxStatFailed; };
#endif
  };

  // my ofx host object
  extern Host gOfxHost;

}

#endif // HOST_DEMO_HOST_DESCRIPTOR_H
