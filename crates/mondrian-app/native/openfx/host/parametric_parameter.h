#pragma once

#include "ofxParametricParam.h"
#include "ofxhParam.h"
#include "parametric_background.h"

#include <memory>
#include <optional>
#include <utility>
#include <vector>

// The immutable curve value and its evaluator live in Rust. These views are
// borrowed only while calling the constructor; render passes an owned handle.
struct MondrianOpenFxParametricCurves;
struct MondrianOpenFxParametricPoint { double x, y; };
struct MondrianOpenFxParametricChannel {
  const MondrianOpenFxParametricPoint* points;
  size_t count;
};

extern "C" {
  MondrianOpenFxParametricCurves* mondrian_openfx_parametric_new(
      double, double, const MondrianOpenFxParametricChannel*, size_t) noexcept;
  MondrianOpenFxParametricCurves* mondrian_openfx_parametric_clone(
      const MondrianOpenFxParametricCurves*) noexcept;
  void mondrian_openfx_parametric_free(MondrianOpenFxParametricCurves*) noexcept;
  int mondrian_openfx_parametric_matches(const MondrianOpenFxParametricCurves*,
      const MondrianOpenFxParametricCurves*, int values) noexcept;
  int mondrian_openfx_parametric_evaluate(const MondrianOpenFxParametricCurves*,
      size_t channel, double x, double*) noexcept;
  int mondrian_openfx_parametric_count(const MondrianOpenFxParametricCurves*,
      size_t channel, int*) noexcept;
  int mondrian_openfx_parametric_point(const MondrianOpenFxParametricCurves*,
      size_t channel, size_t index, double*, double*) noexcept;
  int mondrian_openfx_parametric_channel(const MondrianOpenFxParametricCurves*,
      size_t channel, MondrianOpenFxParametricChannel*) noexcept;
  int mondrian_openfx_parametric_replace_channel(const MondrianOpenFxParametricCurves*,
      size_t channel, MondrianOpenFxParametricChannel, MondrianOpenFxParametricCurves**) noexcept;
  int mondrian_openfx_parametric_copy_for_definition(const MondrianOpenFxParametricCurves* source,
      const MondrianOpenFxParametricCurves* definition, MondrianOpenFxParametricCurves**) noexcept;
  size_t mondrian_openfx_parametric_proposal_bytes(const MondrianOpenFxParametricCurves*) noexcept;
}

namespace MondrianOpenFx {
  struct FrameState;
  struct OverlayParameterEdits;
  enum class ParametricEdit { Add, Set, Delete, Clear };
  using ParametricHandle = std::unique_ptr<MondrianOpenFxParametricCurves,
      decltype(&mondrian_openfx_parametric_free)>;

  class ParametricDescriptor final : public OFX::Host::Param::Descriptor {
    // An untouched channel uses the identity. An explicitly cleared channel
    // retains an empty shape.
    std::vector<std::optional<std::vector<MondrianOpenFxParametricPoint>>> curves_;
  public:
    explicit ParametricDescriptor(const std::string& name)
        : Descriptor(kOfxParamTypeParametric, name) {}

    ParametricHandle snapshot() const;
    OfxStatus edit(ParametricEdit, int channel, int index, MondrianOpenFxParametricPoint value);
  };

  class ParametricParameter final : public OFX::Host::Param::Instance, public OFX::Host::Param::KeyframeParam {
    FrameState& frame_;
    const double tolerance_;
    ParametricHandle initial_;
    ParametricHandle authored_{nullptr, mondrian_openfx_parametric_free};
    std::unique_ptr<ParametricBackground> background_;
    const MondrianOpenFxParametricCurves* visibleCurves() const noexcept;
    OfxStatus readBoundAt(OfxTime, const MondrianOpenFxParametricCurves*&) const noexcept;
    OfxStatus readBase(const MondrianOpenFxParametricCurves*&) const noexcept;
    OfxStatus readKeyAt(OfxTime, const MondrianOpenFxParametricCurves*&) const noexcept;
    OfxStatus mergedKeyTimes(std::vector<OfxTime>&) const;
    OverlayParameterEdits* writableDraft(bool keyframes) const;
    OfxStatus retainSampleAndClear(OverlayParameterEdits&) const;
    OfxStatus editTimelineControls(OverlayParameterEdits&, ParametricEdit, int channel, int index) const;
  public:
    ParametricParameter(ParametricDescriptor&, OFX::Host::Param::SetInstance*, FrameState&);
    const MondrianOpenFxParametricCurves* curves() const noexcept {
      return authored_ ? authored_.get() : initial_.get();
    }
    const MondrianOpenFxParametricCurves* defaults() const noexcept { return initial_.get(); }
    OfxStatus readAt(OfxTime, const MondrianOpenFxParametricCurves*&) const noexcept;
    OfxStatus getNumKeys(unsigned int&) const override;
    OfxStatus getKeyTime(int, OfxTime&) const override;
    OfxStatus getKeyIndex(OfxTime, int, int&) const override;
    OfxStatus deleteKey(OfxTime) override;
    OfxStatus deleteAllKeys() override;
    OfxStatus copyFrom(const OFX::Host::Param::Instance&, OfxTime, const OfxRangeD*) override;
    OfxStatus edit(ParametricEdit, int channel, int index, OfxTime, MondrianOpenFxParametricPoint,
                   bool addAnimationKey) noexcept;
    void set(ParametricHandle value) noexcept { authored_ = std::move(value); }
    OfxStatus drawBackground(const ParametricBackgroundView&, std::uint8_t*, std::size_t, bool&);
    void closeBackground() noexcept { background_.reset(); }
  };

  const OfxParametricParameterSuiteV1* parametricSuite(int version) noexcept;
}
