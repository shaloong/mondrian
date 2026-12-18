// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause

#include <iostream>
#include <algorithm>
#include <fstream>
#include <stdexcept>
#include <cmath>
#include <cstring>
#include <limits>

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

// Filter instance implementation
namespace MondrianOpenFx {
  namespace {
    struct InteractiveParameterScope {
      FrameState& frame;
      bool previous;
      OverlayParameterEdits* previousEdits;
      bool previousWritable;
      explicit InteractiveParameterScope(FrameState& state, OverlayParameterEdits* edits = nullptr,
                                         bool writable = false)
          : frame(state), previous(state.readOnlyInteractive),
            previousEdits(state.overlayParameterEdits),
            previousWritable(state.overlayParameterEditsWritable) {
        frame.readOnlyInteractive = true;
        frame.overlayParameterEdits = edits;
        frame.overlayParameterEditsWritable = writable;
      }
      ~InteractiveParameterScope() {
        frame.overlayParameterEditsWritable = previousWritable;
        frame.overlayParameterEdits = previousEdits;
        frame.readOnlyInteractive = previous;
      }
    };

    bool emitParameterEdits(const OverlayParameterEdits& edits, void* context,
                            MondrianOpenFxOverlayEditEmit emit,
                            MondrianOpenFxBytesEditEmit emitBytes = nullptr,
                            bool finished = true) {
      for (size_t index = 0; index < edits.count; ++index) {
        const auto& edit = edits.entries[index];
        if (!finished && edit.type == MONDRIAN_OPENFX_PARAMETER_CUSTOM) continue;
        if (edit.type == MONDRIAN_OPENFX_PARAMETER_BYTES) {
          if (!emitBytes || (!edit.binary && !edit.removesKey)) return false;
          const auto base = std::find_if(edit.replacement.begin(), edit.replacement.end(),
              [&](const auto& key) { return key.value == edit.binary; });
          const bool inlineValue = base == edit.replacement.end();
          const auto value = edit.binary && inlineValue
              ? OFX::Host::Param::BytesInstance::stagedValue(*edit.binary) : OfxBytes{};
          const auto* time = !inlineValue ? &base->time : edit.keyTime ? &*edit.keyTime : nullptr;
          const int kind = edit.replacesCurve ? MONDRIAN_OPENFX_BYTES_REPLACE :
              edit.removesKey ? MONDRIAN_OPENFX_BYTES_REMOVE_KEY : MONDRIAN_OPENFX_BYTES_SET;
          if (!emitBytes(context, edit.name->data(), edit.name->size(), time, kind,
                         value.data, value.length)) return false;
          for (const auto& key : edit.replacement) {
            const auto item = OFX::Host::Param::BytesInstance::stagedValue(*key.value);
            if (!emitBytes(context, edit.name->data(), edit.name->size(), &key.time,
                           MONDRIAN_OPENFX_BYTES_REPLACEMENT_KEY, item.data, item.length)) return false;
          }
          continue;
        }
        const bool hasText = edit.hasText();
        const void* payload = hasText ? edit.text.data() : edit.keySize ? edit.key.data() : nullptr;
        const auto bytes = hasText ? edit.text.size() : edit.keySize;
        int kind = edit.type;
        const auto* time = edit.keyTime ? &*edit.keyTime : nullptr;
#ifdef OFX_SUPPORTS_PARAMETRIC
        if (kind == MONDRIAN_OPENFX_PARAMETER_PARAMETRIC) {
          if (edit.replacesCurve) {
            std::vector<MondrianOpenFxParametricKeyView> keys;
            keys.reserve(edit.parametricReplacement.size());
            for (const auto& key : edit.parametricReplacement) keys.push_back({key.time, key.value.get()});
            const MondrianOpenFxParametricReplacementView view{edit.parametric.get(), keys.data(), keys.size()};
            if (!emit || !emit(context, edit.name->data(), edit.name->size(), MONDRIAN_OPENFX_PARAMETRIC_REPLACE,
                              edit.values.data(), &view, 0, nullptr)) return false;
            continue;
          }
          payload = edit.parametric.get();
          if (edit.removesKey) kind = MONDRIAN_OPENFX_PARAMETRIC_REMOVE_KEY;
        }
#endif
        if (!emit || !emit(context, edit.name->data(), edit.name->size(), kind,
                          edit.values.data(), payload, bytes, time)) return false;
      }
      return true;
    }
  }

  bool FilterEffectInstance::prepareContextParameters(OFX::Host::ImageEffect::Descriptor& desc,
                                                       const std::string& context) {
    const bool transition = context == kOfxImageEffectContextTransition;
    const char* pseudo = transition ? kOfxImageEffectTransitionParamName :
        context == kOfxImageEffectContextRetimer ? kOfxImageEffectRetimerParamName : nullptr;
    if (pseudo) {
      const auto found = desc.getParams().find(pseudo);
      if (found == desc.getParams().end() || !found->second ||
          found->second->getType() != kOfxParamTypeDouble) {
        return false;
      }
      // This pseudo-parameter communicates host time, not plugin UI/state.
      // Normalize the context descriptor before instance properties are copied;
      // neither a saved descriptor handle nor a live instance may retake it.
      auto& properties = found->second->getProperties();
      for (const char* label : {kOfxPropLabel, kOfxPropShortLabel, kOfxPropLongLabel}) {
        properties.setStringProperty(label, pseudo);
      }
      properties.setStringProperty(kOfxParamPropScriptName, pseudo);
      properties.setStringProperty(kOfxParamPropParent, "");
      properties.setStringProperty(kOfxParamPropHint, "");
      properties.setStringProperty(kOfxParamPropDoubleType, kOfxParamDoubleTypePlain);
      properties.setIntProperty(kOfxParamPropSecret, 1);
      properties.setIntProperty(kOfxParamPropEnabled, 1);
      properties.setIntProperty(kOfxParamPropAnimates, 1);
      properties.setIntProperty(kOfxParamPropPersistant, 0);
      properties.setIntProperty(kOfxParamPropCanUndo, 0);
      properties.setDoubleProperty(kOfxParamPropDefault, 0);
      properties.setDoubleProperty(kOfxParamPropMin, transition ? 0.0 : -std::numeric_limits<double>::max());
      properties.setDoubleProperty(kOfxParamPropMax, transition ? 1.0 : std::numeric_limits<double>::max());
      for (const auto& property : properties.getProperties()) {
        // Plugin-private opaque storage does not control presentation or time.
        if (property.first != kOfxParamPropDataPtr) { property.second->setPluginReadOnly(true); }
      }
      if (transition) {
        // Some effects reassert the standard display range during creation.
        // Accept the exact host defaults without notifying or changing them.
        properties.setDoubleProperty(kOfxParamPropDisplayMin, 0.0);
        properties.setDoubleProperty(kOfxParamPropDisplayMax, 1.0);
        properties.fetchProperty(kOfxParamPropDisplayMin)->allowPluginReassertion();
        properties.fetchProperty(kOfxParamPropDisplayMax)->allowPluginReassertion();
      }
    }
    return true;
  }

  FilterEffectInstance::FilterEffectInstance(OFX::Host::ImageEffect::ImageEffectPlugin* plugin,
                                     OFX::Host::ImageEffect::Descriptor& desc,
                                     const std::string& context, FrameState& frameState, AuxSuite& auxiliary)
                                     : AuxRegistrationGuard(auxiliary, true), OFX::Host::ImageEffect::Instance(plugin,desc,context,false), _frameState(frameState)
  {
    if (!prepareContextParameters(desc, context)) {
      throw OFX::Host::Property::Exception(kOfxStatErrValue);
    }
    bindAuxiliary(getHandle());
    if (auxiliary.bindTimeline(getHandle(), frameState.info.frame, frameState.info.first_frame, frameState.info.last_frame) != kOfxStatOK) {
      throw std::runtime_error("OpenFX auxiliary initial timeline could not be bound");
    }
    // An instance starts with its descriptor's capability. Plugin changes must
    // remain instance-local rather than changing the chained descriptor.
    const auto& cpu = desc.getProps().getStringProperty(kOfxImageEffectPropCPURenderSupported);
    getProps().createProperty({kOfxImageEffectPropCPURenderSupported,
                              OFX::Host::Property::eString, 1, false, cpu.c_str()});
    auto& params = getParamSetProps();
    // Dimension zero represents a plugin which has never set the optional flag.
    params.createProperty({kOfxPropParamSetNeedsSyncing, OFX::Host::Property::eInt, 0, false, "0"});
    params.fetchIntProperty(kOfxPropParamSetNeedsSyncing)->setMaximumDimension(1);
  }

  bool FilterEffectInstance::privateDataNeedsSync() {
    const auto* dirty = getParamSetProps().fetchIntProperty(kOfxPropParamSetNeedsSyncing);
    return dirty->getDimension() == 0 || dirty->getValue() != 0;
  }

  void FilterEffectInstance::markPrivateDataSynced(OFX::Host::ImageEffect::Instance& instance) {
    auto* dirty = instance.getParamSetProps().fetchIntProperty(kOfxPropParamSetNeedsSyncing);
    if (dirty && dirty->getDimension() != 0) dirty->setValue(0);
  }

  bool FilterEffectInstance::canSyncPrivateData(PrivateParameterSync mode, bool captureBytes) {
    const auto& parameters = getParams();
    return privateDataNeedsSync() &&
        std::any_of(parameters.begin(), parameters.end(), [mode, captureBytes](const auto& parameter) {
          const auto* value = parameter.second;
          const auto& type = value->getType();
          const bool animatedCustom = type == kOfxParamTypeCustom &&
              dynamic_cast<const AnimatedCustomParameter*>(value);
          const bool supported = (type == kOfxParamTypeCustom && !animatedCustom) ||
              (mode == PrivateParameterSync::Persistent &&
               ((captureBytes && (type == kOfxParamTypeBytes || animatedCustom)) ||
                numericParameterLayout(type).kind != 0 || type == kOfxParamTypeBoolean ||
#ifdef OFX_SUPPORTS_PARAMETRIC
                type == kOfxParamTypeParametric ||
#endif
                type == kOfxParamTypeChoice || type == kOfxParamTypeStrChoice || supportsStringWriteback(*value)));
          return supported && value->getIsPersistant();
        });
  }

  OfxStatus FilterEffectInstance::syncPrivateData(OverlayParameterEdits& edits, PrivateParameterSync mode) {
    InteractiveParameterScope scope(_frameState, &edits);
    edits.privateSync = mode;
    const auto oldCount = edits.count;
    const auto synced = mainEntry(kOfxActionSyncPrivateData, getHandle(), nullptr, nullptr);
    edits.privateSync = PrivateParameterSync::None;
    if (edits.syncError != kOfxStatOK ||
        (synced != kOfxStatOK && (synced != kOfxStatReplyDefault || oldCount != edits.count)) ||
        auxiliary().fatal() || auxiliary().blocked(getHandle())) {
      return MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED;
    }
    // Changed values wait for exact replay in the next canonical Render.
    if (!edits.retainPrivateChanges(mode)) markPrivateDataSynced(*this);
    return kOfxStatOK;
  }

  OfxStatus FilterEffectInstance::pressButton(std::string_view name, OverlayParameterEdits& edits) {
    auto* parameter = getParam(std::string(name));
    if (!parameter || parameter->getType() != kOfxParamTypePushButton) return kOfxStatErrValue;
    if (!parameter->getEnabled() || parameter->getSecret()) return kOfxStatErrUnsupported;
    auto remaining = getParams().size();
    for (auto* parent = parameter->getParentInstance(); parent; parent = parent->getParentInstance()) {
      if (remaining-- == 0 || !parent->getEnabled() || parent->getSecret()) {
        return kOfxStatErrUnsupported;
      }
    }

    // The pulse has no author's stored value. Its parameter side effects
    // belong to the same provisional edit batch as explicit private sync.
    InteractiveParameterScope scope(_frameState, &edits);
    edits.privateSync = PrivateParameterSync::Persistent;
    const auto accepted = [](OfxStatus status) {
      return status == kOfxStatOK || status == kOfxStatReplyDefault;
    };
    const auto* reason = kOfxChangeUserEdited;
    if (!accepted(beginInstanceChangedAction(reason))) {
      return MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED;
    }
    edits.captureKeyframes = true;
    const auto changed = paramInstanceChangedAction(
        parameter->getName(), reason, _frameState.info.frame, _frameState.renderScale());
    edits.captureKeyframes = false;
    const auto ended = endInstanceChangedAction(reason);
    edits.privateSync = PrivateParameterSync::None;
    if (!accepted(changed) || !accepted(ended) || edits.syncError != kOfxStatOK ||
        auxiliary().fatal() || auxiliary().blocked(getHandle())) {
      return MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED;
    }
    return kOfxStatOK;
  }

  OfxStatus FilterEffectInstance::capturePrivateState(void* context,
      MondrianOpenFxOverlayEditEmit emit, MondrianOpenFxBytesEditEmit emitBytes,
      std::string_view button) noexcept {
    // An explicit command may only borrow an idle native owner.
    if (_viewerGesture || _overlayEdits || !emit) return kOfxStatErrUnsupported;
    try {
      constexpr auto mode = PrivateParameterSync::Persistent;
      if (button.empty() && !canSyncPrivateData(mode, emitBytes != nullptr)) return kOfxStatReplyDefault;
      auto edits = std::make_unique<OverlayParameterEdits>();
      edits->captureBytes = emitBytes != nullptr;
#ifdef OFX_SUPPORTS_PARAMETRIC
      edits->captureParametric = true;
#endif
      if (!button.empty()) {
        const auto pressed = pressButton(button, *edits);
        if (pressed != kOfxStatOK) return pressed;
      }
      if (button.empty() || canSyncPrivateData(mode, edits->captureBytes)) {
        if (syncPrivateData(*edits, mode) != kOfxStatOK) {
          return MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED;
        }
      } else {
        edits->retainPrivateChanges(mode);
      }
      return emitParameterEdits(*edits, context, emit, emitBytes)
          ? kOfxStatOK : MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED;
    } catch (...) {
      return MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED;
    }
  }

  FilterEffectInstance::~FilterEffectInstance() {
#ifdef OFX_SUPPORTS_PARAMETRIC
    {
      InteractiveParameterScope readOnly(_frameState);
      for (const auto& named : getParams()) {
        if (auto* parameter = dynamic_cast<ParametricParameter*>(named.second)) {
          parameter->closeBackground();
        }
      }
    }
#endif
    closeViewerOverlay();
    closeInterface();
  }

#ifdef OFX_SUPPORTS_PARAMETRIC
  OfxStatus FilterEffectInstance::drawParametricBackground(std::string_view name,
      const ParametricBackgroundView& view, std::uint8_t* rgba, std::size_t bytes,
      bool& redraw) noexcept {
    redraw = false;
    // An unconfirmed Viewer writeback and the Inspector background cannot
    // both borrow the same effect. Draw reads the configuration of its frame.
    if (_viewerGesture || _overlayEdits) return kOfxStatReplyDefault;
    try {
      auto* parameter = dynamic_cast<ParametricParameter*>(getParam(std::string(name)));
      if (!parameter || parameter->getSecret()) return kOfxStatReplyDefault;
      InteractiveParameterScope readOnly(_frameState);
      return parameter->drawBackground(view, rgba, bytes, redraw);
    } catch (const OFX::Host::Property::Exception& error) {
      return error.getStatus();
    } catch (const std::bad_alloc&) {
      return kOfxStatErrMemory;
    } catch (...) {
      return kOfxStatFailed;
    }
  }
#endif

  OfxStatus FilterEffectInstance::drawViewerOverlay(const OverlayView& view,
      const OverlayDrawSink* sink, bool& redraw) noexcept {
    redraw = false;
    if ((sink && !sink->emit) || !validOverlayView(view) || view.time != _frameState.info.frame ||
        view.renderScale.x != _frameState.info.render_scale[0] ||
        view.renderScale.y != _frameState.info.render_scale[1]) {
      return kOfxStatErrValue;
    }
    InteractiveParameterScope drawState(_frameState, _overlayEdits.get());
    try {
      if (!_viewerOverlay) {
        auto* host = dynamic_cast<Host*>(OFX::Host::ImageEffect::gImageEffectHost);
        const auto content = sink
            ? MONDRIAN_OPENFX_OVERLAY_COMMANDS : MONDRIAN_OPENFX_OVERLAY_LEGACY_RASTER;
        auto* description = host && &host->auxiliary() == &auxiliary()
            ? host->viewerOverlayDescription(getDescriptor(), content) : nullptr;
        if (!description) return kOfxStatErrUnsupported;
        // Viewer overlays are composed into the common UI colour surface.
        const auto described = description->describe(8, true);
        if (described != kOfxStatOK && described != kOfxStatReplyDefault) return described;
        _viewerOverlay = std::make_unique<ViewerOverlay>(*description, getHandle(), view);
      }
      const auto status = _viewerOverlay->draw(view, sink);
      redraw = _viewerOverlay->takeRedraw();
      return status;
    } catch (const std::bad_alloc&) {
      return kOfxStatErrMemory;
    } catch (...) {
      return kOfxStatFailed;
    }
  }

  void FilterEffectInstance::retireViewerGesture() noexcept {
    _overlayEdits.reset();
    _viewerGesture = 0;
    _viewerEditLabel.clear();
    _viewerEditGroupOpen = false;
    _viewerKeyGesture = false;
  }

  void FilterEffectInstance::prepareViewerParameterFrame(const MondrianOpenFxFrameInfo& info) noexcept {
    // Only a matching live gesture can resume after replacing Preview at
    // the same time and scale. Project already owns emitted transient edits.
    if (!_viewerGesture || _viewerGestureTime != info.frame ||
        _viewerGestureScale.x != info.render_scale[0] || _viewerGestureScale.y != info.render_scale[1]) {
      retireViewerGesture();
    } else if (_overlayEdits) {
      // A static Custom draft is visible to Draw and offered only on PenUp.
      _overlayEdits->retainDeferredViewerEdits();
      if (!_overlayEdits->count) _overlayEdits.reset();
    }
  }

  OfxStatus FilterEffectInstance::inputViewerOverlay(const OverlayView& view,
      const MondrianOpenFxOverlayInput& input, void* editContext,
      MondrianOpenFxOverlayEditEmit emitEdit, MondrianOpenFxBytesEditEmit emitBytes,
      MondrianOpenFxOverlayLabelEmit emitLabel, bool captureKeyframes, bool& redraw,
      int& keyEditGroup) noexcept {
    redraw = false;
    keyEditGroup = MONDRIAN_OPENFX_KEY_EDIT_NONE;
    if (!_viewerOverlay || _viewerOverlay->getState() != OFX::Host::Interact::eCreated)
      return kOfxStatReplyDefault;
    if (!validOverlayView(view)) return kOfxStatErrValue;
    if (input.kind >= MONDRIAN_OPENFX_OVERLAY_KEY_DOWN &&
        input.kind <= MONDRIAN_OPENFX_OVERLAY_KEY_UP) {
      // The pointer owns its draft until release. A key cannot retire it or
      // publish writes with the pointer's authoring authority.
      if (_viewerGesture && !_viewerKeyGesture) {
        if (input.authoring || input.gesture) return kOfxStatReplyDefault;
        try {
          InteractiveParameterScope scope(_frameState, _overlayEdits.get());
          const auto status = _viewerOverlay->input(view, input);
          redraw = _viewerOverlay->takeRedraw();
          return status;
        } catch (const std::bad_alloc&) {
          return kOfxStatErrMemory;
        } catch (...) {
          return kOfxStatFailed;
        }
      }
      if (_overlayEdits) return kOfxStatReplyDefault;
      const bool continuing = _viewerKeyGesture;
      const bool writable = input.authoring && input.gesture && emitEdit;
      struct FinishKey {
        FilterEffectInstance& owner;
        bool keepGroup = false;
        ~FinishKey() {
          if (keepGroup) owner._overlayEdits.reset();
          else owner.retireViewerGesture();
        }
      } finish{*this};
      if (continuing && (!writable || input.gesture != _viewerGesture))
        return kOfxStatErrValue;
      try {
        if (writable) {
          _overlayEdits = std::make_unique<OverlayParameterEdits>();
          _overlayEdits->captureBytes = emitBytes != nullptr;
          _overlayEdits->captureKeyframes = _overlayEdits->captureBytes && captureKeyframes;
#ifdef OFX_SUPPORTS_PARAMETRIC
          _overlayEdits->captureParametric = true;
#endif
        }
        const auto status = [&] {
          InteractiveParameterScope scope(_frameState, _overlayEdits.get(), true);
          return _viewerOverlay->input(view, input);
        }();
        redraw = _viewerOverlay->takeRedraw();
        if (_overlayEdits && _overlayEdits->syncError != kOfxStatOK) return _overlayEdits->syncError;
        if (status != kOfxStatOK) {
          if (status == kOfxStatReplyDefault && continuing) {
            if (!_viewerEditGroupOpen) return kOfxStatErrValue;
            finish.keepGroup = true;
          }
          return status;
        }
        if (_overlayEdits && _overlayEdits->count) {
          if (!_viewerEditLabel.empty() &&
              (!emitLabel || !emitLabel(editContext, _viewerEditLabel.data(), _viewerEditLabel.size())))
            return kOfxStatErrValue;
          if (!emitParameterEdits(*_overlayEdits, editContext, emitEdit, emitBytes))
            return kOfxStatErrValue;
          redraw = true;
        }
        if (_viewerEditGroupOpen) {
          keyEditGroup = continuing ? MONDRIAN_OPENFX_KEY_EDIT_CONTINUE : MONDRIAN_OPENFX_KEY_EDIT_BEGIN;
          _viewerKeyGesture = true;
          _viewerGesture = input.gesture;
          _viewerGestureTime = view.time;
          _viewerGestureScale = view.renderScale;
          finish.keepGroup = true;
        } else if (continuing) {
          keyEditGroup = MONDRIAN_OPENFX_KEY_EDIT_END;
        }
        return status;
      } catch (const std::bad_alloc&) {
        return kOfxStatErrMemory;
      } catch (...) {
        return kOfxStatFailed;
      }
    }
    const bool down = input.kind == MONDRIAN_OPENFX_OVERLAY_PEN_DOWN;
    const bool motion = input.kind == MONDRIAN_OPENFX_OVERLAY_PEN_MOTION;
    const bool up = input.kind == MONDRIAN_OPENFX_OVERLAY_PEN_UP;
    const bool live = input.gesture != 0;
    if ((motion || up) && (_viewerKeyGesture || input.gesture != _viewerGesture))
      return kOfxStatErrUnsupported;
    const bool hadDraft = _overlayEdits && _overlayEdits->count != 0;
    bool attemptedPrivateSync = false;
    try {
      if (!motion && !up) retireViewerGesture();
      if (emitEdit && ((down && (input.authoring || live)) || (live && (motion || up)))) {
        if (!_overlayEdits) _overlayEdits = std::make_unique<OverlayParameterEdits>();
      }
      if (_overlayEdits) {
        _overlayEdits->changed = false;
        _overlayEdits->captureBytes = live && emitBytes;
        _overlayEdits->captureKeyframes = _overlayEdits->captureBytes && captureKeyframes;
#ifdef OFX_SUPPORTS_PARAMETRIC
        _overlayEdits->captureParametric = live;
#endif
      }
      const auto status = [&] {
        InteractiveParameterScope scope(_frameState, _overlayEdits.get(), true);
        return _viewerOverlay->input(view, input);
      }();
      redraw = _viewerOverlay->takeRedraw();
      if (_overlayEdits && _overlayEdits->syncError != kOfxStatOK) {
        const auto error = _overlayEdits->syncError;
        retireViewerGesture();
        redraw |= hadDraft;
        return error;
      }
      const bool accepted = status == kOfxStatOK ||
          (!down && status == kOfxStatReplyDefault);
      if (down && live && accepted) {
        _viewerGesture = input.gesture;
        _viewerGestureTime = view.time;
        _viewerGestureScale = view.renderScale;
      }
      if (up && _viewerEditGroupOpen) {
        retireViewerGesture();
        redraw |= hadDraft;
        return kOfxStatErrValue;
      }
      constexpr auto pointerSync = PrivateParameterSync::CustomOnly;
      if (accepted && up && live && _overlayEdits && canSyncPrivateData(pointerSync)) {
        attemptedPrivateSync = true;
        if (syncPrivateData(*_overlayEdits, pointerSync) != kOfxStatOK) {
          retireViewerGesture();
          redraw = true;
          return MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED;
        }
      }
      const bool publishEdits = accepted && _overlayEdits && _overlayEdits->count != 0 &&
          (up || (live && _overlayEdits->changed &&
                  std::any_of(_overlayEdits->entries.begin(),
                      _overlayEdits->entries.begin() + _overlayEdits->count, [](const auto& edit) {
                        return edit.type != MONDRIAN_OPENFX_PARAMETER_CUSTOM;
                      })));
      if (publishEdits) {
        if (!_viewerEditLabel.empty() &&
            (!emitLabel || !emitLabel(editContext, _viewerEditLabel.data(), _viewerEditLabel.size()))) {
          retireViewerGesture();
          redraw |= hadDraft;
          return attemptedPrivateSync ? MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED : kOfxStatErrValue;
        }
        if (!emitParameterEdits(*_overlayEdits, editContext, emitEdit, emitBytes, up)) {
          retireViewerGesture();
          redraw |= hadDraft;
          return attemptedPrivateSync ? MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED : kOfxStatErrValue;
        }
      }
      // The reversible project gesture owns proposals between Pen actions.
      // Only scalar overlay drafts remain on the instance for Draw.
      if (live && _overlayEdits) _overlayEdits->releaseTransferredEdits();
      if (up || ((down || motion) && !accepted)) retireViewerGesture();
      redraw |= (_overlayEdits && _overlayEdits->changed) ||
          (hadDraft && (!_overlayEdits || down));
      return status;
    } catch (const std::bad_alloc&) {
      retireViewerGesture();
      redraw = hadDraft;
      return attemptedPrivateSync ? MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED : kOfxStatErrMemory;
    } catch (...) {
      retireViewerGesture();
      redraw = hadDraft;
      return attemptedPrivateSync ? MONDRIAN_OPENFX_OVERLAY_PRIVATE_SYNC_FAILED : kOfxStatFailed;
    }
  }

  OfxStatus FilterEffectInstance::closeViewerOverlay() noexcept {
    retireViewerGesture();
    if (!_viewerOverlay) return kOfxStatReplyDefault;
    InteractiveParameterScope readOnly(_frameState);
    // Close sends the focus loss before destroying the same interact.
    // Failure here must not bypass the instance's destruction.
    try { _viewerOverlay->loseFocus(); } catch (...) {}
    const auto status = _viewerOverlay->destroyInstanceAction();
    _viewerOverlay.reset();
    return status;
  }

  bool FilterEffectInstance::hostControlsParameter(const std::string& name) const {
    return (getContext() == kOfxImageEffectContextRetimer && name == kOfxImageEffectRetimerParamName) ||
        (getContext() == kOfxImageEffectContextTransition && name == kOfxImageEffectTransitionParamName);
  }

  bool FilterEffectInstance::permitsParameterWrite(const std::string& name) const {
    return _frameState.permitsParameterWrite(name) &&
        (_frameState.applyingParameters || !hostControlsParameter(name));
  }

  void FilterEffectInstance::setDefaultClipPreferences() {
    OFX::Host::ImageEffect::Instance::setDefaultClipPreferences();
    // HostSupport chooses the default from connected clips and the Output
    // declaration. Packed backing also determines its alpha representation.
    if (const auto* output = getClip(kOfxImageEffectOutputClipName)) {
      const auto& components = output->getComponents();
      if (components == kOfxImageComponentRGB) { _outputPreMultiplication = kOfxImageOpaque; }
      if (components == kOfxImageComponentAlpha) { _outputPreMultiplication = kOfxImageUnPreMultiplied; }
    }
    if (getContext() != kOfxImageEffectContextGeneral) { return; }
    for (const auto& entry : _clips) {
      if (!entry.second->isOutput() && entry.second->getConnected()) {
        entry.second->setComponents(componentName(_frameState.inputComponents(entry.first)));
      }
    }
  }

  void FilterEffectInstance::setCustomOutArgs(const std::string& action, OFX::Host::Property::Set& outArgs) {
    OFX::Host::ImageEffect::Instance::setCustomOutArgs(action, outArgs);
    if (action != kOfxImageEffectActionGetClipPreferences) { return; }
    // The single-PAR host supplies the actual connected grid, including a
    // Generator's output grid, rather than substituting project geometry.
    for (const auto& entry : _clips) {
      const auto* clip = entry.second;
      if (!clip->getConnected()) { continue; }
      outArgs.setDoubleProperty("OfxImageClipPropPAR_" + entry.first, clip->getAspectRatio());
    }
  }

  OfxRangeD FilterEffectInstance::defaultTimeDomain() const {
    const double infinity = std::numeric_limits<double>::infinity();
    OfxRangeD range{-infinity, infinity};
    bool required = false;
    for (const auto& entry : _clips) {
      const auto* clip = entry.second;
      if (clip->isOutput() || clip->isOptional()) { continue; }
      double first, last;
      clip->getFrameRange(first, last);
      range.min = required ? std::min(range.min, first) : first;
      range.max = required ? std::max(range.max, last) : last;
      required = true;
    }
    return range;
  }

  OfxRangeD FilterEffectInstance::outputTimeDomain() const {
    // Creation/change callbacks can read the current default before the General
    // query finishes. Never recursively dispatch an action from a clip getter.
    return _frameState.outputTimeDomainReady ? _frameState.outputTimeDomain : defaultTimeDomain();
  }

  OfxStatus FilterEffectInstance::getTimeDomainAction(OfxRangeD& range) {
    if (getContext() != kOfxImageEffectContextGeneral) { return kOfxStatErrUnsupported; }
    const OFX::Host::Property::PropSpec spec[] = {
      {kOfxImageEffectPropFrameRange, OFX::Host::Property::eDouble, 2, false, "0"},
      OFX::Host::Property::propSpecEnd
    };
    OFX::Host::Property::Set outArgs(spec);
    // A handled action must set both endpoints; untouched zero defaults are not
    // evidence of a valid single-frame domain. ReplyDefault ignores all writes.
    outArgs.setDoubleProperty(kOfxImageEffectPropFrameRange, std::numeric_limits<double>::quiet_NaN(), 0);
    outArgs.setDoubleProperty(kOfxImageEffectPropFrameRange, std::numeric_limits<double>::quiet_NaN(), 1);
    const auto status = mainEntry(kOfxImageEffectActionGetTimeDomain, getHandle(), nullptr, &outArgs);
    if (status == kOfxStatReplyDefault) { range = defaultTimeDomain(); return status; }
    if (status != kOfxStatOK) { return status; }
    if (outArgs.getDimension(kOfxImageEffectPropFrameRange) != 2) { return kOfxStatErrValue; }
    const double first = outArgs.getDoubleProperty(kOfxImageEffectPropFrameRange, 0);
    const double last = outArgs.getDoubleProperty(kOfxImageEffectPropFrameRange, 1);
    // Infinite support is valid. NaN, reversed ranges and a domain containing
    // only one signed infinity cannot describe a frame that the host can ask for.
    if (!admitsNominalFrameRange(first, last)) {
      return kOfxStatErrValue;
    }
    range = {first, last};
    return kOfxStatOK;
  }

  OfxRectD FilterEffectInstance::outputRegionOfDefinition(OfxTime time) {
    if (!std::isfinite(time) || time != _frameState.info.frame) {
      throw OFX::Host::Property::Exception(kOfxStatErrUnsupported);
    }
    if (_frameState.outputRodReady) { return _frameState.outputCanonicalRod; }
    // Never block a plugin callback thread waiting on another plugin action.
    // Recursive Output queries from the RoD action cannot define their own RoD.
    if (_frameState.queryingOutputRod.exchange(true)) {
      throw OFX::Host::Property::Exception(kOfxStatErrUnsupported);
    }
    struct QueryScope {
      std::atomic<bool>& flag;
      ~QueryScope() { flag.store(false); }
    } scope{_frameState.queryingOutputRod};
    OfxRectD rod{};
    const auto status = getRegionOfDefinitionAction(time, _frameState.renderScale(), rod);
    if (status != kOfxStatOK && status != kOfxStatReplyDefault) {
      throw OFX::Host::Property::Exception(status);
    }
    OfxRectI pixels{}; size_t count = 0;
    if (!pixelRegionOfDefinition(rod, _frameState.info.pixel_aspect_ratio, _frameState.renderScale(), pixels, count)) {
      throw OFX::Host::Property::Exception(kOfxStatErrUnsupported);
    }
    return rod;
  }

  OfxStatus FilterEffectInstance::mainEntry(const char* action, const void* handle,
                                           OFX::Host::Property::Set* inArgs,
                                           OFX::Host::Property::Set* outArgs) {
    const bool rendering = std::strcmp(action, kOfxImageEffectActionRender) == 0;
    const bool changing = std::strcmp(action, kOfxActionInstanceChanged) == 0 ||
        std::strcmp(action, kOfxActionEndInstanceChanged) == 0;
    const bool userEdited = changing && inArgs &&
        inArgs->getStringProperty(kOfxPropChangeReason) == kOfxChangeUserEdited;
    // The serialized invocation lends storage; each dispatched action can only
    // narrow that loan. In particular a recursive RoD/preferences action must
    // not inherit its enclosing UserEdited action's image access.
    ImageAccess images(_frameState,
        _frameState.imagesAvailable.load() && (rendering || userEdited),
        _frameState.outputAvailable.load() && rendering);
    const OfxStatus status = OFX::Host::ImageEffect::Instance::mainEntry(action, handle, inArgs, outArgs);
    // ReplyDefault's residual outArgs do not request preference changes.
    if (status != kOfxStatOK || !outArgs || std::strcmp(action, kOfxImageEffectActionGetClipPreferences) != 0) {
      return status;
    }
    // SetableFrameRate is false: frame-based output keeps the current
    // invocation's rate rather than accepting a preference-only remapping.
    if (outArgs->getDimension(kOfxImageEffectPropFrameRate) != 1) { return kOfxStatFailed; }
    const double outputRate = outArgs->getDoubleProperty(kOfxImageEffectPropFrameRate);
    if (!std::isfinite(outputRate) || outputRate <= 0.0 || outputRate != getFrameRate()) {
      return kOfxStatFailed;
    }
    // SetableFielding is false: the actual clip, image and Render raster are
    // progressive. Refuse a handled request that cannot preserve that contract.
    if (outArgs->getDimension(kOfxImageClipPropFieldOrder) != 1 ||
        outArgs->getStringProperty(kOfxImageClipPropFieldOrder) != kOfxImageFieldNone) {
      return kOfxStatFailed;
    }
    // This host cannot remap a connected clip's sampling. Reject before the
    // SDK consumes the preferences and before the native Render action.
    for (const auto& entry : _clips) {
      const auto* clip = entry.second;
      if (!clip->getConnected()) { continue; }
      const std::string property = "OfxImageClipPropPAR_" + entry.first;
      if (outArgs->getDimension(property) != 1) { return kOfxStatFailed; }
      const double par = outArgs->getDoubleProperty(property);
      if (!std::isfinite(par) || par <= 0.0 || par != clip->getAspectRatio()) {
        return kOfxStatFailed;
      }
    }
    const bool fixedContext = getContext() == kOfxImageEffectContextRetimer ||
        getContext() == kOfxImageEffectContextTransition;
    if (fixedContext || getContext() == kOfxImageEffectContextGeneral) {
      for (const auto& entry : _clips) {
        const auto* clip = entry.second;
        if (clip->isOutput() || (!fixedContext && !clip->getConnected())) { continue; }
        const std::string components = "OfxImageClipPropComponents_" + entry.first;
        const std::string depth = "OfxImageClipPropDepth_" + entry.first;
        if (outArgs->getDimension(components) != 1 || outArgs->getDimension(depth) != 1) { return kOfxStatFailed; }
        const auto& mapped = outArgs->getStringProperty(components);
        if ((fixedContext && mapped != clip->getComponents()) ||
            (clip->getConnected() && (!clip->isSupportedComponent(mapped) ||
             !_frameState.admitsInputLayout(entry.first, componentsFromName(mapped),
                 depthFromName(outArgs->getStringProperty(depth)))))) {
          return kOfxStatFailed;
        }
      }
    }
    const auto* output = getClip(kOfxImageEffectOutputClipName);
    constexpr const char* componentProperty = "OfxImageClipPropComponents_Output";
    constexpr const char* depthProperty = "OfxImageClipPropDepth_Output";
    if (!output || outArgs->getDimension(componentProperty) != 1 ||
        outArgs->getDimension(depthProperty) != 1 ||
        !depthFromName(outArgs->getStringProperty(depthProperty))) { return kOfxStatFailed; }
    const auto& components = outArgs->getStringProperty(componentProperty);
    if (!componentsFromName(components) || !output->isSupportedComponent(components) ||
        (getContext() != kOfxImageEffectContextGeneral && components != output->getComponents())) {
      return kOfxStatFailed;
    }
    if (fixedContext) {
      if (outArgs->getDimension(kOfxImageEffectPropPreMultiplication) != 1 ||
          outArgs->getStringProperty(kOfxImageEffectPropPreMultiplication) != getOutputPreMultiplication() ||
          outArgs->getDimension(kOfxImageClipPropContinuousSamples) != 1 ||
          outArgs->getIntProperty(kOfxImageClipPropContinuousSamples) !=
              (getContext() == kOfxImageEffectContextRetimer ? 1 : 0)) { return kOfxStatFailed; }
    }
    if (components == kOfxImageComponentRGB) {
      outArgs->setStringProperty(kOfxImageEffectPropPreMultiplication, kOfxImageOpaque);
    } else if (components == kOfxImageComponentAlpha) {
      outArgs->setStringProperty(kOfxImageEffectPropPreMultiplication, kOfxImageUnPreMultiplied);
    }
    return status;
  }

  OfxStatus FilterEffectInstance::setInterfaceOpen(bool open) {
    if (!open) { return closeInterface(); }
    if (_interfaceOpen) { return kOfxStatOK; }
    // The caller has already bound the current parent-controlled invocation.
    // This does not grant local-only author mutation: C2 must own that bridge.
    if (!auxiliary().hasInteractiveControl()) { return kOfxStatFailed; }
    _frameState.readOnlyInteractive = true;
    OFX::Host::ImageEffect::Instance::_interactive = true;
    getProps().setIntProperty(kOfxPropIsInteractive, 1);
    if (auxiliary().bindInteractive(getHandle(), true) != kOfxStatOK) {
      OFX::Host::ImageEffect::Instance::_interactive = false;
      _frameState.readOnlyInteractive = false;
      getProps().setIntProperty(kOfxPropIsInteractive, 0);
      return kOfxStatFailed;
    }
    // The host generic editor is genuinely open before Begin. This records
    // the host lifecycle, not success of the plugin-private UI setup. The
    // published Begin postcondition and End precondition depend on Begin
    // being called, not on an OK reply; Failed keeps this host editor open.
    _interfaceOpen = true;
    const OfxStatus status = beginInstanceEditAction();
    return status;
  }

  OfxStatus FilterEffectInstance::closeInterface() noexcept {
    if (!_interfaceOpen) { return kOfxStatOK; }
    _interfaceOpen = false;
    try {
      // The last real GUI has closed before End enters plugin code. Questions
      // during End may fail honestly; they cannot keep a closed view alive.
      OFX::Host::ImageEffect::Instance::_interactive = false;
      getProps().setIntProperty(kOfxPropIsInteractive, 0);
      if (auxiliary().bindInteractive(getHandle(), false) != kOfxStatOK) {
        std::terminate();
      }
      const OfxStatus status = endInstanceEditAction();
      _frameState.readOnlyInteractive = false;
      return status;
    } catch (...) {
      // No C++ exception can escape a destruction callback, leaving lifetime
      // bookkeeping live after this supervised native owner has gone away.
      std::terminate();
    }
  }

  // class member function implementation

  // get a new clip instance
  OFX::Host::ImageEffect::ClipInstance* FilterEffectInstance::newClipInstance(OFX::Host::ImageEffect::Instance* plugin,
                                                                          OFX::Host::ImageEffect::ClipDescriptor* descriptor,
                                                                          int index)
  {
    return new FilterClipInstance(this,descriptor);
  }


  /// get default output fielding. This is passed into the clip prefs action
  /// and  might be mapped (if the host allows such a thing)
  const std::string &FilterEffectInstance::getDefaultOutputFielding() const
  {
    static const std::string v(kOfxImageFieldNone);
    return v;
  }

  // vmessage
  OfxStatus FilterEffectInstance::vmessage(const char* type,
                                       const char* id,
                                       const char* format,
                                       va_list args)
  {
    return auxiliary().message(getHandle(), type, id, format, args);
  }

  OfxStatus FilterEffectInstance::setPersistentMessage(const char* type,
                                                   const char* id,
                                                   const char* format,
                                                   va_list args)
  {
    return auxiliary().persistent(getHandle(), type, id, format, args);
  }

  OfxStatus FilterEffectInstance::clearPersistentMessage()
  {
    return auxiliary().clear(getHandle());
  }

  void FilterEffectInstance::getProjectSize(double& xSize, double& ySize) const
  {
    xSize = static_cast<double>(_frameState.info.project_width) * _frameState.info.project_pixel_aspect_ratio;
    ySize = _frameState.info.project_height;
  }

  // get the project offset in CANONICAL pixels, we are at 0,0
  void FilterEffectInstance::getProjectOffset(double& xOffset, double& yOffset) const
  {
    xOffset = 0;
    yOffset = 0;
  }

  void FilterEffectInstance::getProjectExtent(double& xSize, double& ySize) const
  {
    xSize = static_cast<double>(_frameState.info.project_width) * _frameState.info.project_pixel_aspect_ratio;
    ySize = _frameState.info.project_height;
  }

  double FilterEffectInstance::getProjectPixelAspectRatio() const
  {
    return _frameState.info.project_pixel_aspect_ratio;
  }

  // we are only 25 frames
  double FilterEffectInstance::getEffectDuration() const
  {
    return _frameState.info.last_frame - _frameState.info.first_frame;
  }

  double FilterEffectInstance::getFrameRate() const
  {
    return _frameState.info.frame_rate;
  }

  /// This is called whenever a param is changed by the plugin so that
  /// the recursive instanceChangedAction will be fed the correct frame
  double FilterEffectInstance::getFrameRecursive() const
  {
    return _frameState.info.frame;
  }

  /// This is called whenever a param is changed by the plugin so that
  /// the recursive instanceChangedAction will be fed the correct
  /// renderScale
  void FilterEffectInstance::getRenderScaleRecursive(double &x, double &y) const
  {
    x = _frameState.info.render_scale[0];
    y = _frameState.info.render_scale[1];
  }

  // make a parameter instance
  OFX::Host::Param::Instance* FilterEffectInstance::newParam(const std::string& name, OFX::Host::Param::Descriptor& descriptor)
  {
#ifdef OFX_SUPPORTS_PARAMETRIC
    if(auto* parametric = dynamic_cast<ParametricDescriptor*>(&descriptor))
      return new ParametricParameter(*parametric, this, _frameState);
#endif
    if(descriptor.getType()==kOfxParamTypeInteger)
      return new IntegerParameter(this,name,descriptor);
    else if(descriptor.getType()==kOfxParamTypeDouble)
      return new DoubleParameter(this,name,descriptor);
    else if(descriptor.getType()==kOfxParamTypeBoolean)
      return new BooleanParameter(this,name,descriptor);
    else if(descriptor.getType()==kOfxParamTypeChoice)
      return new ChoiceParameter(this,name,descriptor);
    else if(descriptor.getType()==kOfxParamTypeStrChoice)
      return new StrChoiceParameter(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeCustom && descriptor.getCanAnimate())
      return new AnimatedCustomParameter(*this, descriptor, getDescriptor().bytesStorageBudget());
    else if(descriptor.getType()==kOfxParamTypeString || descriptor.getType()==kOfxParamTypeCustom)
      return new StringParameter(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeBytes)
      return new BytesParameter(*this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeRGBA)
      return new NumericTupleParameter<OFX::Host::Param::RGBAInstance, double, 4>(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeRGB)
      return new NumericTupleParameter<OFX::Host::Param::RGBInstance, double, 3>(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeDouble2D)
      return new NumericTupleParameter<OFX::Host::Param::Double2DInstance, double, 2>(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeInteger2D)
      return new NumericTupleParameter<OFX::Host::Param::Integer2DInstance, int, 2>(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeDouble3D)
      return new NumericTupleParameter<OFX::Host::Param::Double3DInstance, double, 3>(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypeInteger3D)
      return new NumericTupleParameter<OFX::Host::Param::Integer3DInstance, int, 3>(this,descriptor);
    else if(descriptor.getType()==kOfxParamTypePushButton)
      return new PushbuttonParameter(this,name,descriptor);
    else if(descriptor.getType()==kOfxParamTypeGroup)
      return new GroupParameter(*this, descriptor);
    else if(descriptor.getType()==kOfxParamTypePage)
      return new OFX::Host::Param::PageInstance(descriptor,this);
    else
      return 0;
  }

  OfxStatus FilterEffectInstance::editBegin(const std::string& name)
  {
    if (!_frameState.writableOverlayEdits()) return kOfxStatErrMissingHostFeature;
    if (_viewerEditGroupOpen || _viewerKeyGesture) return kOfxStatErrExists;
    // Sequential edits within the same interaction share its history
    // transaction and the first nonempty label.
    if (_viewerEditLabel.empty()) _viewerEditLabel = name;
    _viewerEditGroupOpen = true;
    return kOfxStatOK;
  }

  OfxStatus FilterEffectInstance::editEnd() {
    if (!_frameState.writableOverlayEdits()) return kOfxStatErrMissingHostFeature;
    if (!_viewerEditGroupOpen) return kOfxStatErrValue;
    _viewerEditGroupOpen = false;
    return kOfxStatOK;
  }

  /// Start doing progress.
  void  FilterEffectInstance::progressStart(const std::string &message, const std::string &messageid)
  {
    auxiliary().progressStart(getHandle(), message.c_str(), messageid.c_str());
  }

  /// finish yer progress
  void  FilterEffectInstance::progressEnd()
  {
    auxiliary().progressEnd(getHandle());
  }

  /// set the progress to some level of completion, returns
  /// false if you should abandon processing, true to continue
  bool  FilterEffectInstance::progressUpdate(double t)
  {
    return auxiliary().progressUpdate(getHandle(), t) == kOfxStatOK;
  }


  /// get the current time on the timeline. This is not necessarily the same
  /// time as being passed to an action (eg render)
  double  FilterEffectInstance::timeLineGetTime()
  {
    double time = 0.0;
    auxiliary().timelineTime(getHandle(), &time);
    return time;
  }

  /// set the timeline to a specific time
  void  FilterEffectInstance::timeLineGotoTime(double t)
  {
    auxiliary().timelineGoto(getHandle(), t);
  }

  /// get the first and last times available on the effect's timeline
  void  FilterEffectInstance::timeLineGetBounds(double &t1, double &t2)
  {
    auxiliary().timelineBounds(getHandle(), &t1, &t2);
  }

}
