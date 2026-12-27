// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause
#include <iostream>
#include <fstream>
#include <cassert>
#include <algorithm>
#include <cmath>
#include <ctime>

// ofx
#include "ofxCore.h"
#include "ofxImageEffect.h"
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
#include "sparse_output_raster.h"

namespace MondrianOpenFx {
  FrameImage::FrameImage(FilterClipInstance &clip, const SourceFrameView& source,
                         size_t sourceIndex, const OfxRectI& bounds)
    : OFX::Host::ImageEffect::Image(clip) /// this ctor will set basic props on the image
    , _frame(clip.frameState())
  {
    const auto& state = clip.frameState();
    const OfxRectI rod = clip.isOutput() ? state.outputPixelRod :
        OfxRectI{source.rod.x1, source.rod.y1, source.rod.x2, source.rod.y2};
    const OfxRectI stored = clip.isOutput() ? rod :
        OfxRectI{source.x,source.y,source.x+source.width,source.y+source.height};
    const int width = stored.x2 - stored.x1;
    const size_t pixelBytes = clip.isOutput() ? state.outputPixelBytes() :
        packedPixelBytes(state.namedInputs.configured() ? componentsFromName(clip.getComponents())
                                                       : MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA,
                         depthFromName(clip.getPixelDepth()));
    const size_t rowBytes = width * pixelBytes;
    // Each fetch gets its own properties and borrows the invocation backing.
    // View bounds may shrink without changing the storage stride.
    const auto* data = static_cast<const unsigned char*>(
        clip.isOutput() ? static_cast<const void*>(state.output) : source.pixels);

    // Image-owned metadata identifies this binding, not its reusable address.
    if (clip.isOutput()) { setStringProperty(kOfxImagePropUniqueIdentifier, state.outputIdentifier); }
    else if (!state.namedInputs.configured() && sourceIndex == 0) { setStringProperty(kOfxImagePropUniqueIdentifier, state.sourceIdentifier); }
    else { setStringProperty(kOfxImagePropUniqueIdentifier, state.inputIdentifier(clip.getName(), sourceIndex)); }
    setStringProperty(kOfxImagePropField, kOfxImageFieldNone);

    setDoublePropertyN(kOfxImageEffectPropRenderScale, state.info.render_scale, 2);

    if (const auto* device = state.deviceImages) {
      setPointerProperty(kOfxImagePropData, clip.isOutput() ? device->outputBuffer : device->sourceBuffer);
      setIntProperty(kOfxImagePropRowBytes, static_cast<int>(rowBytes));
    } else {
      const auto* origin = data + size_t(stored.y2 - 1 - bounds.y1) * rowBytes
                                + size_t(bounds.x1 - stored.x1) * pixelBytes;
      setPointerProperty(kOfxImagePropData, const_cast<unsigned char*>(origin));
      setIntProperty(kOfxImagePropRowBytes, -static_cast<int>(rowBytes));
    }

    // bounds and rod
    const int imageBounds[]{bounds.x1, bounds.y1, bounds.x2, bounds.y2};
    const int imageRod[]{rod.x1, rod.y1, rod.x2, rod.y2};
    setIntPropertyN(kOfxImagePropBounds, imageBounds, 4);
    setIntPropertyN(kOfxImagePropRegionOfDefinition, imageRod, 4);
    _frame.imageHandles.fetch_add(1);
  }

  FrameImage::~FrameImage() { _frame.imageHandles.fetch_sub(1); }

  FilterClipInstance::FilterClipInstance(FilterEffectInstance* effect, OFX::Host::ImageEffect::ClipDescriptor *desc)
    : OFX::Host::ImageEffect::ClipInstance(effect, *desc)
    , _effect(effect)
    , _name(desc->getName())
  {
  }

  const FrameState& FilterClipInstance::frameState() const
  {
    return _effect->frameState();
  }

  void FilterClipInstance::resetOutputInitialization()
  {
    // The next Output fetch initializes its own writable region. No image
    // handles may be held across attempts.
    _outputInitialization = OutputInitialization::None;
  }

  void FilterClipInstance::initializeOutput(const OfxRectI& bounds)
  {
    if (_outputInitialization == OutputInitialization::Full) { return; }
    const auto& frame = frameState();
    const auto& rod = frame.outputPixelRod;
    const auto& window = frame.outputRenderWindow;
    const bool wider = bounds.x1 < window.x1 || bounds.y1 < window.y1 ||
                       bounds.x2 > window.x2 || bounds.y2 > window.y2;
    if (!wider && _outputInitialization == OutputInitialization::Window) { return; }

    auto* diagnostic = frame.renderDiagnostic;
    const auto started = diagnostic ? DiagnosticClock::now() : DiagnosticClock::time_point{};
    uint64_t cleared = 0;
    const auto clear = [&](const OfxRectI& region) {
      frame.visitOutputRows(region, [&](auto* first, size_t count) noexcept {
        const size_t bytes = count * frame.outputPixelBytes();
        std::memset(first, 0, bytes);
        cleared += bytes;
        return true;
      });
    };
    if (!wider) {
      clear(window);
      _outputInitialization = sameRegion(window, rod) ? OutputInitialization::Full
                                                      : OutputInitialization::Window;
    } else {
      if (_outputInitialization == OutputInitialization::None) {
        clear(rod);
      } else {
        // A larger view can coexist with earlier handles. Initialize the
        // outside bands once without touching their already exposed window.
        clear({rod.x1, rod.y1, rod.x2, window.y1});
        clear({rod.x1, window.y2, rod.x2, rod.y2});
        clear({rod.x1, window.y1, window.x1, window.y2});
        clear({window.x2, window.y1, rod.x2, window.y2});
      }
      _outputInitialization = OutputInitialization::Full;
    }
    if (diagnostic) {
      ++diagnostic->output_clear_calls;
      diagnostic->output_pixel_bytes = frame.outputPixelBytes();
      diagnostic->output_clear_bytes += cleared;
      uint64_t elapsed = 0;
      if (!diagnosticNanoseconds(started, elapsed) ||
          elapsed > std::numeric_limits<uint64_t>::max() - diagnostic->output_clear_ns) {
        diagnostic->counter_overflowed = 1;
      } else {
        diagnostic->output_clear_ns += elapsed;
      }
    }
  }

  FilterClipInstance::~FilterClipInstance() = default;

  /// Connected clips admit Float32; disconnected clips have no source depth.
  const std::string &FilterClipInstance::getUnmappedBitDepth() const
  {
    static const std::string connected(kOfxBitDepthFloat);
    static const std::string disconnected(kOfxBitDepthNone);
    return getConnected() ? connected : disconnected;
  }

  /// Connected clips admit RGBA; disconnected clips have no source components.
  const std::string &FilterClipInstance::getUnmappedComponents() const
  {
    static const std::string connected(kOfxImageComponentRGBA);
    static const std::string disconnected(kOfxImageComponentNone);
    return getConnected() ? connected : disconnected;
  }

  // PreMultiplication -
  //
  //  kOfxImageOpaque - the image is opaque and so has no premultiplication state
  //  kOfxImagePreMultiplied - the image is premultiplied by it's alpha
  //  kOfxImageUnPreMultiplied - the image is unpremultiplied
  const std::string &FilterClipInstance::getPremult() const
  {
    if (isOutput()) { return _effect->getOutputPreMultiplication(); }
    static const std::string straight(kOfxImageUnPreMultiplied);
    static const std::string associated(kOfxImagePreMultiplied);
    static const std::string opaque(kOfxImageOpaque);
    const auto* input = frameState().namedInputs.metadata(_name);
    if (input && getComponents() == kOfxImageComponentRGB) { return opaque; }
    switch (input ? input->alpha : frameState().info.source_alpha) {
      case 1: return associated;
      case 2: return opaque;
      default: return straight; // loadFrame admitted exactly one known ABI value.
    }
  }

  // Pixel Aspect Ratio -
  //
  //  The pixel aspect ratio of a clip or image.
  double FilterClipInstance::getAspectRatio() const
  {
    const auto* input = frameState().namedInputs.metadata(_name);
    return input ? input->par : frameState().info.pixel_aspect_ratio;
  }

  // Frame Rate -
  double FilterClipInstance::getFrameRate() const
  {
    return frameState().info.frame_rate;
  }

  // Frame Range (startFrame, endFrame) -
  //
  //  The frame range over which a clip has images.
  void FilterClipInstance::getFrameRange(double &startFrame, double &endFrame) const
  {
    if (isOutput() && _effect->getContext() == kOfxImageEffectContextGeneral) {
      const auto* effect = dynamic_cast<const FilterEffectInstance*>(_effect);
      if (!effect) { throw OFX::Host::Property::Exception(kOfxStatErrBadHandle); }
      const auto range = effect->outputTimeDomain();
      startFrame = range.min; endFrame = range.max;
      return;
    }
    const auto* input = frameState().namedInputs.metadata(_name);
    startFrame = input ? input->first : frameState().info.first_frame;
    endFrame = input ? input->last : frameState().info.last_frame;
  }

  /// Field Order - Which spatial field occurs temporally first in a frame.
  /// \returns
  ///  - kOfxImageFieldNone - the clip material is unfielded
  ///  - kOfxImageFieldLower - the clip material is fielded, with image rows 0,2,4.... occurring first in a frame
  ///  - kOfxImageFieldUpper - the clip material is fielded, with image rows line 1,3,5.... occurring first in a frame
  const std::string &FilterClipInstance::getFieldOrder() const
  {
    static const std::string v(kOfxImageFieldNone);
    return v;
  }

  // Connected -
  //
  //  Says whether the clip is actually connected at the moment.
  bool FilterClipInstance::getConnected() const
  {
    // Connection belongs to the selected owner context, not a transient frame
    // borrow. Generator inputs remain disconnected even when named Source.
    if (frameState().namedInputs.configured()) {
      return isOutput() || frameState().namedInputs.metadata(_name) != nullptr;
    }
    return _name == kOfxImageEffectOutputClipName ||
        (_name == kOfxImageEffectSimpleSourceClipName &&
          (_effect->getContext() == kOfxImageEffectContextFilter ||
           _effect->getContext() == kOfxImageEffectContextRetimer));
  }

  // Unmapped Frame Rate -
  //
  //  The unmaped frame range over which an output clip has images.
  double FilterClipInstance::getUnmappedFrameRate() const
  {
    return frameState().info.frame_rate;
  }

  // Unmapped Frame Range -
  //
  //  The unmaped frame range over which an output clip has images.
  // this is applicable only to hosts and plugins that allow a plugin to change frame rates
  void FilterClipInstance::getUnmappedFrameRange(double &unmappedStartFrame, double &unmappedEndFrame) const
  {
    getFrameRange(unmappedStartFrame, unmappedEndFrame);
  }

  // Continuous Samples -
  //
  //  0 if the images can only be sampled at discrete times (eg: the clip is a sequence of frames),
  //  1 if the images can only be sampled continuously (eg: the clip is in fact an animating roto spline and can be rendered anywhen).
  bool FilterClipInstance::getContinuousSamples() const
  {
    return isOutput() && _effect->continuousSamples();
  }


  /// override this to return the rod on the clip canonical coords!
  OfxRectD FilterClipInstance::getRegionOfDefinition(OfxTime time) const
  {
    if (isOutput()) { return _effect->outputRegionOfDefinition(time); }
    // Nominal FrameRange is not proof of image absence. Ask the original
    // producer for geometry; only its actual empty result establishes no RoD.
    MondrianOpenFxSourceGeometry source{};
    int failure = kOfxStatFailed;
    if (!getConnected() || !frameState().sourceGeometry(_name, time, source, &failure)) {
      throw OFX::Host::Property::Exception(failure);
    }
    return sourceCanonicalRegion(source.canonical_rod);
  }

  bool FilterClipInstance::resolveCpuSource(OfxTime time, const OfxRectD* region,
                                           SourceFrameView& source, size_t& index,
                                           OfxRectI& bounds) const {
    const auto& frame = frameState();
    int failure = kOfxStatFailed;
    // Full fetches preserve the allocation/lookup boundary. Explicit tiled
    // requests resolve only geometry before asking for their clipped pixels.
    const bool tiled = region && _effect->supportsTiles() && supportsTiles();
    OfxRectI requested{};
    if (tiled) {
      MondrianOpenFxSourceGeometry geometry{};
      if (!frame.sourceGeometry(_name,time,geometry,&failure)) {
        if (failure == kOfxStatErrMemory) { throw OFX::Host::Property::Exception(failure); }
        return false;
      }
      const OfxRectI rod{geometry.x,geometry.y,geometry.x+geometry.width,geometry.y+geometry.height};
      if (!imageViewBounds(rod, geometry.pixelAspectRatio, frame.renderScale(), region,
                          true, requested, sourceCanonicalRegion(geometry.canonical_rod))) {
        return false;
      }
    }
    const int components = frame.namedInputs.configured() ? componentsFromName(getComponents())
                                                          : MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
    const int depth = depthFromName(getPixelDepth());
    if (!packedPixelBytes(components, depth) ||
        !frame.sourceFrame(_name, time, source, index, &failure, tiled ? &requested : nullptr, components, depth) ||
        !source.pixels) {
      if (failure == kOfxStatErrMemory) { throw OFX::Host::Property::Exception(failure); }
      return false;
    }
    const OfxRectI rod{source.rod.x1,source.rod.y1,source.rod.x2,source.rod.y2};
    // Full-image fetches need no capability property lookup/allocation before
    // their image owner. Keep the existing allocation-failure boundary intact.
    if (!imageViewBounds(rod, source.pixelAspectRatio, frame.renderScale(), region,
                        tiled, bounds, sourceCanonicalRegion(source.canonical_rod))) {
      return false;
    }
    if (bounds.x1 < source.x || bounds.y1 < source.y ||
        int64_t(bounds.x2) > int64_t(source.x)+source.width ||
        int64_t(bounds.y2) > int64_t(source.y)+source.height) {return false;}
    return true;
  }

  void FilterClipInstance::prefetchSource(OfxTime time, const OfxRectD* region) const {
    SourceFrameView source{};
    size_t index = 0;
    OfxRectI bounds{};
    resolveCpuSource(time, region, source, index, bounds);
  }

  /// override this to fill in the image at the given time.
  /// The bounds of the image on the image plane should be
  /// 'appropriate', typically the value returned in getRegionsOfInterest
  /// on the effect instance. Outside a render call, the optionalBounds should
  /// be 'appropriate' for the.
  /// If bounds is not null, fetch the indicated section of the canonical image plane.
  OFX::Host::ImageEffect::Image* FilterClipInstance::getImage(OfxTime time, const OfxRectD *optionalBounds)
  {
    const auto& frame = frameState();
    if (!getConnected() || !frame.imagesAvailable || (!isOutput() && !frame.hasInput(_name)) ||
        (isOutput() && (!(frame.output || (frame.deviceImages && frame.deviceImages->outputBuffer)) ||
            !frame.outputAvailable || !frame.outputRodReady || frame.outputPixelCount == 0 ||
            time != frame.info.frame)) || !std::isfinite(time)) {
      return nullptr;
    }
    if (!isOutput() && time != frame.info.frame &&
        (!_effect->temporalAccess() || !temporalAccess())) { return nullptr; }
    SourceFrameView source{};
    size_t index = 0;
    if (const auto* device = frame.deviceImages) {
      // Device image data names the whole allocation. The current Source was
      // already resolved, priced and uploaded before entering plugin code.
      if (!isOutput()) {
        if (time != frame.info.frame || _name != kOfxImageEffectSimpleSourceClipName) { return nullptr; }
        return new FrameImage(*this, device->source, device->sourceIndex,
                              {0, 0, frame.info.width, frame.info.height});
      }
      std::lock_guard<std::mutex> lock(_outputFetchMutex);
      auto* image = new FrameImage(*this, source, index, frame.outputPixelRod);
      // The device allocation was initialized before the action.
      _outputInitialization = OutputInitialization::Full;
      return image;
    }
    OfxRectI bounds = frame.outputRenderWindow;
    if (!isOutput()) {
      const OfxRectD* region = optionalBounds;
      if (!region && frame.outputAvailable) { region = frame.inputRenderRoi(_name); }
      if (!resolveCpuSource(time, region, source, index, bounds)) { return nullptr; }
    }
    if (isOutput()) {
      // A tiled Output fetch borrows a view of the same staged raster. The
      // view changes Bounds and Data; RoD, stride and lifetime stay frame-owned.
      if (optionalBounds && _effect->supportsTiles() && supportsTiles() &&
          !imageViewBounds(frame.outputPixelRod, getAspectRatio(), frame.renderScale(),
                           optionalBounds, true, bounds, frame.outputCanonicalRod)) {
        return nullptr;
      }
      std::lock_guard<std::mutex> lock(_outputFetchMutex);
      if (frame.sparseOutput) {
        if (!frame.sparseOutput->expose(bounds)) {
          throw OFX::Host::Property::Exception(kOfxStatErrMemory);
        }
        // Each exposed page is initially zero. Earlier overlapping handles
        // remain writable and their contents must survive this fetch.
        auto* image = new FrameImage(*this, source, index, bounds);
        _outputInitialization = OutputInitialization::Window;
        return image;
      }
      auto* image = new FrameImage(*this, source, index, bounds);
      initializeOutput(bounds);
      return image;
    }
    return new FrameImage(*this, source, index, bounds);
  }

} // MondrianOpenFx
