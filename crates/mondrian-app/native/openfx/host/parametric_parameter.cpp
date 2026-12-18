#include "parametric_parameter.h"
#include "frame_state.h"
#include "ofxhImageEffect.h"

#include <algorithm>
#include <array>
#include <cmath>
#include <iterator>
#include <new>

namespace MondrianOpenFx {
namespace {
// The retained request already has a 2 MiB bound. Bound native descriptor
// construction as well, before a malformed definition can cross that boundary.
constexpr int maxChannels = 256;
constexpr size_t maxControls = 16384;

struct Definition {
  int channels;
  double min, max;
  explicit Definition(const ParametricDescriptor& desc)
      : channels(desc.getProperties().getIntProperty(kOfxParamPropParametricDimension)),
        min(desc.getProperties().getDoubleProperty(kOfxParamPropParametricRange, 0)),
        max(desc.getProperties().getDoubleProperty(kOfxParamPropParametricRange, 1)) {
    if (channels < 1 || channels > maxChannels || !(max > min) || !std::isfinite(max - min)) {
      throw OFX::Host::Property::Exception(kOfxStatErrValue);
    }
  }
  std::array<MondrianOpenFxParametricPoint, 2> identity() const {
    return {{{min, min}, {max, max}}};
  }
  double tolerance() const noexcept { return (max - min) * 1e-9; }
};

template<class Action>
OfxStatus checked(Action&& action) noexcept {
  try {
    return action();
  } catch (const OFX::Host::Property::Exception& error) {
    return error.getStatus();
  } catch (const std::bad_alloc&) {
    return kOfxStatErrMemory;
  } catch (...) {
    return kOfxStatFailed;
  }
}

template<class Read>
OfxStatus readCurve(OfxParamHandle handle, int channel, double time, Read&& read) noexcept {
  if (!handle) return kOfxStatErrBadHandle;
  if (channel < 0) return kOfxStatErrBadIndex;
  if (!std::isfinite(time)) return kOfxStatErrValue;
  // Handle layout and lifetime follow the existing Parameter suite. The
  // supervised process contains any plug-in which violates that ABI.
  auto* base = reinterpret_cast<OFX::Host::Param::Base*>(handle);
  if (auto* instance = dynamic_cast<const ParametricParameter*>(base)) {
    const MondrianOpenFxParametricCurves* curves = nullptr;
    const auto status = instance->readAt(time, curves);
    return status == kOfxStatOK ? read(curves, static_cast<size_t>(channel)) : status;
  }
  if (auto* descriptor = dynamic_cast<const ParametricDescriptor*>(base)) {
    return checked([&]() -> OfxStatus {
      const auto snapshot = descriptor->snapshot();
      return read(snapshot.get(), static_cast<size_t>(channel));
    });
  }
  return kOfxStatErrBadHandle;
}

OfxStatus value(OfxParamHandle handle, int channel, OfxTime time, double x, double* out) noexcept {
  if (!out || !std::isfinite(x)) return kOfxStatErrValue;
  return readCurve(handle, channel, time, [&](const auto* curves, size_t index) {
    return mondrian_openfx_parametric_evaluate(curves, index, x, out);
  });
}

OfxStatus count(OfxParamHandle handle, int channel, double time, int* out) noexcept {
  if (!out) return kOfxStatErrValue;
  return readCurve(handle, channel, time, [&](const auto* curves, size_t index) {
    return mondrian_openfx_parametric_count(curves, index, out);
  });
}

OfxStatus point(OfxParamHandle handle, int channel, double time, int index, double* x, double* y) noexcept {
  if (!x || !y) return kOfxStatErrValue;
  if (index < 0) return kOfxStatErrBadIndex;
  return readCurve(handle, channel, time, [&](const auto* curves, size_t dimension) {
    return mondrian_openfx_parametric_point(curves, dimension, static_cast<size_t>(index), x, y);
  });
}

OfxStatus edit(OfxParamHandle handle, ParametricEdit op, int channel, int index,
               double time, MondrianOpenFxParametricPoint value,
               bool addAnimationKey = false) noexcept {
  if (!handle) return kOfxStatErrBadHandle;
  auto* base = reinterpret_cast<OFX::Host::Param::Base*>(handle);
  if (auto* descriptor = dynamic_cast<ParametricDescriptor*>(base)) {
    if (!std::isfinite(time)) return kOfxStatErrValue;
    return checked([&] { return descriptor->edit(op, channel, index, value); });
  }
  if (auto* instance = dynamic_cast<ParametricParameter*>(base)) {
    return instance->edit(op, channel, index, time, value, addAnimationKey);
  }
  return kOfxStatErrBadHandle;
}

OfxStatus setPoint(OfxParamHandle handle, int channel, double time, int index,
                   double x, double y, bool addAnimationKey) noexcept {
  return edit(handle, ParametricEdit::Set, channel, index, time, {x, y}, addAnimationKey);
}
OfxStatus addPoint(OfxParamHandle handle, int channel, double time, double x, double y,
                   bool addAnimationKey) noexcept {
  return edit(handle, ParametricEdit::Add, channel, 0, time, {x, y}, addAnimationKey);
}
OfxStatus deletePoint(OfxParamHandle handle, int channel, int index) noexcept {
  return edit(handle, ParametricEdit::Delete, channel, index, 0, {});
}
OfxStatus clearCurve(OfxParamHandle handle, int channel) noexcept {
  return edit(handle, ParametricEdit::Clear, channel, 0, 0, {});
}

// OpenFX's close-key replacement policy applies equally to descriptor
// defaults and transactional instance edits. Author-side coordinates remain
// exact and use the domain's own point operation.
OfxStatus editControls(std::vector<MondrianOpenFxParametricPoint>& current, ParametricEdit op,
                       int index, MondrianOpenFxParametricPoint value, double tolerance) {
  if (!std::isfinite(value.x) || !std::isfinite(value.y)) return kOfxStatErrValue;
  if (op == ParametricEdit::Clear) {
    current.clear();
    return kOfxStatOK;
  }
  if (op == ParametricEdit::Set || op == ParametricEdit::Delete) {
    if (index < 0 || static_cast<size_t>(index) >= current.size()) return kOfxStatErrBadIndex;
    current.erase(current.begin() + index);
  }
  if (op == ParametricEdit::Delete) return kOfxStatOK;

  auto where = std::lower_bound(current.begin(), current.end(), value.x,
      [](const auto& point, double x) { return point.x < x; });
  if (where != current.begin() &&
      (where == current.end() || value.x - (where - 1)->x <= where->x - value.x) &&
      value.x - (where - 1)->x <= tolerance) {
    --where;
  }
  if (where != current.end() && std::abs(where->x - value.x) <= tolerance) {
    if (op == ParametricEdit::Set) return kOfxStatErrValue;
    *where = value;
  } else {
    current.insert(where, value);
  }
  return kOfxStatOK;
}

OfxStatus editShape(const MondrianOpenFxParametricCurves* before, ParametricEdit op,
    int channel, int index, MondrianOpenFxParametricPoint value, double tolerance, ParametricHandle& shape) {
  MondrianOpenFxParametricChannel view{};
  const auto read = mondrian_openfx_parametric_channel(before, channel, &view);
  if (read != kOfxStatOK) return read;
  std::vector<MondrianOpenFxParametricPoint> points;
  if (view.count && op != ParametricEdit::Clear) points.assign(view.points, view.points + view.count);
  const auto changed = editControls(points, op, index, value, tolerance);
  if (changed != kOfxStatOK) return changed;
  MondrianOpenFxParametricCurves* after = nullptr;
  const auto status = mondrian_openfx_parametric_replace_channel(before, channel,
      {points.data(), points.size()}, &after);
  if (status == kOfxStatOK) shape.reset(after);
  return status;
}
}

ParametricHandle ParametricDescriptor::snapshot() const {
  const Definition definition(*this);
  const auto defaultPoints = definition.identity();
  std::vector<MondrianOpenFxParametricChannel> channels(definition.channels);
  for (size_t index = 0; index < channels.size(); ++index) {
    channels[index] = index < curves_.size() && curves_[index]
        ? MondrianOpenFxParametricChannel{curves_[index]->data(), curves_[index]->size()}
        : MondrianOpenFxParametricChannel{defaultPoints.data(), defaultPoints.size()};
  }
  for (size_t index = channels.size(); index < curves_.size(); ++index) {
    if (curves_[index]) throw OFX::Host::Property::Exception(kOfxStatErrBadIndex);
  }
  ParametricHandle result(mondrian_openfx_parametric_new(
      definition.min, definition.max, channels.data(), channels.size()), mondrian_openfx_parametric_free);
  if (!result) throw OFX::Host::Property::Exception(kOfxStatErrValue);
  return result;
}

OfxStatus ParametricDescriptor::edit(ParametricEdit op, int channel, int index,
                                     MondrianOpenFxParametricPoint value) {
  const Definition definition(*this);
  if (channel < 0 || channel >= definition.channels) return kOfxStatErrBadIndex;
  const auto range = definition.identity();
  const size_t dimension = static_cast<size_t>(channel);
  auto current = dimension < curves_.size() && curves_[dimension] ? *curves_[dimension]
      : std::vector<MondrianOpenFxParametricPoint>(range.begin(), range.end());
  const auto status = editControls(current, op, index, value, definition.tolerance());
  if (status != kOfxStatOK) return status;
  size_t total = current.size();
  for (size_t i = 0; i < static_cast<size_t>(definition.channels); ++i) {
    if (i != dimension) total += i < curves_.size() && curves_[i] ? curves_[i]->size() : range.size();
  }
  if (total > maxControls) return kOfxStatErrMemory;
  if (curves_.size() <= dimension) curves_.resize(dimension + 1);
  curves_[dimension] = std::move(current);
  return kOfxStatOK;
}

ParametricParameter::ParametricParameter(ParametricDescriptor& desc,
    OFX::Host::Param::SetInstance* owner, FrameState& frame)
    : Instance(desc, owner), frame_(frame), tolerance_(Definition(desc).tolerance()), initial_(desc.snapshot()) {}

const MondrianOpenFxParametricCurves* ParametricParameter::visibleCurves() const noexcept {
  if (const auto* draft = frame_.currentOverlayEdits()) {
    if (const auto* edit = draft->find(getName()); edit && edit->parametric) {
      return edit->parametric.get();
    }
  }
  return curves();
}

OfxStatus ParametricParameter::readAt(
    OfxTime time, const MondrianOpenFxParametricCurves*& value) const noexcept {
  if (const auto* draft = frame_.currentOverlayEdits(); draft && draft->hasKeys(getName())) {
    if (const auto* replacement = draft->find(getName()); replacement && replacement->replacesCurve) {
      const auto& keys = replacement->parametricReplacement;
      const auto upper = std::upper_bound(keys.begin(), keys.end(), time,
          [](OfxTime frame, const auto& key) { return frame < key.time; });
      value = keys.empty() ? replacement->parametric.get() :
          (upper == keys.begin() ? keys.front() : *std::prev(upper)).value.get();
      return kOfxStatOK;
    }
    // The normal Render path borrows its frozen snapshot directly. Only the
    // mutable callback resolves held values over the provisional key table.
    std::vector<OfxTime> times;
    const auto status = mergedKeyTimes(times);
    if (status != kOfxStatOK) return status;
    if (times.empty()) return kOfxStatErrValue;
    const auto upper = std::upper_bound(times.begin(), times.end(), time);
    const auto selected = upper == times.begin() ? times.front() : *std::prev(upper);
    return readKeyAt(selected, value);
  }
  if (frame_.constantParameter(getName())) {
    value = visibleCurves();
    return kOfxStatOK;
  }
  return readBoundAt(time, value);
}

OfxStatus ParametricParameter::readBoundAt(
    OfxTime time, const MondrianOpenFxParametricCurves*& value) const noexcept {
  if (frame_.permitsParameterTime(getName(), time)) {
    value = curves();
    return kOfxStatOK;
  }
  MondrianOpenFxQueryResult result{};
  const auto status = frame_.queryParameter(getName(), 0, time, 0, 0, 0, result);
  if (status != kOfxStatOK) return status;
  if (!result.parametric_value) return kOfxStatErrValue;
  value = result.parametric_value;
  return kOfxStatOK;
}

OfxStatus ParametricParameter::readBase(const MondrianOpenFxParametricCurves*& value) const noexcept {
  if (const auto* edits = frame_.currentOverlayEdits()) {
    if (const auto* base = edits->find(getName()); base && base->parametric) {
      value = base->parametric.get();
      return kOfxStatOK;
    }
  }
  if (frame_.constantParameter(getName())) {
    value = curves();
    return kOfxStatOK;
  }
  MondrianOpenFxQueryResult result{};
  const auto status = frame_.queryParameter(getName(), kParametricBaseQuery, 0, 0, 0, 0, result);
  if (status != kOfxStatOK) return status;
  if (!result.parametric_value) return kOfxStatErrValue;
  value = result.parametric_value;
  return kOfxStatOK;
}

OfxStatus ParametricParameter::readKeyAt(
    OfxTime time, const MondrianOpenFxParametricCurves*& value) const noexcept {
  if (const auto* edits = frame_.currentOverlayEdits()) {
    if (const auto* replacement = edits->find(getName()); replacement && replacement->replacesCurve) {
      const auto& keys = replacement->parametricReplacement;
      const auto key = std::lower_bound(keys.begin(), keys.end(), time,
          [](const auto& item, OfxTime frame) { return item.time < frame; });
      if (key == keys.end() || key->time != time) return kOfxStatErrBadIndex;
      value = key->value.get();
      return kOfxStatOK;
    }
    if (const auto* pending = edits->find(getName(), time); pending && pending->parametric) {
      value = pending->parametric.get();
      return kOfxStatOK;
    }
  }
  // Only callers which already resolved membership may fall through.
  return readBoundAt(time, value);
}

OfxStatus ParametricParameter::mergedKeyTimes(std::vector<OfxTime>& times) const {
  return checked([&]() -> OfxStatus {
    const auto* draft = frame_.currentOverlayEdits();
    if (draft) {
      if (const auto* replacement = draft->find(getName()); replacement && replacement->replacesCurve) {
        times.reserve(replacement->parametricReplacement.size());
        for (const auto& key : replacement->parametricReplacement) times.push_back(key.time);
        return kOfxStatOK;
      }
    }
    unsigned int count = 0;
    auto status = parameterKeyCount(frame_, getName(), count);
    if (status != kOfxStatOK) return status;
    times.reserve(count + (draft ? draft->count : 0));
    for (unsigned int i = 0; i < count; ++i) {
      OfxTime time = 0;
      status = parameterKeyTime(frame_, getName(), static_cast<int>(i), time);
      if (status != kOfxStatOK) return status;
      const auto* pending = draft ? draft->find(getName(), time) : nullptr;
      if (!pending || !pending->removesKey) times.push_back(time);
    }
    if (!draft) return kOfxStatOK;
    for (size_t i = 0; i < draft->count; ++i) {
      const auto& entry = draft->entries[i];
      if (*entry.name == getName() && entry.keyTime && !entry.removesKey) times.push_back(*entry.keyTime);
    }
    std::sort(times.begin(), times.end());
    times.erase(std::unique(times.begin(), times.end()), times.end());
    return kOfxStatOK;
  });
}

OfxStatus ParametricParameter::getNumKeys(unsigned int& count) const {
  const auto* draft = frame_.currentOverlayEdits();
  if (!draft || !draft->hasKeys(getName())) return parameterKeyCount(frame_, getName(), count);
  std::vector<OfxTime> times;
  const auto status = mergedKeyTimes(times);
  if (status == kOfxStatOK) count = static_cast<unsigned int>(times.size());
  return status;
}

OfxStatus ParametricParameter::getKeyTime(int index, OfxTime& time) const {
  const auto* draft = frame_.currentOverlayEdits();
  if (!draft || !draft->hasKeys(getName())) return parameterKeyTime(frame_, getName(), index, time);
  std::vector<OfxTime> times;
  const auto status = mergedKeyTimes(times);
  if (status != kOfxStatOK) return status;
  if (index < 0 || static_cast<size_t>(index) >= times.size()) return kOfxStatErrBadIndex;
  time = times[index];
  return kOfxStatOK;
}

OverlayParameterEdits* ParametricParameter::writableDraft(bool keyframes) const {
  auto* privateEdits = frame_.privateSyncEdits();
  auto* edits = privateEdits ? privateEdits : frame_.writableOverlayEdits();
  if (!edits) return nullptr;
  const auto status = checked([&] {
    return edits->captureParametric && getIsPersistant() &&
        (frame_.curveParameter(getName()) || frame_.constantParameter(getName())) &&
        (!keyframes || edits->permitsParametricKeyframes()) &&
        (privateEdits ? privateEdits->privateSync == PrivateParameterSync::Persistent :
                        (getEnabled() && !getSecret())) ? kOfxStatOK : kOfxStatErrUnsupported;
  });
  if (status != kOfxStatOK) {
    edits->syncError = status;
    return nullptr;
  }
  return edits;
}

OfxStatus ParametricParameter::retainSampleAndClear(OverlayParameterEdits& edits) const {
  const MondrianOpenFxParametricCurves* sample = nullptr;
  const auto status = readAt(frame_.info.frame, sample);
  if (status != kOfxStatOK) return edits.syncError = status;
  ParametricHandle base(mondrian_openfx_parametric_clone(sample), mondrian_openfx_parametric_free);
  if (!base) return edits.syncError = kOfxStatErrMemory;
  return edits.replaceParametric(getName(), std::move(base), {});
}

OfxStatus ParametricParameter::deleteKey(OfxTime time) {
  auto* edits = writableDraft(true);
  if (!edits) return kOfxStatErrUnsupported;
  if (!std::isfinite(time)) return edits->syncError = kOfxStatErrValue;
  int index = -1;
  const auto found = getKeyIndex(time, 0, index);
  if (found == kOfxStatFailed) return kOfxStatErrBadIndex;
  if (found != kOfxStatOK) return edits->syncError = found;
  unsigned int count = 0;
  const auto counted = getNumKeys(count);
  if (counted != kOfxStatOK) return edits->syncError = counted;
  const auto* replacement = edits->replacementFor(getName());
  if (count == 1 && (replacement || frame_.curveParameter(getName())))
    return retainSampleAndClear(*edits);
  int committed = -1;
  const auto bound = parameterKeyIndex(frame_, getName(), time, 0, committed);
  if (bound != kOfxStatOK && bound != kOfxStatFailed) return edits->syncError = bound;
  return edits->stageParametric(getName(), time, {nullptr, mondrian_openfx_parametric_free},
                               nullptr, bound == kOfxStatOK);
}

OfxStatus ParametricParameter::deleteAllKeys() {
  auto* edits = writableDraft(true);
  if (!edits) return kOfxStatErrUnsupported;
  unsigned int count = 0;
  const auto status = getNumKeys(count);
  if (status != kOfxStatOK) return edits->syncError = status;
  return count ? retainSampleAndClear(*edits) : kOfxStatOK;
}

OfxStatus ParametricParameter::copyFrom(const OFX::Host::Param::Instance& source,
                                        OfxTime offset, const OfxRangeD* range) {
  auto* edits = writableDraft(true);
  if (!edits) return kOfxStatErrUnsupported;
  const auto* other = dynamic_cast<const ParametricParameter*>(&source);
  if (!other || &other->frame_ != &frame_) return edits->syncError = kOfxStatErrBadHandle;
  const auto status = checked([&]() -> OfxStatus {
    if (!std::isfinite(offset) || (range && (!std::isfinite(range->min) ||
        !std::isfinite(range->max) || range->min > range->max)))
      return kOfxStatErrValue;
    const bool all = !range || (range->min == 0 && range->max == 0);
    if (other == this && offset == 0 && all) return kOfxStatOK;
    const MondrianOpenFxParametricCurves* sample = nullptr;
    auto result = other->readAt(frame_.info.frame, sample);
    if (result != kOfxStatOK) return result;
    auto remaining = edits->parametricReplacementLimit(getName());
    const auto baseSize = mondrian_openfx_parametric_proposal_bytes(sample);
    if (baseSize > remaining) return kOfxStatErrMemory;
    remaining -= baseSize;
    MondrianOpenFxParametricCurves* converted = nullptr;
    result = mondrian_openfx_parametric_copy_for_definition(sample, defaults(), &converted);
    if (result != kOfxStatOK) return result;
    ParametricHandle base(converted, mondrian_openfx_parametric_free);
    std::vector<OfxTime> times;
    result = other->mergedKeyTimes(times);
    if (result != kOfxStatOK) return result;
    const auto start = all ? times.begin() : std::lower_bound(times.begin(), times.end(), range->min);
    const auto end = all ? times.end() : std::upper_bound(start, times.end(), range->max);
    if (start != end && !getCanAnimate()) return kOfxStatErrUnsupported;
    std::vector<OverlayParameterEdits::ParametricKey> keys;
    for (auto item = start; item != end; ++item) {
      const auto time = *item + offset;
      if (!std::isfinite(time) || (!keys.empty() && time <= keys.back().time)) return kOfxStatErrValue;
      const MondrianOpenFxParametricCurves* value = nullptr;
      result = other->readKeyAt(*item, value);
      if (result != kOfxStatOK) return result;
      const auto size = mondrian_openfx_parametric_proposal_bytes(value);
      if (size > remaining) return kOfxStatErrMemory;
      remaining -= size;
      converted = nullptr;
      result = mondrian_openfx_parametric_copy_for_definition(value, defaults(), &converted);
      if (result != kOfxStatOK) return result;
      keys.push_back({time, ParametricHandle(converted, mondrian_openfx_parametric_free)});
    }
    return edits->replaceParametric(getName(), std::move(base), std::move(keys));
  });
  if (status != kOfxStatOK) edits->syncError = status;
  return status;
}

OfxStatus ParametricParameter::getKeyIndex(OfxTime time, int direction, int& index) const {
  const auto* draft = frame_.currentOverlayEdits();
  if (!draft || !draft->hasKeys(getName())) return parameterKeyIndex(frame_, getName(), time, direction, index);
  if (!std::isfinite(time)) return kOfxStatErrValue;
  std::vector<OfxTime> times;
  const auto status = mergedKeyTimes(times);
  if (status != kOfxStatOK) return status;
  auto found = std::lower_bound(times.begin(), times.end(), time);
  if (direction < 0 && found != times.begin()) --found;
  else if (direction > 0 && found != times.end() && *found == time) ++found;
  if (found == times.end() || (direction == 0 && *found != time) ||
      (direction < 0 && *found >= time)) {
    index = -1;
    return kOfxStatFailed;
  }
  index = static_cast<int>(found - times.begin());
  return kOfxStatOK;
}

OfxStatus ParametricParameter::drawBackground(const ParametricBackgroundView& view,
    std::uint8_t* rgba, std::size_t bytes, bool& redraw) {
  if (!background_) {
    auto* entry = reinterpret_cast<OfxPluginEntryPoint*>(
        getProperties().getPointerProperty(kOfxParamPropParametricInteractBackground));
    if (!entry) return kOfxStatReplyDefault;
    auto* owner = dynamic_cast<OFX::Host::ImageEffect::Instance*>(getParamSetInstance());
    if (!owner) return kOfxStatErrBadHandle;
    background_ = std::make_unique<ParametricBackground>(*entry, owner->getHandle());
  }
  return background_->draw(view, rgba, bytes, redraw);
}

OfxStatus ParametricParameter::editTimelineControls(OverlayParameterEdits& edits,
    ParametricEdit op, int channel, int index) const {
  // The suite omits OfxTime for these operations. Apply the requested ordinal
  // to the base and every effective key shape. Publish only if all admit it.
  const MondrianOpenFxParametricCurves* original = nullptr;
  auto status = readBase(original);
  if (status != kOfxStatOK) return status;
  ParametricHandle base(nullptr, mondrian_openfx_parametric_free);
  status = editShape(original, op, channel, index, {}, tolerance_, base);
  if (status != kOfxStatOK) return status;
  auto remaining = edits.parametricReplacementLimit(getName());
  const auto baseSize = mondrian_openfx_parametric_proposal_bytes(base.get());
  if (baseSize > remaining) return kOfxStatErrMemory;
  remaining -= baseSize;
  std::vector<OfxTime> times;
  status = mergedKeyTimes(times);
  if (status != kOfxStatOK) return status;
  std::vector<OverlayParameterEdits::ParametricKey> keys;
  for (const auto time : times) {
    status = readKeyAt(time, original);
    if (status != kOfxStatOK) return status;
    ParametricHandle shape(nullptr, mondrian_openfx_parametric_free);
    status = editShape(original, op, channel, index, {}, tolerance_, shape);
    if (status != kOfxStatOK) return status;
    const auto bytes = mondrian_openfx_parametric_proposal_bytes(shape.get());
    if (bytes > remaining) return kOfxStatErrMemory;
    remaining -= bytes;
    keys.push_back({time, std::move(shape)});
  }
  return edits.replaceParametric(getName(), std::move(base), std::move(keys));
}

OfxStatus ParametricParameter::edit(ParametricEdit op, int channel, int index,
    OfxTime time, MondrianOpenFxParametricPoint value, bool addAnimationKey) noexcept {
  auto* draft = writableDraft(false);
  if (!draft) return kOfxStatErrUnsupported;
  const auto status = checked([&]() -> OfxStatus {
    const auto& name = getName();
    const bool committedCurve = frame_.curveParameter(name);
    if (channel < 0 || index < 0) return kOfxStatErrBadIndex;
    if (!std::isfinite(time)) return kOfxStatErrValue;
    const auto* replacement = draft->replacementFor(name);
    const bool animating = replacement ? !replacement->parametricReplacement.empty() :
        committedCurve || draft->hasKeys(name);
    const bool timed = animating || (addAnimationKey && getCanAnimate());
    if (timed && (!draft->permitsParametricKeyframes() || !getCanAnimate())) return kOfxStatErrUnsupported;
    if (animating && (op == ParametricEdit::Delete || op == ParametricEdit::Clear)) {
      return editTimelineControls(*draft, op, channel, index);
    }
    const MondrianOpenFxParametricCurves* before = nullptr;
    const auto resolved = readAt(time, before);
    if (resolved != kOfxStatOK) return resolved;
    ParametricHandle shape(nullptr, mondrian_openfx_parametric_free);
    const auto changed = editShape(before, op, channel, index, value, tolerance_, shape);
    if (changed != kOfxStatOK) return changed;
    const auto* canonical = timed ? nullptr : curves();
    if (timed && committedCurve && !replacement) {
      int key = -1;
      const auto status = parameterKeyIndex(frame_, name, time, 0, key);
      if (status != kOfxStatOK && status != kOfxStatFailed) return status;
      if (status == kOfxStatOK) {
        const auto bound = readBoundAt(time, canonical);
        if (bound != kOfxStatOK) return bound;
      }
    }
    return draft->stageParametric(name, timed ? std::optional<OfxTime>(time) : std::nullopt,
                                  std::move(shape), canonical);
  });
  if (status != kOfxStatOK) draft->syncError = status;
  return status;
}

const OfxParametricParameterSuiteV1* parametricSuite(int version) noexcept {
  static const OfxParametricParameterSuiteV1 suite{
      value, count, point, setPoint, addPoint, deletePoint, clearCurve,
  };
  return version == 1 ? &suite : nullptr;
}
}
