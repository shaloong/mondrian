// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause

#include <iostream>
#include <fstream>
#include <cmath>
#include <stdexcept>
#include <type_traits>
#include <limits>
#include <iterator>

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
#include "parameter_instance.h"
#include "render.h"

namespace MondrianOpenFx {

  template<class T, size_t N>
  OfxStatus curveNumbers(const FilterEffectInstance& effect, const std::string& name,
                        int operation, double start, double end, const std::array<T*, N>& outputs,
                        const OFX::Host::Property::Set* bounds = nullptr) {
    MondrianOpenFxQueryResult result{};
    const auto status = effect.frameState().queryParameter(name, operation, start, end, 0, 0, result);
    if (status != kOfxStatOK) { return status; }
    std::array<T, N> values{};
    for (size_t index = 0; index < N; ++index) {
      const double value = result.value[index];
      if (!std::isfinite(value)) { return kOfxStatErrValue; }
      if constexpr (std::is_integral_v<T>) {
        if (std::trunc(value) != value || value < std::numeric_limits<T>::lowest() ||
            value > std::numeric_limits<T>::max()) { return kOfxStatErrValue; }
      }
      if (bounds) {
        const double minimum = std::is_integral_v<T> ? bounds->getIntProperty(kOfxParamPropMin, index)
                                                     : bounds->getDoubleProperty(kOfxParamPropMin, index);
        const double maximum = std::is_integral_v<T> ? bounds->getIntProperty(kOfxParamPropMax, index)
                                                     : bounds->getDoubleProperty(kOfxParamPropMax, index);
        if (value < minimum || value > maximum) { return kOfxStatErrValue; }
      }
      values[index] = static_cast<T>(value);
    }
    // Complete result admission precedes every caller-owned component write.
    for (size_t index = 0; index < N; ++index) { *outputs[index] = values[index]; }
    return kOfxStatOK;
  }

  OfxStatus parameterKeyCount(const FrameState& frame, const std::string& name, unsigned int& count) {
    if (frame.curveParameter(name)) {
      MondrianOpenFxQueryResult result{};
      const auto status = frame.queryParameter(name, 3, 0, 0, 0, 0, result);
      if (status == kOfxStatOK) { count = result.key_count; }
      return status;
    }
    if (!frame.constantParameter(name)) { return kOfxStatErrMissingHostFeature; }
    count = 0;
    return kOfxStatOK;
  }

  OfxStatus parameterKeyTime(const FrameState& frame, const std::string& name, int index, OfxTime& time) {
    if (frame.curveParameter(name)) {
      MondrianOpenFxQueryResult result{};
      const auto status = frame.queryParameter(name, 4, 0, 0, index, 0, result);
      if (status == kOfxStatOK) {
        if (!std::isfinite(result.key_time)) { return kOfxStatErrValue; }
        time = result.key_time;
      }
      return status;
    }
    return frame.constantParameter(name) ? kOfxStatErrBadIndex : kOfxStatErrMissingHostFeature;
  }

  OfxStatus parameterKeyIndex(const FrameState& frame, const std::string& name, OfxTime time, int direction, int& index) {
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    if (frame.curveParameter(name)) {
      MondrianOpenFxQueryResult result{};
      const auto status = frame.queryParameter(name, 5, time, 0, 0, direction, result);
      if (status == kOfxStatOK || status == kOfxStatFailed) { index = result.key_index; }
      return status;
    }
    if (!frame.constantParameter(name)) { return kOfxStatErrMissingHostFeature; }
    index = -1;
    return kOfxStatFailed;
  }

  DoubleInterpretation doubleInterpretation(const OFX::Host::Param::Base& parameter) {
    using Meaning = DoubleInterpretation;
    const auto& type = parameter.getType();
    if (type != kOfxParamTypeDouble && type != kOfxParamTypeDouble2D && type != kOfxParamTypeDouble3D) {
      return Meaning::NotDouble;
    }
    const auto& meaning = parameter.getDoubleType();
    if (meaning == kOfxParamDoubleTypePlain) return Meaning::Plain;
    if (meaning == kOfxParamDoubleTypeScale) return Meaning::Scale;
    if (meaning == kOfxParamDoubleTypeAngle) return Meaning::Angle;
    if (type == kOfxParamTypeDouble) {
      if (meaning == kOfxParamDoubleTypeX) return Meaning::X;
      if (meaning == kOfxParamDoubleTypeXAbsolute) return Meaning::XAbsolute;
      if (meaning == kOfxParamDoubleTypeY) return Meaning::Y;
      if (meaning == kOfxParamDoubleTypeYAbsolute) return Meaning::YAbsolute;
      if (meaning == kOfxParamDoubleTypeTime) return Meaning::Time;
      if (meaning == kOfxParamDoubleTypeAbsoluteTime) return Meaning::AbsoluteTime;
      // The old subtype spellings were removed from the public SDK headers.
      if (meaning == "OfxParamDoubleTypeNormalisedX") return Meaning::NormalisedX;
      if (meaning == "OfxParamDoubleTypeNormalisedXAbsolute") return Meaning::NormalisedXAbsolute;
      if (meaning == "OfxParamDoubleTypeNormalisedY") return Meaning::NormalisedY;
      if (meaning == "OfxParamDoubleTypeNormalisedYAbsolute") return Meaning::NormalisedYAbsolute;
    }
    if (type == kOfxParamTypeDouble2D) {
      if (meaning == kOfxParamDoubleTypeXY) return Meaning::Xy;
      if (meaning == kOfxParamDoubleTypeXYAbsolute) return Meaning::XyAbsolute;
      if (meaning == "OfxParamDoubleTypeNormalisedXY") return Meaning::NormalisedXy;
      if (meaning == "OfxParamDoubleTypeNormalisedXYAbsolute") return Meaning::NormalisedXyAbsolute;
    }
    return Meaning::Unsupported;
  }

  int spatialDefaultCoordinates(const OFX::Host::Param::Base& parameter) {
    const auto meaning = doubleInterpretation(parameter);
    if (meaning < DoubleInterpretation::Xy || meaning > DoubleInterpretation::YAbsolute) return -1;
    const auto& coordinates = parameter.getProperties().getStringProperty(kOfxParamPropDefaultCoordinateSystem);
    if (coordinates == kOfxParamCoordinatesCanonical) return 0;
    if (coordinates == kOfxParamCoordinatesNormalised) return 1;
    return -2;
  }

  static double nativeDoubleDefault(const OFX::Host::Param::Descriptor& descriptor,
                                    const MondrianOpenFxFrameInfo& info, int component) {
    const auto& props = descriptor.getProperties();
    const double seed = props.getDoubleProperty(kOfxParamPropDefault, component);
    const int mode = spatialDefaultCoordinates(descriptor);
    if (mode == -2) throw std::runtime_error("unsupported OpenFX spatial default coordinates");
    if (mode != 1) return seed;
    const auto meaning = doubleInterpretation(descriptor);
    // The admitted project has zero offset. Size and position use the same
    // canonical extent, including the project's PAR on the horizontal axis.
    const bool vertical = meaning == DoubleInterpretation::Y ||
        meaning == DoubleInterpretation::YAbsolute || component == 1;
    const double value = seed * (vertical ? info.project_height :
                                 info.project_width * info.project_pixel_aspect_ratio);
    if (!std::isfinite(value) || value < props.getDoubleProperty(kOfxParamPropMin, component) ||
        value > props.getDoubleProperty(kOfxParamPropMax, component)) {
      throw std::runtime_error("invalid projected OpenFX default");
    }
    return value;
  }

  NumericParameterLayout numericParameterLayout(const std::string& type) {
    if (type == kOfxParamTypeDouble) { return {1, 1, false}; }
    if (type == kOfxParamTypeInteger) { return {3, 1, true}; }
    if (type == kOfxParamTypeDouble2D) { return {7, 2, false}; }
    if (type == kOfxParamTypeDouble3D) { return {8, 3, false}; }
    if (type == kOfxParamTypeRGB) { return {9, 3, false}; }
    if (type == kOfxParamTypeRGBA) { return {10, 4, false}; }
    if (type == kOfxParamTypeInteger2D) { return {11, 2, true}; }
    if (type == kOfxParamTypeInteger3D) { return {12, 3, true}; }
    return {0, 0, false};
  }

  static bool admitsOverlayEdit(const FilterEffectInstance& effect, const std::string& name,
                                const OFX::Host::Property::Set& properties) {
    return effect.frameState().constantParameter(name) && !effect.hostControlsParameter(name) &&
        properties.getIntProperty(kOfxParamPropEnabled) &&
        !properties.getIntProperty(kOfxParamPropSecret);
  }

  static OfxStatus stagePersistentValue(OverlayParameterEdits& edits,
      const FilterEffectInstance& effect, const OFX::Host::Param::Base& parameter,
      bool valid, int kind, std::array<double, 4> value, bool differs,
      std::string_view key = {}) {
    const auto& name = parameter.getName();
    if (!parameter.getIsPersistant() || !effect.frameState().constantParameter(name) ||
        effect.hostControlsParameter(name)) return edits.syncError = kOfxStatErrUnsupported;
    if (!valid) return edits.syncError = kOfxStatErrValue;
    const auto status = edits.stage(name, value, kind, key, differs);
    if (status != kOfxStatOK) edits.syncError = status;
    return status;
  }

  //
  // IntegerParameter
  //

  IntegerParameter::IntegerParameter(FilterEffectInstance* effect,
                                       const std::string& name,
                                       OFX::Host::Param::Descriptor& descriptor)
    : ParameterQueryInstance<OFX::Host::Param::IntegerInstance>(descriptor, effect), _descriptor(descriptor), _value(descriptor.getProperties().getIntProperty(kOfxParamPropDefault))
  {
  }

  OfxStatus IntegerParameter::get(int& value)
  {
    value = _value;
    if (auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (auto* entry = edits->find(getName())) value = static_cast<int>(entry->values[0]);
    }
    return kOfxStatOK;
  }

  OfxStatus IntegerParameter::get(OfxTime time, int& value)
  {
    if (_effect->frameState().curveParameter(getName())) {
      return curveNumbers<int, 1>(*_effect, getName(), 0, time, 0, {&value}, &_descriptor.getProperties());
    }
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    return _effect->frameState().permitsParameterTime(getName(), time)
        ? get(value) : kOfxStatErrMissingHostFeature;
  }

  OfxStatus IntegerParameter::set(int value)
  {
    const auto& frame = _effect->frameState();
    const auto& properties = _descriptor.getProperties();
    const bool valid = value >= properties.getIntProperty(kOfxParamPropMin) &&
        value <= properties.getIntProperty(kOfxParamPropMax);
    if (auto* sync = frame.persistentSyncEdits()) {
      return stagePersistentValue(*sync, *_effect, *this, valid, MONDRIAN_OPENFX_PARAMETER_INTEGER,
                                  {static_cast<double>(value)}, value != _value);
    }
    auto* edits = frame.writableOverlayEdits();
    if (edits ? !admitsOverlayEdit(*_effect, getName(), getProperties())
              : !frame.permitsParameterWrite(getName())) return kOfxStatErrUnsupported;
    if (!valid) return kOfxStatErrValue;
    if (edits) return edits->stage(getName(), {static_cast<double>(value), 0.0},
                                  MONDRIAN_OPENFX_PARAMETER_INTEGER);
    _value = value;
    return kOfxStatOK;
  }

  OfxStatus IntegerParameter::set(OfxTime time, int value) {
    if (_effect->frameState().rejectInteractiveKeyWrite()) return kOfxStatErrUnsupported;
    return std::isfinite(time) && time == _effect->frameState().info.frame ? set(value) : kOfxStatErrMissingHostFeature;
  }

  //
  // DoubleParameter
  //

  DoubleParameter::DoubleParameter(FilterEffectInstance* effect,
                                     const std::string& name,
                                     OFX::Host::Param::Descriptor& descriptor)
    : ParameterQueryInstance<OFX::Host::Param::DoubleInstance>(descriptor, effect),
      _descriptor(descriptor),
      _defaultValue(nativeDoubleDefault(descriptor, effect->frameState().info, 0)),
      _usesProjectDefault(spatialDefaultCoordinates(descriptor) == 1),
      _value(_defaultValue)
  {
    if (doubleInterpretation(descriptor) == DoubleInterpretation::AbsoluteTime) {
      getProperties().addNotifyHook(kOfxParamPropShowTimeMarker, this);
    }
  }

  void DoubleParameter::notify(const std::string& name, bool single, int indexOrCount) {
    OFX::Host::Param::DoubleInstance::notify(name, single, indexOrCount);
    if (name == kOfxParamPropShowTimeMarker) {
      _effect->frameState().timeMarkerPresentationChanged.store(true, std::memory_order_relaxed);
    }
  }

  double DoubleParameter::defaultValue() const {
    return _usesProjectDefault ? _defaultValue :
        getProperties().getDoubleProperty(kOfxParamPropDefault);
  }

  OfxStatus DoubleParameter::get(double& d)
  {
    d = _value;
    if (auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (auto* entry = edits->find(getName())) d = entry->values[0];
    }
    return kOfxStatOK;
  }

  OfxStatus DoubleParameter::get(OfxTime time, double& d)
  {
    if (_effect->frameState().curveParameter(getName())) {
      return curveNumbers<double, 1>(*_effect, getName(), 0, time, 0, {&d}, &_descriptor.getProperties());
    }
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    return _effect->frameState().permitsParameterTime(getName(), time)
        ? get(d) : kOfxStatErrMissingHostFeature;
  }

  OfxStatus DoubleParameter::set(double value)
  {
    const auto& frame = _effect->frameState();
    const auto& properties = _descriptor.getProperties();
    const bool valid = std::isfinite(value) && value >= properties.getDoubleProperty(kOfxParamPropMin) &&
        value <= properties.getDoubleProperty(kOfxParamPropMax);
    if (auto* sync = frame.persistentSyncEdits()) {
      return stagePersistentValue(*sync, *_effect, *this, valid, MONDRIAN_OPENFX_PARAMETER_DOUBLE,
                                  {value}, value != _value);
    }
    auto* edits = frame.writableOverlayEdits();
    if (edits ? !admitsOverlayEdit(*_effect, getName(), getProperties())
              : !_effect->permitsParameterWrite(getName())) return kOfxStatErrUnsupported;
    if (!valid) return kOfxStatErrValue;
    if (edits) return edits->stage(getName(), {value, 0.0}, MONDRIAN_OPENFX_PARAMETER_DOUBLE);
    _value = value;
    return kOfxStatOK;
  }

  OfxStatus DoubleParameter::set(OfxTime time, double value)
  {
    if (_effect->frameState().rejectInteractiveKeyWrite()) return kOfxStatErrUnsupported;
    if (_effect->hostControlsParameter(getName()) && !_effect->permitsParameterWrite(getName())) {
      return kOfxStatErrUnsupported;
    }
    return std::isfinite(time) && time == _effect->frameState().info.frame
        ? set(value) : kOfxStatErrMissingHostFeature;
  }

  OfxStatus DoubleParameter::derive(OfxTime time, double& value)
  {
    if (_effect->frameState().curveParameter(getName())) {
      return curveNumbers<double, 1>(*_effect, getName(), 1, time, 0, {&value});
    }
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    if (!_effect->frameState().constantParameter(getName())) { return kOfxStatErrMissingHostFeature; }
    value = 0.0;
    return kOfxStatOK;
  }

  OfxStatus DoubleParameter::integrate(OfxTime time1, OfxTime time2, double& value)
  {
    if (_effect->frameState().curveParameter(getName())) {
      return curveNumbers<double, 1>(*_effect, getName(), 2, time1, time2, {&value});
    }
    if (!std::isfinite(time1) || !std::isfinite(time2)) { return kOfxStatErrValue; }
    if (time1 == time2) { value = 0.0; return kOfxStatOK; }
    if (!_effect->frameState().constantParameter(getName())) { return kOfxStatErrMissingHostFeature; }
    double current = 0.0;
    get(current);
    double result = 0.0;
    if (current != 0.0) {
      const double interval = time2 - time1;
      // Finite endpoints can have an unrepresentable difference while the
      // scaled integral is finite. Halve only that large interval; halving
      // tiny intervals would lose subnormal precision. Windows long double
      // has no extra range, so do not rely on an extended intermediate type.
      result = std::isfinite(interval) ? current * interval
          : (current * (time2 * 0.5 - time1 * 0.5)) * 2.0;
      if (!std::isfinite(result)) { return kOfxStatErrValue; }
    }
    value = result;
    return kOfxStatOK;
  }

  //
  // BooleanParameter
  //

  BooleanParameter::BooleanParameter(FilterEffectInstance* effect,
                                       const std::string& name,
                                       OFX::Host::Param::Descriptor& descriptor)
    : ParameterQueryInstance<OFX::Host::Param::BooleanInstance>(descriptor, effect), _descriptor(descriptor), _value(descriptor.getProperties().getIntProperty(kOfxParamPropDefault) != 0)
  {
  }

  OfxStatus BooleanParameter::get(bool& b)
  {
    b = _value;
    if (auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (auto* entry = edits->find(getName())) b = entry->values[0] != 0.0;
    }
    return kOfxStatOK;
  }

  OfxStatus BooleanParameter::get(OfxTime time, bool& b)
  {
    if (_effect->frameState().curveParameter(getName())) {
      return curveNumbers<bool, 1>(*_effect, getName(), 0, time, 0, {&b}, nullptr);
    }
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    return _effect->frameState().permitsParameterTime(getName(), time)
        ? get(b) : kOfxStatErrMissingHostFeature;
  }

  OfxStatus BooleanParameter::set(bool value)
  {
    const auto& frame = _effect->frameState();
    if (auto* sync = frame.persistentSyncEdits()) {
      return stagePersistentValue(*sync, *_effect, *this, true, MONDRIAN_OPENFX_PARAMETER_BOOLEAN,
                                  {value ? 1.0 : 0.0}, value != _value);
    }
    if (auto* edits = frame.writableOverlayEdits()) {
      if (!admitsOverlayEdit(*_effect, getName(), getProperties())) return kOfxStatErrUnsupported;
      return edits->stage(getName(), {value ? 1.0 : 0.0, 0.0}, MONDRIAN_OPENFX_PARAMETER_BOOLEAN);
    }
    if (!frame.permitsParameterWrite(getName())) { return kOfxStatErrUnsupported; }
    _value = value;
    return kOfxStatOK;
  }

  OfxStatus BooleanParameter::set(OfxTime time, bool value) {
    if (_effect->frameState().rejectInteractiveKeyWrite()) return kOfxStatErrUnsupported;
    return std::isfinite(time) && time == _effect->frameState().info.frame
        ? set(value) : kOfxStatErrMissingHostFeature;
  }

  //
  // ChoiceParameter
  //

  ChoiceParameter::ChoiceParameter(FilterEffectInstance* effect,
                                     const std::string& name,
                                     OFX::Host::Param::Descriptor& descriptor)
    : ParameterQueryInstance<OFX::Host::Param::ChoiceInstance>(descriptor, effect),
      _optionCount(descriptor.getProperties().getDimension(kOfxParamPropChoiceOption)),
      _value(descriptor.getProperties().getIntProperty(kOfxParamPropDefault))
  {
    getProperties().addNotifyHook(kOfxParamPropChoiceOrder, this);
  }

  void ChoiceParameter::notify(const std::string& name, bool single, int indexOrCount) {
    OFX::Host::Param::ChoiceInstance::notify(name, single, indexOrCount);
    if (name == kOfxParamPropChoiceOption || name == kOfxParamPropChoiceOrder) {
      _presentationChanged.store(true, std::memory_order_relaxed);
      _effect->frameState().choicePresentationChanged.store(true, std::memory_order_relaxed);
    }
  }

  void ChoiceParameter::setOption(int /*index*/) {
    // A menu may grow or shrink between renders. A cardinality change
    // during Render invalidates this invocation even if later restored.
    const int count = getProperties().getDimension(kOfxParamPropChoiceOption);
    const int previous = _optionCount.exchange(count, std::memory_order_relaxed);
    auto& frame = _effect->frameState();
    if (frame.renderParameterWritesBlocked && count != previous) {
      frame.invalidChoiceDomain.store(true, std::memory_order_relaxed);
    }
    frame.admitsChoiceDomain(getName(), count);
  }

  bool ChoiceParameter::admitsOrdinal(int value) const {
    const int count = _optionCount.load(std::memory_order_relaxed);
    return count <= MONDRIAN_OPENFX_MAX_CHOICE_OPTIONS && value >= 0 && value < count;
  }

  OfxStatus ChoiceParameter::get(int& value)
  {
    int current = _value;
    if (auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (auto* entry = edits->find(getName())) current = static_cast<int>(entry->values[0]);
    }
    if (!admitsOrdinal(current)) return kOfxStatErrValue;
    value = current;
    return kOfxStatOK;
  }

  OfxStatus ChoiceParameter::get(OfxTime time, int& value)
  {
    if (!_effect->frameState().admitsChoiceDomain(getName(),
        _optionCount.load(std::memory_order_relaxed))) { return kOfxStatErrValue; }
    if (_effect->frameState().curveParameter(getName())) {
      int result = 0;
      const auto status = curveNumbers<int, 1>(*_effect, getName(), 0, time, 0, {&result});
      if (status != kOfxStatOK) { return status; }
      if (!admitsOrdinal(result)) { return kOfxStatErrValue; }
      value = result;
      return kOfxStatOK;
    }
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    return _effect->frameState().permitsParameterTime(getName(), time)
        ? get(value) : kOfxStatErrMissingHostFeature;
  }

  OfxStatus ChoiceParameter::set(int value)
  {
    const auto& frame = _effect->frameState();
    if (auto* sync = frame.persistentSyncEdits()) {
      const bool valid = admitsOrdinal(value) && !frame.invalidChoiceDomain.load(std::memory_order_relaxed);
      return stagePersistentValue(*sync, *_effect, *this, valid, MONDRIAN_OPENFX_PARAMETER_CHOICE,
                                  {static_cast<double>(value)}, value != _value);
    }
    auto* edits = frame.writableOverlayEdits();
    if (edits ? !admitsOverlayEdit(*_effect, getName(), getProperties())
              : !frame.permitsParameterWrite(getName())) return kOfxStatErrUnsupported;
    if (!admitsOrdinal(value)) return kOfxStatErrValue;
    if (edits) {
      if (frame.invalidChoiceDomain.load(std::memory_order_relaxed))
        return kOfxStatErrValue;
      return edits->stage(getName(), {static_cast<double>(value), 0.0},
                          MONDRIAN_OPENFX_PARAMETER_CHOICE);
    }
    _value = value;
    return kOfxStatOK;
  }

  OfxStatus ChoiceParameter::set(OfxTime time, int value)
  {
    if (_effect->frameState().rejectInteractiveKeyWrite()) return kOfxStatErrUnsupported;
    return std::isfinite(time) && time == _effect->frameState().info.frame
        ? set(value) : kOfxStatErrMissingHostFeature;
  }

  StrChoiceParameter::StrChoiceParameter(FilterEffectInstance* effect,
      OFX::Host::Param::Descriptor& descriptor)
    : ParameterQueryInstance<OFX::Host::Param::StringInstance>(descriptor, effect),
      _value(descriptor.getProperties().getStringProperty(kOfxParamPropDefault)) {
    if (_value.empty() && getProperties().getDimension(kOfxParamPropChoiceEnum) > 0) {
      _value = getProperties().getStringProperty(kOfxParamPropChoiceEnum, 0);
    }
    for (const char* name : {kOfxParamPropChoiceOption, kOfxParamPropChoiceOrder, kOfxParamPropChoiceEnum}) {
      getProperties().addNotifyHook(name, this);
    }
  }

  void StrChoiceParameter::notify(const std::string& name, bool single, int indexOrCount) {
    OFX::Host::Param::StringInstance::notify(name, single, indexOrCount);
    if (name == kOfxParamPropChoiceOption || name == kOfxParamPropChoiceOrder || name == kOfxParamPropChoiceEnum) {
      _presentationChanged.store(true, std::memory_order_relaxed);
      _effect->frameState().choicePresentationChanged.store(true, std::memory_order_relaxed);
    }
  }

  bool StrChoiceParameter::admitsKey(std::string_view value) const {
    const auto& properties = getProperties();
    const int count = properties.getDimension(kOfxParamPropChoiceEnum);
    if (count != properties.getDimension(kOfxParamPropChoiceOption)) { return false; }
    for (int index = 0; index < count; ++index) {
      if (value == properties.getStringProperty(kOfxParamPropChoiceEnum, index)) { return true; }
    }
    return false;
  }
  std::string_view StrChoiceParameter::currentKey() const {
    if (const auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (const auto* entry = edits->find(getName())) return entry->stringKey();
    }
    return _value;
  }

  OfxStatus StrChoiceParameter::get(std::string& value) {
    const auto key = currentKey();
    if (!admitsKey(key)) { return kOfxStatErrValue; }
    value.assign(key);
    return kOfxStatOK;
  }
  OfxStatus StrChoiceParameter::get(OfxTime time, std::string& value) {
    if (_effect->frameState().curveParameter(getName())) {
      MondrianOpenFxQueryResult result{};
      const auto status = _effect->frameState().queryParameter(getName(), 0, time, 0, 0, 0, result);
      if (status != kOfxStatOK) { return status; }
      if (!result.string_value || result.string_length > MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES) { return kOfxStatErrValue; }
      std::string text(result.string_value, result.string_length);
      if (!admitsKey(text)) { return kOfxStatErrValue; }
      value = std::move(text);
      return kOfxStatOK;
    }
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    return _effect->frameState().permitsParameterTime(getName(), time)
        ? get(value) : kOfxStatErrMissingHostFeature;
  }
  OfxStatus StrChoiceParameter::set(const char* value) {
    const auto& frame = _effect->frameState();
    auto* edits = frame.writableOverlayEdits();
    auto* sync = frame.persistentSyncEdits();
    if (!sync && (edits ? !admitsOverlayEdit(*_effect, getName(), getProperties())
                       : !frame.permitsParameterWrite(getName()))) return kOfxStatErrUnsupported;
    size_t length = 0;
    if (value) {
      while (length <= MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES && value[length] != '\0') ++length;
    }
    if (length == 0 || length > MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES) {
      if (sync) sync->syncError = kOfxStatErrValue;
      return kOfxStatErrValue;
    }
    const std::string_view key(value, length);
    const bool valid = admitsKey(key);
    if (sync) {
      return stagePersistentValue(*sync, *_effect, *this, valid, MONDRIAN_OPENFX_PARAMETER_STR_CHOICE,
                                  {}, key != _value, key);
    }
    if (!valid) return kOfxStatErrValue;
    if (edits) return edits->stage(getName(), {}, MONDRIAN_OPENFX_PARAMETER_STR_CHOICE, key);
    _value.assign(key);
    return kOfxStatOK;
  }

  OfxStatus StrChoiceParameter::set(OfxTime time, const char* value) {
    if (_effect->frameState().rejectInteractiveKeyWrite()) return kOfxStatErrUnsupported;
    return std::isfinite(time) && time == _effect->frameState().info.frame
        ? set(value) : kOfxStatErrMissingHostFeature;
  }

  BytesParameter::BytesParameter(FilterEffectInstance& effect, OFX::Host::Param::Descriptor& descriptor)
      : ParameterQueryInstance(descriptor, effect) {}

  BytesParameter::BytesParameter(FilterEffectInstance& effect, OFX::Host::Param::Descriptor& descriptor,
      const std::shared_ptr<OFX::Host::Param::BytesStorageBudget>& budget)
      : ParameterQueryInstance(descriptor, effect, budget) {}

  bool BytesParameter::permitsBytesWrite() const {
    return _effect->permitsParameterWrite(getName());
  }

  OfxStatus BytesParameter::getV(va_list args) {
    const auto& frame = _effect->frameState();
    const auto* edits = frame.currentOverlayEdits();
    return edits && edits->hasKeys(getName()) ? getV(frame.info.frame, args) : BytesInstance::getV(args);
  }

  OfxStatus BytesParameter::getV(OfxTime time, va_list args) {
    auto* output = va_arg(args, OfxBytes*);
    return output ? getAt(time, *output) : kOfxStatErrValue;
  }

  OfxStatus BytesParameter::getAt(OfxTime time, OfxBytes& output) const {
    if (!std::isfinite(time)) return kOfxStatErrValue;
    const auto& frame = _effect->frameState();
    const auto& name = getName();
    const bool hasCurve = frame.curveParameter(name);
    if (const auto* edits = frame.currentOverlayEdits(); edits && edits->hasKeys(name)) {
      if (const auto* replacement = edits->find(name); replacement && replacement->replacesCurve) {
        const auto& keys = replacement->replacement;
        if (keys.empty()) {
          output = stagedValue(*replacement->binary);
        } else {
          const auto upper = std::upper_bound(keys.begin(), keys.end(), time,
              [](OfxTime frame, const auto& key) { return frame < key.time; });
          output = stagedValue(*(upper == keys.begin() ? keys.front() : *std::prev(upper)).value);
        }
        return kOfxStatOK;
      }
      const bool removesKey = std::any_of(edits->entries.begin(), edits->entries.begin() + edits->count,
          [&](const auto& edit) { return edit.removesKey && *edit.name == name; });
      if (removesKey) {
        std::vector<OfxTime> times;
        const auto status = stagedKeyTimes(times);
        if (status != kOfxStatOK) return status;
        if (times.empty()) {
          // Match deletion in the project transaction. Preserve the
          // original action-frame value when the last key disappears.
          output = BytesInstance::value();
          return kOfxStatOK;
        }
        const auto upper = std::upper_bound(times.begin(), times.end(), time);
        time = upper == times.begin() ? times.front() : *std::prev(upper);
        if (const auto* staged = edits->find(name, time)) {
          output = stagedValue(*staged->binary);
          return kOfxStatOK;
        }
      } else {
        // Choose the latest key at or before the query, or the earliest key
        // when querying before the merged curve. Staged keys win exact ties.
        const auto supersedes = [time](OfxTime candidate, OfxTime current) {
          return current > time ? candidate <= current : candidate >= current && candidate <= time;
        };
        std::optional<OfxTime> committed;
        if (hasCurve) {
          int index = -1;
          auto status = parameterKeyIndex(_effect->frameState(), name, time, 0, index);
          if (status == kOfxStatFailed) status = parameterKeyIndex(_effect->frameState(), name, time, -1, index);
          if (status != kOfxStatOK && status != kOfxStatFailed) return status;
          OfxTime prior = 0;
          status = parameterKeyTime(_effect->frameState(), name, index < 0 ? 0 : index, prior);
          if (status != kOfxStatOK) return status;
          committed = prior;
        }
        const OverlayParameterEdits::Entry* staged = nullptr;
        for (size_t index = 0; index < edits->count; ++index) {
          const auto& entry = edits->entries[index];
          if (entry.keyTime && *entry.name == name &&
              (!staged || supersedes(*entry.keyTime, *staged->keyTime))) staged = &entry;
        }
        if (staged && (!committed || supersedes(*staged->keyTime, *committed))) {
          output = stagedValue(*staged->binary);
          return kOfxStatOK;
        }
      }
    }
    if (!hasCurve) {
      output = value();
      return kOfxStatOK;
    }
    MondrianOpenFxQueryResult result{};
    const auto status = frame.queryParameter(name, 0, time, 0, 0, 0, result);
    if (status != kOfxStatOK) return status;
    if (result.bytes_length > MONDRIAN_OPENFX_MAX_PARAMETER_BYTES ||
        (result.bytes_length && !result.bytes_value)) return kOfxStatErrValue;
    output = result.bytes_length ? OfxBytes{result.bytes_value, result.bytes_length} : OfxBytes{};
    return kOfxStatOK;
  }

  OfxStatus BytesParameter::setV(OfxTime time, va_list args) {
    const auto* source = va_arg(args, const OfxBytes*);
    if (source) return setAt(time, *source);
    if (auto* edits = _effect->frameState().writableBytesEdits()) edits->syncError = kOfxStatErrValue;
    return kOfxStatErrValue;
  }

  OfxStatus BytesParameter::setAt(OfxTime time, const OfxBytes& sourceValue) {
    auto* edits = _effect->frameState().writableBytesEdits();
    if (!edits) return kOfxStatErrUnsupported;
    if (!edits->captureBytes || !edits->captureKeyframes || !getIsPersistant() ||
        !getProperties().getIntProperty(kOfxParamPropAnimates)) {
      return edits->syncError = kOfxStatErrUnsupported;
    }
    if (!std::isfinite(time)) return edits->syncError = kOfxStatErrValue;
    const auto* source = &sourceValue;
    if (auto* replaced = edits->replacementFor(getName())) {
      auto& keys = replaced->replacement;
      const auto position = std::lower_bound(keys.begin(), keys.end(), time,
          [](const auto& key, OfxTime frame) { return key.time < frame; });
      const bool exists = position != keys.end() && position->time == time;
      if (!exists && edits->stagedBinaryKeyCount() == MONDRIAN_OPENFX_MAX_BYTES_KEYS)
        return edits->syncError = kOfxStatErrMemory;
      const auto oldSize = exists && position->value != replaced->binary
          ? stagedValue(*position->value).length : 0;
      OverlayParameterEdits::Binary candidate;
      const auto status = stageHostValue(*source, candidate,
          OverlayParameterEdits::maxBinaryBytes - (edits->binaryBytes - oldSize), true);
      if (status != kOfxStatOK) return edits->syncError = status;
      try {
        if (exists) position->value = std::move(candidate);
        else keys.insert(position, {time, std::move(candidate)});
      } catch (const std::bad_alloc&) { return edits->syncError = kOfxStatErrMemory; }
      edits->binaryBytes = edits->binaryBytes - oldSize + source->length;
      replaced->binarySize = replaced->binarySize - oldSize + source->length;
      edits->changed = true;
      return kOfxStatOK;
    }
    if (edits->find(getName())) return edits->syncError = kOfxStatErrUnsupported;
    const auto* previous = edits->find(getName(), time);
    const auto otherBytes = edits->binaryBytes - (previous ? previous->binarySize : 0);
    std::shared_ptr<const OFX::Host::Param::BytesStorage> candidate;
    const auto status = stageHostValue(*source, candidate,
        OverlayParameterEdits::maxBinaryBytes - otherBytes, true);
    if (status != kOfxStatOK) return edits->syncError = status;
    return edits->stageBinary(getName(), time, std::move(candidate), source->length);
  }

  OfxStatus BytesParameter::deleteKey(OfxTime time) {
    auto* edits = _effect->frameState().writableBytesEdits();
    if (!edits) return ParameterQueryInstance::deleteKey(time);
    const auto& name = getName();
    if (!edits->captureBytes || !edits->captureKeyframes || !getIsPersistant() ||
        !getProperties().getIntProperty(kOfxParamPropAnimates)) {
      return edits->syncError = kOfxStatErrUnsupported;
    }
    if (!std::isfinite(time)) return edits->syncError = kOfxStatErrValue;
    if (auto* replaced = edits->replacementFor(name)) {
      auto& keys = replaced->replacement;
      const auto position = std::lower_bound(keys.begin(), keys.end(), time,
          [](const auto& key, OfxTime frame) { return key.time < frame; });
      if (position == keys.end() || position->time != time) return kOfxStatErrBadIndex;
      const auto oldSize = position->value == replaced->binary ? 0 : stagedValue(*position->value).length;
      keys.erase(position);
      edits->binaryBytes -= oldSize;
      replaced->binarySize -= oldSize;
      edits->changed = true;
      return kOfxStatOK;
    }
    if (edits->find(name)) return edits->syncError = kOfxStatErrUnsupported;
    const auto* pending = edits->find(name, time);
    if (pending && pending->removesKey) return kOfxStatErrBadIndex;
    int index = -1;
    const auto status = parameterKeyIndex(_effect->frameState(), name, time, 0, index);
    if (status != kOfxStatOK && status != kOfxStatFailed) return edits->syncError = status;
    if (!pending && status == kOfxStatFailed) return kOfxStatErrBadIndex;
    return edits->stageBinary(name, time, {}, 0, status == kOfxStatOK);
  }

  OfxStatus BytesParameter::deleteAllKeys() {
    auto* edits = _effect->frameState().writableBytesEdits();
    if (!edits) return ParameterQueryInstance::deleteAllKeys();
    unsigned count = 0;
    const auto status = getNumKeys(count);
    if (status != kOfxStatOK) return edits->syncError = status;
    if (!count) return kOfxStatOK;
    return replaceFrom(*this, 0.0, nullptr, true);
  }

  namespace {
    bool validCopyWindow(OfxTime offset, const OfxRangeD* range) noexcept {
      return std::isfinite(offset) && (!range || (std::isfinite(range->min) &&
          std::isfinite(range->max) && range->min <= range->max));
    }

    bool restrictCopyKeys(const OfxRangeD* range) noexcept {
      return range && (range->min != 0 || range->max != 0);
    }
  }

  OfxStatus BytesParameter::copyFrom(const OFX::Host::Param::Instance& source,
                                     OfxTime offset, const OfxRangeD* range) {
    auto* edits = _effect->frameState().writableBytesEdits();
    if (!edits) return ParameterQueryInstance::copyFrom(source, offset, range);
    const auto* bytes = dynamic_cast<const BytesParameter*>(&source);
    if (!bytes || bytes->_effect != _effect || bytes->getType() != getType())
      return edits->syncError = kOfxStatErrBadHandle;
    return replaceFrom(*bytes, offset, range, false);
  }

  OfxStatus BytesParameter::replaceFrom(const BytesParameter& source, OfxTime offset,
                                        const OfxRangeD* range, bool clear) {
    auto& frame = _effect->frameState();
    auto* edits = frame.writableBytesEdits();
    if (!edits->captureBytes || !getIsPersistant()) return edits->syncError = kOfxStatErrUnsupported;
    if (!validCopyWindow(offset, range)) return edits->syncError = kOfxStatErrValue;

    if (&source == this && !clear && offset == 0 && !restrictCopyKeys(range)) return kOfxStatOK;
    try {
      OfxBytes sampled{};
      auto status = source.getAt(frame.info.frame, sampled);
      if (status != kOfxStatOK) return edits->syncError = status;
      if (!edits->captureKeyframes && !clear) return set(sampled);
      if (!edits->captureKeyframes) return edits->syncError = kOfxStatErrUnsupported;
      const auto limit = edits->replacementLimit(getName());
      OverlayParameterEdits::Binary base;
      size_t total = 0;
      std::vector<OverlayParameterEdits::BinaryKey> keys;
      if (!clear) {
        std::vector<OfxTime> times;
        status = source.stagedKeyTimes(times);
        if (status == kOfxStatReplyDefault) {
          unsigned count = 0;
          status = parameterKeyCount(_effect->frameState(), source.getName(), count);
          if (status != kOfxStatOK) return edits->syncError = status;
          if (count > MONDRIAN_OPENFX_MAX_BYTES_KEYS) return edits->syncError = kOfxStatErrMemory;
          times.resize(count);
          for (unsigned index = 0; index < count; ++index) {
            status = parameterKeyTime(_effect->frameState(), source.getName(), static_cast<int>(index), times[index]);
            if (status != kOfxStatOK) return edits->syncError = status;
          }
        } else if (status != kOfxStatOK) return edits->syncError = status;
        const bool restrictRange = restrictCopyKeys(range);
        const auto begin = restrictRange ? std::lower_bound(times.begin(), times.end(), range->min) : times.begin();
        const auto end = restrictRange ? std::upper_bound(begin, times.end(), range->max) : times.end();
        const auto count = static_cast<size_t>(end - begin);
        if (count > MONDRIAN_OPENFX_MAX_BYTES_KEYS - edits->stagedBinaryKeyCount(&getName()))
          return edits->syncError = kOfxStatErrMemory;
        if (count && !getProperties().getIntProperty(kOfxParamPropAnimates))
          return edits->syncError = kOfxStatErrUnsupported;
        keys.reserve(count);
        for (auto item = begin; item != end; ++item) {
          const auto time = *item + offset;
          if (!std::isfinite(time) || (!keys.empty() && time <= keys.back().time))
            return edits->syncError = kOfxStatErrValue;
          OfxBytes value{};
          status = source.getAt(*item, value);
          if (status != kOfxStatOK) return edits->syncError = status;
          OverlayParameterEdits::Binary key;
          status = stageHostValue(value, key, limit - total, true);
          if (status != kOfxStatOK) return edits->syncError = status;
          total += value.length;
          if (!base && value.data == sampled.data && value.length == sampled.length) base = key;
          keys.push_back({time, std::move(key)});
        }
      }
      if (!base) {
        status = stageHostValue(sampled, base, limit - total, true);
        if (status != kOfxStatOK) return edits->syncError = status;
        total += sampled.length;
      }
      return edits->stageReplacement(getName(), std::move(base), std::move(keys), total);
    } catch (const std::bad_alloc&) {
      return edits->syncError = kOfxStatErrMemory;
    } catch (...) {
      return edits->syncError = kOfxStatFailed;
    }
  }

  OfxStatus BytesParameter::stagedKeyTimes(std::vector<OfxTime>& times) const {
    const auto* edits = _effect->frameState().currentOverlayEdits();
    const auto& name = getName();
    if (!edits || !edits->hasKeys(name)) return kOfxStatReplyDefault;
    if (const auto* replacement = edits->find(name); replacement && replacement->replacesCurve) {
      try {
        times.reserve(replacement->replacement.size());
        for (const auto& key : replacement->replacement) times.push_back(key.time);
      } catch (const std::bad_alloc&) { return kOfxStatErrMemory; }
      return kOfxStatOK;
    }
    unsigned int committed = 0;
    auto status = parameterKeyCount(_effect->frameState(), name, committed);
    if (status != kOfxStatOK) return status;
    if (committed > static_cast<unsigned int>(std::numeric_limits<int>::max()) - edits->count) {
      return kOfxStatErrMemory;
    }
    const auto capacity = committed + edits->count;
    if (capacity > times.max_size()) return kOfxStatErrMemory;
    try {
      times.reserve(capacity);
    } catch (const std::bad_alloc&) {
      return kOfxStatErrMemory;
    }
    for (unsigned int index = 0; index < committed; ++index) {
      OfxTime time = 0;
      status = parameterKeyTime(_effect->frameState(), name, static_cast<int>(index), time);
      if (status != kOfxStatOK) return status;
      const auto* staged = edits->find(name, time);
      if (!staged || !staged->removesKey) times.push_back(time);
    }
    for (size_t index = 0; index < edits->count; ++index) {
      const auto& entry = edits->entries[index];
      if (entry.keyTime && !entry.removesKey && *entry.name == name) times.push_back(*entry.keyTime);
    }
    std::sort(times.begin(), times.end());
    times.erase(std::unique(times.begin(), times.end()), times.end());
    return kOfxStatOK;
  }

  OfxStatus BytesParameter::getNumKeys(unsigned int& count) const {
    std::vector<OfxTime> times;
    const auto status = stagedKeyTimes(times);
    if (status == kOfxStatReplyDefault) return ParameterQueryInstance::getNumKeys(count);
    if (status == kOfxStatOK) count = static_cast<unsigned int>(times.size());
    return status;
  }

  OfxStatus BytesParameter::getKeyTime(int index, OfxTime& time) const {
    std::vector<OfxTime> times;
    const auto status = stagedKeyTimes(times);
    if (status == kOfxStatReplyDefault) return ParameterQueryInstance::getKeyTime(index, time);
    if (status != kOfxStatOK) return status;
    if (index < 0 || static_cast<size_t>(index) >= times.size()) return kOfxStatErrBadIndex;
    time = times[static_cast<size_t>(index)];
    return kOfxStatOK;
  }

  OfxStatus BytesParameter::getKeyIndex(OfxTime time, int direction, int& index) const {
    if (!std::isfinite(time)) return kOfxStatErrValue;
    std::vector<OfxTime> times;
    const auto status = stagedKeyTimes(times);
    if (status == kOfxStatReplyDefault) return ParameterQueryInstance::getKeyIndex(time, direction, index);
    if (status != kOfxStatOK) return status;
    auto found = std::lower_bound(times.begin(), times.end(), time);
    index = -1;
    if (direction < 0) {
      if (found == times.begin()) return kOfxStatFailed;
      --found;
    } else if (direction > 0) {
      if (found != times.end() && *found == time) ++found;
    } else if (found == times.end() || *found != time) {
      return kOfxStatFailed;
    }
    if (found == times.end()) return kOfxStatFailed;
    index = static_cast<int>(found - times.begin());
    return kOfxStatOK;
  }

  OfxBytes BytesParameter::value() const noexcept {
    if (const auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (const auto* entry = edits->find(getName()); entry && entry->binary) {
        return stagedValue(*entry->binary);
      }
    }
    return BytesInstance::value();
  }

  OfxStatus BytesParameter::stageStaticReplacement(OverlayParameterEdits& edits, const OfxBytes& source) {
    OverlayParameterEdits::Binary base;
    const auto status = stageHostValue(source, base, edits.replacementLimit(getName()), true);
    if (status != kOfxStatOK) return edits.syncError = status;
    return edits.stageReplacement(getName(), std::move(base), {}, source.length);
  }

  OfxStatus BytesParameter::set(const OfxBytes& source) {
    auto* edits = _effect->frameState().writableBytesEdits();
    if (!edits) return BytesInstance::set(source);
    if (auto* replaced = edits->replacementFor(getName()); replaced && replaced->replacement.empty()) {
      return stageStaticReplacement(*edits, source);
    }
    if (!edits->captureBytes || !getIsPersistant() || edits->hasKeys(getName()) ||
        !_effect->frameState().constantParameter(getName())) {
      return edits->syncError = kOfxStatErrUnsupported;
    }
    // The previous proposal may own source.data. Leave it alive while the
    // candidate is compared and copied under the instance's Bytes grant.
    const auto* previous = edits->find(getName());
    if (previous && previous->binary) {
      const auto staged = stagedValue(*previous->binary);
      if (source.length == staged.length && (!source.length || source.data == staged.data ||
          (source.data && std::memcmp(source.data, staged.data, source.length) == 0))) {
        return kOfxStatOK;
      }
    }
    const auto otherBytes = edits->binaryBytes - (previous ? previous->binarySize : 0);
    std::shared_ptr<const OFX::Host::Param::BytesStorage> candidate;
    const auto status = stageHostValue(source, candidate, OverlayParameterEdits::maxBinaryBytes - otherBytes);
    if (status != kOfxStatOK) return edits->syncError = status;
    const auto size = candidate ? source.length : 0;
    return edits->stageBinary(getName(), std::nullopt, std::move(candidate), size);
  }

  namespace {
    // A callback may read other parameters on this thread. The active chain
    // rules out cycles while leaving unrelated render threads independent.
    struct CustomInterpolationScope {
      const AnimatedCustomParameter* parameter;
      const CustomInterpolationScope* previous;
      inline static thread_local const CustomInterpolationScope* active = nullptr;

      explicit CustomInterpolationScope(const AnimatedCustomParameter* value)
          : parameter(value), previous(active) {
        active = this;
        ++FrameState::customInterpolationDepth;
      }
      ~CustomInterpolationScope() {
        --FrameState::customInterpolationDepth;
        active = previous;
      }
      static bool contains(const AnimatedCustomParameter* parameter) noexcept {
        for (auto* entry = active; entry; entry = entry->previous) {
          if (entry->parameter == parameter) return true;
        }
        return false;
      }
    };

    bool customString(const OfxBytes& bytes, std::string& result) {
      if (bytes.length > MONDRIAN_OPENFX_MAX_STRING_BYTES ||
          (bytes.length && (!bytes.data || std::memchr(bytes.data, 0, bytes.length)))) return false;
      result.assign(bytes.length ? reinterpret_cast<const char*>(bytes.data) : "", bytes.length);
      return true;
    }
  }

  AnimatedCustomParameter::AnimatedCustomParameter(FilterEffectInstance& effect,
      OFX::Host::Param::Descriptor& descriptor,
      const std::shared_ptr<OFX::Host::Param::BytesStorageBudget>& budget)
      : BytesParameter(effect, descriptor, budget),
        interpolation(reinterpret_cast<OfxCustomParamInterpFuncV1*>(
            descriptor.getProperties().getPointerProperty(kOfxParamPropCustomInterpCallbackV1))) {
    if (!interpolation) throw OFX::Host::Property::Exception(kOfxStatErrValue);
  }

  OfxStatus AnimatedCustomParameter::copyFrom(const OFX::Host::Param::Instance& source,
                                              OfxTime offset, const OfxRangeD* range) {
    const auto* text = dynamic_cast<const StringParameter*>(&source);
    if (!text) return BytesParameter::copyFrom(source, offset, range);

    auto* edits = _effect->frameState().writableBytesEdits();
    if (!edits) return kOfxStatErrUnsupported;
    if (text->getType() != kOfxParamTypeCustom || _effect->getParam(text->getName()) != text)
      return edits->syncError = kOfxStatErrBadHandle;
    if (!validCopyWindow(offset, range)) return edits->syncError = kOfxStatErrValue;
    if (!edits->captureBytes || !edits->captureKeyframes || !getIsPersistant())
      return edits->syncError = kOfxStatErrUnsupported;

    const auto& value = text->currentText();
    if (value.size() > MONDRIAN_OPENFX_MAX_STRING_BYTES || value.find('\0') != std::string::npos)
      return edits->syncError = kOfxStatErrValue;
    // The OFX type is still Custom. An unanimated source replaces the whole
    // destination curve with its value, even if the destination had keys.
    return stageStaticReplacement(*edits,
        {reinterpret_cast<const unsigned char*>(value.data()), value.size()});
  }

  OfxStatus AnimatedCustomParameter::copyStaticValue(const OfxRangeD* range, std::string& value) const {
    if (restrictCopyKeys(range)) {
      int index = -1;
      auto status = getKeyIndex(range->min, 0, index);
      if (status == kOfxStatFailed) status = getKeyIndex(range->min, 1, index);
      if (status == kOfxStatOK) {
        OfxTime selected = 0;
        status = getKeyTime(index, selected);
        if (status != kOfxStatOK) return status;
        if (selected <= range->max) return kOfxStatErrUnsupported;
      } else if (status != kOfxStatFailed) {
        return status;
      }
    } else {
      unsigned count = 0;
      const auto status = getNumKeys(count);
      if (status != kOfxStatOK) return status;
      if (count) return kOfxStatErrUnsupported;
    }
    OfxBytes bytes{};
    const auto status = getAt(_effect->frameState().info.frame, bytes);
    if (status != kOfxStatOK) return status;
    return customString(bytes, value) ? kOfxStatOK : kOfxStatErrValue;
  }

  OfxStatus AnimatedCustomParameter::getAt(OfxTime time, OfxBytes& output) const {
    if (!std::isfinite(time)) return kOfxStatErrValue;
    const auto& frame = _effect->frameState();
    const auto* edits = frame.currentOverlayEdits();
    if (!frame.curveParameter(getName()) && (!edits || !edits->hasKeys(getName()))) {
      return BytesParameter::getAt(time, output);
    }
    try {
      int left = -1, right = -1;
      const auto exact = getKeyIndex(time, 0, left);
      if (exact == kOfxStatOK) return BytesParameter::getAt(time, output);
      if (exact != kOfxStatFailed) return exact;
      auto status = getKeyIndex(time, -1, left);
      if (status == kOfxStatFailed) return BytesParameter::getAt(time, output);
      if (status != kOfxStatOK) return status;
      status = getKeyIndex(time, 1, right);
      if (status == kOfxStatFailed) return BytesParameter::getAt(time, output);
      if (status != kOfxStatOK) return status;
      if (CustomInterpolationScope::contains(this)) return kOfxStatFailed;

      OfxTime times[2]{};
      status = getKeyTime(left, times[0]);
      if (status != kOfxStatOK) return status;
      status = getKeyTime(right, times[1]);
      if (status != kOfxStatOK) return status;
      if (!(times[0] < time && time < times[1])) return kOfxStatErrValue;
      const auto amount = (time - times[0]) / (times[1] - times[0]);
      if (!std::isfinite(amount) || amount < 0 || amount > 1) return kOfxStatErrValue;

      std::string values[2];
      for (int index = 0; index < 2; ++index) {
        OfxBytes bytes{};
        status = BytesParameter::getAt(times[index], bytes);
        if (status != kOfxStatOK) return status;
        if (!customString(bytes, values[index])) return kOfxStatErrValue;
      }

      namespace P = OFX::Host::Property;
      const P::PropSpec inputSpec[] = {
        {kOfxPropName, P::eString, 1, true, ""},
        {kOfxPropTime, P::eDouble, 1, true, "0"},
        {kOfxParamPropCustomValue, P::eString, 2, true, ""},
        {kOfxParamPropInterpolationTime, P::eDouble, 2, true, "0"},
        {kOfxParamPropInterpolationAmount, P::eDouble, 1, true, "0"},
        P::propSpecEnd,
      };
      const P::PropSpec outputSpec[] = {
        {kOfxParamPropCustomValue, P::eString, 0, false, ""},
        P::propSpecEnd,
      };
      P::Set arguments(inputSpec), result(outputSpec);
      // Preserve an empty result until the plugin sets the sole output value.
      result.fetchProperty(kOfxParamPropCustomValue)->setMaximumDimension(1);
      arguments.setStringProperty(kOfxPropName, getName());
      arguments.setDoubleProperty(kOfxPropTime, time);
      arguments.setDoubleProperty(kOfxParamPropInterpolationAmount, amount);
      for (int index = 0; index < 2; ++index) {
        arguments.setStringProperty(kOfxParamPropCustomValue, values[index], index);
        arguments.setDoubleProperty(kOfxParamPropInterpolationTime, times[index], index);
      }
      {
        CustomInterpolationScope readOnly(this);
        status = interpolation(_effect->getParamSetHandle(), arguments.getHandle(), result.getHandle());
      }
      if (status != kOfxStatOK) return status;
      if (result.getDimension(kOfxParamPropCustomValue) != 1) return kOfxStatErrValue;
      const auto& interpolated = result.getStringProperty(kOfxParamPropCustomValue);
      if (interpolated.size() > MONDRIAN_OPENFX_MAX_STRING_BYTES ||
          interpolated.find('\0') != std::string::npos) return kOfxStatErrValue;
      static thread_local std::string scratch;
      scratch = interpolated;
      output = {reinterpret_cast<const unsigned char*>(scratch.data()), scratch.size()};
      return kOfxStatOK;
    } catch (const std::bad_alloc&) {
      return kOfxStatErrMemory;
    } catch (...) {
      return kOfxStatFailed;
    }
  }

  OfxStatus AnimatedCustomParameter::getString(OfxTime time, const char** output) const {
    if (!output) return kOfxStatErrValue;
    try {
      OfxBytes bytes{};
      const auto status = getAt(time, bytes);
      if (status != kOfxStatOK) return status;
      static thread_local std::string result;
      if (!customString(bytes, result)) return kOfxStatErrValue;
      *output = result.c_str();
      return kOfxStatOK;
    } catch (const std::bad_alloc&) {
      return kOfxStatErrMemory;
    }
  }

  OfxStatus AnimatedCustomParameter::getV(va_list args) {
    return getString(_effect->frameState().info.frame, va_arg(args, const char**));
  }

  OfxStatus AnimatedCustomParameter::getV(OfxTime time, va_list args) {
    return getString(time, va_arg(args, const char**));
  }

  OfxStatus AnimatedCustomParameter::setString(const char* value, std::optional<OfxTime> time) {
    auto& frame = _effect->frameState();
    size_t length = 0;
    if (value) {
      while (length <= MONDRIAN_OPENFX_MAX_STRING_BYTES && value[length]) ++length;
    }
    if (!value || length > MONDRIAN_OPENFX_MAX_STRING_BYTES) {
      if (auto* edits = frame.writableBytesEdits()) edits->syncError = kOfxStatErrValue;
      return kOfxStatErrValue;
    }
    const OfxBytes bytes{reinterpret_cast<const unsigned char*>(value), length};
    if (time) return setAt(*time, bytes);
    unsigned count = 0;
    const auto status = getNumKeys(count);
    if (status != kOfxStatOK) return status;
    return count ? setAt(frame.info.frame, bytes) : set(bytes);
  }

  OfxStatus AnimatedCustomParameter::setV(va_list args) {
    return setString(va_arg(args, const char*), std::nullopt);
  }

  OfxStatus AnimatedCustomParameter::setV(OfxTime time, va_list args) {
    return setString(va_arg(args, const char*), time);
  }

  bool supportsStringWriteback(const OFX::Host::Param::Base& parameter) {
    if (parameter.getType() != kOfxParamTypeString) return false;
    const auto& mode = parameter.getProperties().getStringProperty(kOfxParamPropStringMode);
    return mode == kOfxParamStringIsSingleLine || mode == kOfxParamStringIsMultiLine ||
        mode == kOfxParamStringIsFilePath || mode == kOfxParamStringIsDirectoryPath;
  }

  StringParameter::StringParameter(FilterEffectInstance* effect,
      OFX::Host::Param::Descriptor& descriptor)
    : ParameterQueryInstance<OFX::Host::Param::StringInstance>(descriptor, effect),
      _value(descriptor.getProperties().getStringProperty(kOfxParamPropDefault)) {}

  const std::string& StringParameter::currentText() const noexcept {
    if (const auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (const auto* entry = edits->find(getName()); entry && entry->hasText()) return entry->text;
    }
    return _value;
  }

  OfxStatus StringParameter::copyFrom(const OFX::Host::Param::Instance& source,
                                      OfxTime offset, const OfxRangeD* range) {
    if (getType() != kOfxParamTypeCustom) return ParameterQueryInstance::copyFrom(source, offset, range);
    const auto& frame = _effect->frameState();
    auto* edits = frame.privateSyncEdits();
    if (!edits) edits = frame.writableOverlayEdits();
    if (!edits) return kOfxStatErrUnsupported;
    if (source.getType() != kOfxParamTypeCustom || _effect->getParam(source.getName()) != &source)
      return edits->syncError = kOfxStatErrBadHandle;
    if (!validCopyWindow(offset, range)) return edits->syncError = kOfxStatErrValue;
    if (!getIsPersistant() || !frame.constantParameter(getName()) ||
        (!frame.privateSyncEdits() && !admitsOverlayEdit(*_effect, getName(), getProperties())))
      return edits->syncError = kOfxStatErrUnsupported;
    if (&source == this) return kOfxStatOK;

    try {
      if (const auto* text = dynamic_cast<const StringParameter*>(&source)) {
        return edits->stageText(getName(), MONDRIAN_OPENFX_PARAMETER_CUSTOM, text->currentText(), _value);
      }
      if (const auto* animated = dynamic_cast<const AnimatedCustomParameter*>(&source)) {
        std::string value;
        const auto status = animated->copyStaticValue(range, value);
        if (status != kOfxStatOK) return edits->syncError = status;
        return edits->stageText(getName(), MONDRIAN_OPENFX_PARAMETER_CUSTOM, value, _value);
      }
      return edits->syncError = kOfxStatErrBadHandle;
    } catch (const std::bad_alloc&) {
      return edits->syncError = kOfxStatErrMemory;
    } catch (...) {
      return edits->syncError = kOfxStatFailed;
    }
  }

  OfxStatus StringParameter::get(std::string& value) {
    const auto& text = currentText();
    if (text.size() > MONDRIAN_OPENFX_MAX_STRING_BYTES) return kOfxStatErrValue;
    value = text;
    return kOfxStatOK;
  }
  OfxStatus StringParameter::get(OfxTime time, std::string& value) {
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    return _effect->frameState().permitsParameterTime(getName(), time)
        ? get(value) : kOfxStatErrMissingHostFeature;
  }
  OfxStatus StringParameter::set(const char* value) {
    const auto& frame = _effect->frameState();
    auto* sync = frame.privateSyncEdits();
    if (!value) {
      if (sync) sync->syncError = kOfxStatErrValue;
      return kOfxStatErrValue;
    }
    size_t length = 0;
    while (length <= MONDRIAN_OPENFX_MAX_STRING_BYTES && value[length] != '\0') { ++length; }
    if (length > MONDRIAN_OPENFX_MAX_STRING_BYTES) {
      if (sync) sync->syncError = kOfxStatErrValue;
      return kOfxStatErrValue;
    }
    if (sync) {
      const bool custom = getType() == kOfxParamTypeCustom;
      if (!getIsPersistant() || !frame.constantParameter(getName()) ||
          (!custom && (sync->privateSync != PrivateParameterSync::Persistent ||
                       !supportsStringWriteback(*this)))) {
        return sync->syncError = kOfxStatErrUnsupported;
      }
      return sync->stageText(getName(), custom ? MONDRIAN_OPENFX_PARAMETER_CUSTOM :
          MONDRIAN_OPENFX_PARAMETER_STRING, std::string_view(value, length), _value);
    }
    if (auto* edits = frame.writableOverlayEdits()) {
      if (getType() != kOfxParamTypeCustom || !getIsPersistant() ||
          !admitsOverlayEdit(*_effect, getName(), getProperties())) return kOfxStatErrUnsupported;
      return edits->stageText(getName(), MONDRIAN_OPENFX_PARAMETER_CUSTOM,
                             std::string_view(value, length), _value);
    }
    if (!frame.permitsParameterWrite(getName())) { return kOfxStatErrUnsupported; }
    _value.assign(value, length);
    return kOfxStatOK;
  }
  OfxStatus StringParameter::set(OfxTime time, const char* value) {
    if (_effect->frameState().rejectInteractiveKeyWrite()) return kOfxStatErrUnsupported;
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    return time == _effect->frameState().info.frame ? set(value) : kOfxStatErrMissingHostFeature;
  }

  template<class T, size_t N>
  T NumericTupleState<T, N>::property(const char* name, size_t index) const {
    const auto& properties = _descriptor.getProperties();
    if constexpr (std::is_same_v<T, double>) {
      return properties.getDoubleProperty(name, static_cast<int>(index));
    } else {
      return properties.getIntProperty(name, static_cast<int>(index));
    }
  }

  template<class T, size_t N>
  bool NumericTupleState<T, N>::admits(const std::array<T, N>& values) const {
    for (size_t index = 0; index < N; ++index) {
      if (!std::isfinite(values[index]) || values[index] < property(kOfxParamPropMin, index) ||
          values[index] > property(kOfxParamPropMax, index)) { return false; }
    }
    return true;
  }

  template<class T, size_t N>
  NumericTupleState<T, N>::NumericTupleState(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor)
      : _effect(effect), _descriptor(descriptor) {
    for (size_t index = 0; index < N; ++index) {
      if constexpr (std::is_same_v<T, double>) {
        _values[index] = nativeDoubleDefault(descriptor, effect->frameState().info,
                                              static_cast<int>(index));
      } else {
        _values[index] = property(kOfxParamPropDefault, index);
      }
    }
    if (!admits(_values)) { throw std::runtime_error("invalid OpenFX compound default"); }
    _defaultValues = _values;
  }

  template<class T, size_t N>
  std::array<T, N> NumericTupleState<T, N>::currentValues() const {
    if (auto* edits = _effect->frameState().currentOverlayEdits()) {
      if (auto* entry = edits->find(_descriptor.getName())) {
        std::array<T, N> values{};
        for (size_t index = 0; index < N; ++index) {
          values[index] = static_cast<T>(entry->values[index]);
        }
        return values;
      }
    }
    return _values;
  }

  template<class T, size_t N>
  OfxStatus NumericTupleState<T, N>::read(const std::array<T*, N>& outputs) const {
    const auto values = currentValues();
    for (size_t index = 0; index < N; ++index) { *outputs[index] = values[index]; }
    return kOfxStatOK;
  }

  template<class T, size_t N>
  OfxStatus NumericTupleState<T, N>::read(OfxTime time, const std::array<T*, N>& outputs) const {
    if (_effect->frameState().curveParameter(_descriptor.getName())) {
      return curveNumbers<T, N>(*_effect, _descriptor.getName(), 0, time, 0, outputs, &_descriptor.getProperties());
    }
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    if (!_effect->frameState().permitsParameterTime(_descriptor.getName(), time)) {
      return kOfxStatErrMissingHostFeature;
    }
    return read(outputs);
  }

  template<class T, size_t N>
  OfxStatus NumericTupleState<T, N>::write(const std::array<T, N>& values,
      const OFX::Host::Property::Set* interactiveProperties) {
    const auto& name = _descriptor.getName();
    const auto& frame = _effect->frameState();
    auto* sync = frame.persistentSyncEdits();
    auto* edits = frame.writableOverlayEdits();
    if (sync || edits) {
      // Edits use the parameter's declared coordinates. Only a modern
      // canonical parameter's normalised default requires projection.
      std::array<double, 4> nativeValues{};
      for (size_t index = 0; index < N; ++index) nativeValues[index] = values[index];
      const int kind = numericParameterLayout(_descriptor.getType()).kind;
      if (sync) {
        return stagePersistentValue(*sync, *_effect, _descriptor, admits(values), kind,
                                    nativeValues, values != _values);
      }
      if (!interactiveProperties ||
          !admitsOverlayEdit(*_effect, name, *interactiveProperties)) return kOfxStatErrUnsupported;
      if (!admits(values)) return kOfxStatErrValue;
      return edits->stage(name, nativeValues, kind);
    }
    if (!frame.permitsParameterWrite(name)) { return kOfxStatErrUnsupported; }
    if (!admits(values)) { return kOfxStatErrValue; }
    _values = values;
    return kOfxStatOK;
  }

  template<class T, size_t N>
  OfxStatus NumericTupleState<T, N>::write(OfxTime time, const std::array<T, N>& values) {
    if (_effect->frameState().rejectInteractiveKeyWrite()) return kOfxStatErrUnsupported;
    if (!std::isfinite(time)) { return kOfxStatErrValue; }
    if (_descriptor.getCanAnimate() && time != _effect->frameState().info.frame) {
      return kOfxStatErrMissingHostFeature;
    }
    return write(values);
  }

  template<class T, size_t N>
  OfxStatus NumericTupleState<T, N>::derive(OfxTime time, const std::array<T*, N>& outputs) const {
    if constexpr (!std::is_same_v<T, double>) {
      return kOfxStatErrUnsupported;
    } else {
      if (_effect->frameState().curveParameter(_descriptor.getName())) {
        return curveNumbers<T, N>(*_effect, _descriptor.getName(), 1, time, 0, outputs);
      }
      if (!std::isfinite(time)) { return kOfxStatErrValue; }
      if (!_effect->frameState().constantParameter(_descriptor.getName())) { return kOfxStatErrMissingHostFeature; }
      for (auto* output : outputs) { *output = 0; }
      return kOfxStatOK;
    }
  }

  template<class T, size_t N>
  OfxStatus NumericTupleState<T, N>::integrate(OfxTime start, OfxTime end, const std::array<T*, N>& outputs) const {
    if constexpr (!std::is_same_v<T, double>) {
      return kOfxStatErrUnsupported;
    } else {
      if (_effect->frameState().curveParameter(_descriptor.getName())) {
        return curveNumbers<T, N>(*_effect, _descriptor.getName(), 2, start, end, outputs);
      }
      if (!std::isfinite(start) || !std::isfinite(end)) { return kOfxStatErrValue; }
      if (start == end) {
        for (auto* output : outputs) { *output = 0; }
        return kOfxStatOK;
      }
      if (!_effect->frameState().constantParameter(_descriptor.getName())) { return kOfxStatErrMissingHostFeature; }
      const auto values = currentValues();
      std::array<T, N> result{};
      const double interval = end - start;
      for (size_t index = 0; index < N; ++index) {
        if (values[index] != 0) {
          result[index] = std::isfinite(interval) ? values[index] * interval
              : (values[index] * (end * 0.5 - start * 0.5)) * 2.0;
          if (!std::isfinite(result[index])) { return kOfxStatErrValue; }
        }
      }
      for (size_t index = 0; index < N; ++index) { *outputs[index] = result[index]; }
      return kOfxStatOK;
    }
  }

  template class NumericTupleState<double, 2>;
  template class NumericTupleState<double, 3>;
  template class NumericTupleState<double, 4>;
  template class NumericTupleState<int, 2>;
  template class NumericTupleState<int, 3>;

  //

  PushbuttonParameter::PushbuttonParameter(FilterEffectInstance* effect,
                                             const std::string& name,
                                             OFX::Host::Param::Descriptor& descriptor)
    : OFX::Host::Param::PushbuttonInstance(descriptor, effect), _effect(effect), _descriptor(descriptor)
  {
  }

}
