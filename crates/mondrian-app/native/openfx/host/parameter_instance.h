// Copyright OpenFX and contributors to the OpenFX project.
// SPDX-License-Identifier: BSD-3-Clause
#ifndef HOST_DEMO_PARAM_INSTANCE_H
#define HOST_DEMO_PARAM_INSTANCE_H

#include <array>
#include <atomic>
#include <string_view>
#include <vector>

namespace MondrianOpenFx {

  enum class DoubleInterpretation : int {
    Unsupported = -2,
    NotDouble = -1,
    Plain,
    Scale,
    Angle,
    Xy,
    XyAbsolute,
    X,
    XAbsolute,
    Y,
    YAbsolute,
    Time,
    AbsoluteTime,
    NormalisedX,
    NormalisedXAbsolute,
    NormalisedY,
    NormalisedYAbsolute,
    NormalisedXy,
    NormalisedXyAbsolute,
  };

  DoubleInterpretation doubleInterpretation(const OFX::Host::Param::Base& parameter);
  int spatialDefaultCoordinates(const OFX::Host::Param::Base& parameter);

  bool supportsStringWriteback(const OFX::Host::Param::Base& parameter);

  // Read-only key queries share the same binding authority as value queries.
  template<class SdkInstance>
  class ParameterQueryInstance : public SdkInstance {
  protected:
    FilterEffectInstance* _effect;
  public:
    ParameterQueryInstance(OFX::Host::Param::Descriptor& descriptor, FilterEffectInstance* effect)
        : SdkInstance(descriptor, effect), _effect(effect) {}
    ParameterQueryInstance(OFX::Host::Param::Descriptor& descriptor, FilterEffectInstance& effect)
        : SdkInstance(descriptor, effect), _effect(&effect) {}
    ParameterQueryInstance(OFX::Host::Param::Descriptor& descriptor, FilterEffectInstance& effect,
                           const std::shared_ptr<OFX::Host::Param::BytesStorageBudget>& budget)
        : SdkInstance(descriptor, effect, budget), _effect(&effect) {}
    void setEnabled() override {
      _effect->frameState().parameterEnabledChanged.store(true, std::memory_order_relaxed);
    }
    OfxStatus getNumKeys(unsigned int& count) const override {
      return parameterKeyCount(_effect->frameState(), this->getName(), count);
    }
    OfxStatus getKeyTime(int index, OfxTime& time) const override {
      return parameterKeyTime(_effect->frameState(), this->getName(), index, time);
    }
    OfxStatus getKeyIndex(OfxTime time, int direction, int& index) const override {
      return parameterKeyIndex(_effect->frameState(), this->getName(), time, direction, index);
    }
    OfxStatus deleteKey(OfxTime time) override {
      return (_effect->frameState().rejectInteractiveKeyWrite() ||
              _effect->hostControlsParameter(this->getName())) ? kOfxStatErrUnsupported
          : SdkInstance::deleteKey(time);
    }
    OfxStatus deleteAllKeys() override {
      return (_effect->frameState().rejectInteractiveKeyWrite() ||
              _effect->hostControlsParameter(this->getName())) ? kOfxStatErrUnsupported
          : SdkInstance::deleteAllKeys();
    }
    OfxStatus copyFrom(const OFX::Host::Param::Instance& source, OfxTime offset,
                      const OfxRangeD* range) override {
      return (_effect->frameState().rejectInteractiveKeyWrite() ||
              _effect->hostControlsParameter(this->getName())) ? kOfxStatErrUnsupported
          : SdkInstance::copyFrom(source, offset, range);
    }
  };

  class GroupParameter final : public OFX::Host::Param::GroupInstance {
    FilterEffectInstance& _effect;
  public:
    GroupParameter(FilterEffectInstance& effect, OFX::Host::Param::Descriptor& descriptor)
        : OFX::Host::Param::GroupInstance(descriptor, &effect), _effect(effect) {}

    void setEnabled() override {
      _effect.frameState().parameterEnabledChanged.store(true, std::memory_order_relaxed);
    }
    void setSecret() override {
      _effect.frameState().groupSecretChanged.store(true, std::memory_order_relaxed);
    }
  };

  class BytesParameter : public ParameterQueryInstance<OFX::Host::Param::BytesInstance> {
    bool permitsBytesWrite() const override;
    OfxStatus stagedKeyTimes(std::vector<OfxTime>& times) const;
    OfxStatus replaceFrom(const BytesParameter&, OfxTime, const OfxRangeD*, bool clear);

  protected:
    BytesParameter(FilterEffectInstance&, OFX::Host::Param::Descriptor&,
                   const std::shared_ptr<OFX::Host::Param::BytesStorageBudget>&);
    virtual OfxStatus getAt(OfxTime time, OfxBytes& output) const;
    OfxStatus setAt(OfxTime time, const OfxBytes& source);
    OfxStatus stageStaticReplacement(OverlayParameterEdits& edits, const OfxBytes& source);

  public:
    BytesParameter(FilterEffectInstance& effect, OFX::Host::Param::Descriptor& descriptor);
    OfxStatus getV(va_list args) override;
    OfxStatus getV(OfxTime time, va_list args) override;
    OfxStatus setV(OfxTime time, va_list args) override;
    OfxStatus getNumKeys(unsigned int& count) const override;
    OfxStatus getKeyTime(int index, OfxTime& time) const override;
    OfxStatus getKeyIndex(OfxTime time, int direction, int& index) const override;
    OfxStatus deleteKey(OfxTime time) override;
    OfxStatus deleteAllKeys() override;
    OfxStatus copyFrom(const OFX::Host::Param::Instance&, OfxTime, const OfxRangeD*) override;
    OfxBytes value() const noexcept override;
    OfxStatus set(const OfxBytes& source) override;
  };

  class AnimatedCustomParameter final : public BytesParameter {
    friend class StringParameter;
    OfxCustomParamInterpFuncV1* const interpolation;
    OfxStatus copyStaticValue(const OfxRangeD* range, std::string& value) const;
    OfxStatus getAt(OfxTime time, OfxBytes& output) const override;
    OfxStatus getString(OfxTime time, const char** output) const;
    OfxStatus setString(const char* value, std::optional<OfxTime> time);

  public:
    AnimatedCustomParameter(FilterEffectInstance&, OFX::Host::Param::Descriptor&,
                            const std::shared_ptr<OFX::Host::Param::BytesStorageBudget>&);
    OfxStatus copyFrom(const OFX::Host::Param::Instance&, OfxTime, const OfxRangeD*) override;
    OfxStatus getV(va_list args) override;
    OfxStatus getV(OfxTime time, va_list args) override;
    OfxStatus setV(va_list args) override;
    OfxStatus setV(OfxTime time, va_list args) override;
  };

  class PushbuttonParameter : public OFX::Host::Param::PushbuttonInstance {
  protected:
    FilterEffectInstance*   _effect;
    OFX::Host::Param::Descriptor& _descriptor;
  public:
    PushbuttonParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
  };

  class IntegerParameter : public ParameterQueryInstance<OFX::Host::Param::IntegerInstance> {
  protected:
    OFX::Host::Param::Descriptor& _descriptor;
    int _value;
  public:
    IntegerParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
    OfxStatus get(int&) override;
    OfxStatus get(OfxTime time, int&) override;
    OfxStatus set(int) override;
    OfxStatus set(OfxTime time, int) override;
  };

  class DoubleParameter : public ParameterQueryInstance<OFX::Host::Param::DoubleInstance> {
  protected:
    OFX::Host::Param::Descriptor& _descriptor;
    const double _defaultValue;
    const bool _usesProjectDefault;
    double _value;
  public:
    double defaultValue() const;
    DoubleParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
    void notify(const std::string& name, bool single, int indexOrCount) override;
    OfxStatus get(double&) override;
    OfxStatus get(OfxTime time, double&) override;
    OfxStatus set(double) override;
    OfxStatus set(OfxTime time, double) override;
    OfxStatus derive(OfxTime time, double&) override;
    OfxStatus integrate(OfxTime time1, OfxTime time2, double&) override;
  };

  class BooleanParameter : public ParameterQueryInstance<OFX::Host::Param::BooleanInstance> {
  protected:
    OFX::Host::Param::Descriptor& _descriptor;
    bool _value;
  public:
    BooleanParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
    OfxStatus get(bool&) override;
    OfxStatus get(OfxTime time, bool&) override;
    OfxStatus set(bool) override;
    OfxStatus set(OfxTime time, bool) override;
  };

  class ChoiceParameter : public ParameterQueryInstance<OFX::Host::Param::ChoiceInstance> {
    std::atomic<bool> _presentationChanged{false};
    std::atomic<int> _optionCount;
  protected:
    int _value;
  public:
    // Only host assignment compares an old index which a menu may have removed.
    int currentOrdinal() const { return _value; }
    bool admitsOrdinal(int value) const;
    void notify(const std::string& name, bool single, int indexOrCount) override;
    bool presentationChanged() const { return _presentationChanged.load(std::memory_order_relaxed); }
    void setOption(int index) override;
    ChoiceParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
    OfxStatus get(int&) override;
    OfxStatus get(OfxTime time, int&) override;
    OfxStatus set(int) override;
    OfxStatus set(OfxTime time, int) override;
  };

  class StrChoiceParameter : public ParameterQueryInstance<OFX::Host::Param::StringInstance> {
    std::string _value;
    std::atomic<bool> _presentationChanged{false};
  public:
    // Host assignment compares the old key even if the latest option list
    // has removed it. Plugin queries still validate membership.
    std::string_view currentKey() const;
    bool admitsKey(std::string_view value) const;
    void notify(const std::string& name, bool single, int indexOrCount) override;
    bool presentationChanged() const { return _presentationChanged.load(std::memory_order_relaxed); }
    StrChoiceParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
    OfxStatus get(std::string&) override;
    OfxStatus get(OfxTime time, std::string&) override;
    OfxStatus set(const char*) override;
    OfxStatus set(OfxTime time, const char*) override;
  };

  class StringParameter : public ParameterQueryInstance<OFX::Host::Param::StringInstance> {
    friend class AnimatedCustomParameter;
    std::string _value;
    const std::string& currentText() const noexcept;
  public:
    StringParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
    OfxStatus copyFrom(const OFX::Host::Param::Instance&, OfxTime, const OfxRangeD*) override;
    OfxStatus get(std::string&) override;
    OfxStatus get(OfxTime time, std::string&) override;
    OfxStatus set(const char*) override;
    OfxStatus set(OfxTime time, const char*) override;
  };

  struct NumericParameterLayout { int kind; int dimensions; bool integer; };
  NumericParameterLayout numericParameterLayout(const std::string& type);

  // Bounded execution snapshot for one atomic SDK parameter.
  template<class T, size_t N>
  class NumericTupleState {
    FilterEffectInstance* _effect;
    OFX::Host::Param::Descriptor& _descriptor;
    std::array<T, N> _values;
    std::array<T, N> _defaultValues;
    T property(const char* name, size_t index) const;
    bool admits(const std::array<T, N>& values) const;
    std::array<T, N> currentValues() const;
  public:
    NumericTupleState(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor);
    const std::array<T, N>& defaults() const { return _defaultValues; }
    OfxStatus read(const std::array<T*, N>& outputs) const;
    OfxStatus read(OfxTime time, const std::array<T*, N>& outputs) const;
    OfxStatus write(const std::array<T, N>& values,
                    const OFX::Host::Property::Set* interactiveProperties = nullptr);
    OfxStatus write(OfxTime time, const std::array<T, N>& values);
    OfxStatus derive(OfxTime time, const std::array<T*, N>& outputs) const;
    OfxStatus integrate(OfxTime start, OfxTime end, const std::array<T*, N>& outputs) const;
  };

  template<class SdkInstance, class T, size_t N> class NumericTupleParameter;

  template<class SdkInstance, class T>
  class NumericTupleParameter<SdkInstance, T, 2> : public ParameterQueryInstance<SdkInstance> {
    NumericTupleState<T, 2> _value;
  public:
    NumericTupleParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor)
        : ParameterQueryInstance<SdkInstance>(descriptor, effect), _value(effect, descriptor) {}
    const std::array<T, 2>& defaults() const { return _value.defaults(); }
    OfxStatus get(T& x, T& y) override { return _value.read({&x, &y}); }
    OfxStatus get(OfxTime time, T& x, T& y) override { return _value.read(time, {&x, &y}); }
    OfxStatus set(T x, T y) override {
      return _value.write({x, y}, &this->getProperties());
    }
    OfxStatus set(OfxTime time, T x, T y) override { return _value.write(time, {x, y}); }
    OfxStatus derive(OfxTime time, T& x, T& y) override { return _value.derive(time, {&x, &y}); }
    OfxStatus integrate(OfxTime start, OfxTime end, T& x, T& y) override {
      return _value.integrate(start, end, {&x, &y});
    }
  };

  template<class SdkInstance, class T>
  class NumericTupleParameter<SdkInstance, T, 3> : public ParameterQueryInstance<SdkInstance> {
    NumericTupleState<T, 3> _value;
  public:
    NumericTupleParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor)
        : ParameterQueryInstance<SdkInstance>(descriptor, effect), _value(effect, descriptor) {}
    OfxStatus get(T& x, T& y, T& z) override { return _value.read({&x, &y, &z}); }
    OfxStatus get(OfxTime time, T& x, T& y, T& z) override { return _value.read(time, {&x, &y, &z}); }
    OfxStatus set(T x, T y, T z) override { return _value.write({x, y, z}, &this->getProperties()); }
    OfxStatus set(OfxTime time, T x, T y, T z) override { return _value.write(time, {x, y, z}); }
    OfxStatus derive(OfxTime time, T& x, T& y, T& z) override { return _value.derive(time, {&x, &y, &z}); }
    OfxStatus integrate(OfxTime start, OfxTime end, T& x, T& y, T& z) override {
      return _value.integrate(start, end, {&x, &y, &z});
    }
  };

  template<class SdkInstance, class T>
  class NumericTupleParameter<SdkInstance, T, 4> : public ParameterQueryInstance<SdkInstance> {
    NumericTupleState<T, 4> _value;
  public:
    NumericTupleParameter(FilterEffectInstance* effect, OFX::Host::Param::Descriptor& descriptor)
        : ParameterQueryInstance<SdkInstance>(descriptor, effect), _value(effect, descriptor) {}
    OfxStatus get(T& x, T& y, T& z, T& w) override { return _value.read({&x, &y, &z, &w}); }
    OfxStatus get(OfxTime time, T& x, T& y, T& z, T& w) override { return _value.read(time, {&x, &y, &z, &w}); }
    OfxStatus set(T x, T y, T z, T w) override { return _value.write({x, y, z, w}, &this->getProperties()); }
    OfxStatus set(OfxTime time, T x, T y, T z, T w) override { return _value.write(time, {x, y, z, w}); }
    OfxStatus derive(OfxTime time, T& x, T& y, T& z, T& w) override { return _value.derive(time, {&x, &y, &z, &w}); }
    OfxStatus integrate(OfxTime start, OfxTime end, T& x, T& y, T& z, T& w) override {
      return _value.integrate(start, end, {&x, &y, &z, &w});
    }
  };


}

#endif // HOST_DEMO_PARAM_INSTANCE_H
