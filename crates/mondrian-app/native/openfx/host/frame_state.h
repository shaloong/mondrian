// Per-session frame facts. Native instances never share mutable raster state.
#ifndef MONDRIAN_OPENFX_FRAME_STATE_H
#define MONDRIAN_OPENFX_FRAME_STATE_H
#include "render.h"
#include "ofxCore.h"
#include "ofxPixels.h"
#include "image_domain.h"
#include "named_inputs.h"
#include <cstddef>
#include <atomic>
#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <limits>
#include <memory>
#include <utility>
#include <array>
#include <algorithm>
#include <cstdint>
#include <cstring>
#include <cmath>
#include <thread>
#ifdef OFX_SUPPORTS_PARAMETRIC
#include "parametric_parameter.h"
#endif
namespace OFX::Host::Param { class BytesStorage; }
namespace MondrianOpenFx {

  struct FrameState;
  class SparseOutputRaster;
  OfxStatus parameterKeyCount(const FrameState&, const std::string& name, unsigned int& count);
  OfxStatus parameterKeyTime(const FrameState&, const std::string& name, int index, OfxTime& time);
  OfxStatus parameterKeyIndex(const FrameState&, const std::string& name, OfxTime time, int direction, int& index);
  // Private canonical ordinal-domain query, not animation key count (3).
  constexpr int kChoiceOrdinalDomainSizeQuery = 6;
  constexpr int kParametricBaseQuery = 7;
  struct ParameterSource {
    int mode;
    MondrianOpenFxQuery query;
    const void* context;
    uint64_t revision;
  };
  // Immutable host-owned upstream values, never plugin-owned pointers. The
  // caller keeps the complete array and pixel backing alive through FrameBorrow.
  // Binding is serialized between foreign actions; readers may run concurrently.
  using SourceFrameView = MondrianOpenFxSourceFrame;
  // Provisional values are visible only to the serial Interact callback.
  // The descriptors own the names for the entire lifetime of this instance.
  enum class PrivateParameterSync { None, CustomOnly, Persistent };

  struct OverlayParameterEdits {
    using Binary = std::shared_ptr<const OFX::Host::Param::BytesStorage>;
    struct BinaryKey { OfxTime time; Binary value; };
#ifdef OFX_SUPPORTS_PARAMETRIC
    struct ParametricKey { OfxTime time; ParametricHandle value; };
#endif
    struct Entry {
      const std::string* name;
      std::array<double, 4> values;
      int type;
      // A plugin can change its option properties after the setter returns.
      // Own the staged key until release/cancellation, independent of them.
      std::array<char, MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES> key{};
      size_t keySize = 0;
      std::string text{};
      Binary binary{};
#ifdef OFX_SUPPORTS_PARAMETRIC
      ParametricHandle parametric{nullptr, mondrian_openfx_parametric_free};
      std::vector<ParametricKey> parametricReplacement{};
#endif
      std::vector<BinaryKey> replacement{};
      bool replacesCurve = false;
      size_t binarySize = 0;
      bool keep = true;
      std::optional<OfxTime> keyTime{};
      bool removesKey = false;
      bool hasText() const noexcept {
        return type == MONDRIAN_OPENFX_PARAMETER_STRING || type == MONDRIAN_OPENFX_PARAMETER_CUSTOM;
      }
      std::string_view stringKey() const noexcept { return {key.data(), keySize}; }
    };
    std::array<Entry, 64> entries{};
    size_t count = 0;
    bool changed = false;
    PrivateParameterSync privateSync = PrivateParameterSync::None;
    OfxStatus syncError = kOfxStatOK;
    size_t privateBytes = 0;
    size_t binaryBytes = 0;
    bool captureBytes = false;
    bool captureKeyframes = false;
#ifdef OFX_SUPPORTS_PARAMETRIC
    bool captureParametric = false;
#endif
    static constexpr size_t maxBinaryBytes = MONDRIAN_OPENFX_MAX_PARAMETER_BYTES;
    std::thread::id thread = std::this_thread::get_id();

    const Entry* find(const std::string& name,
                      std::optional<OfxTime> time = std::nullopt) const noexcept {
      for (size_t index = 0; index < count; ++index) {
        const auto& entry = entries[index];
        if (*entry.name == name && entry.keyTime == time) return &entry;
      }
      return nullptr;
    }
    bool hasKeys(const std::string& name) const noexcept {
      return std::any_of(entries.begin(), entries.begin() + count, [&](const Entry& entry) {
        return (entry.keyTime || entry.replacesCurve) && *entry.name == name;
      });
    }
    OfxStatus stage(const std::string& name, std::array<double, 4> values,
                    int type, std::string_view key = {}, bool keep = true) noexcept {
      if (name.empty() || name.size() > 1024 || key.size() > MONDRIAN_OPENFX_MAX_STR_CHOICE_KEY_BYTES) {
        return kOfxStatErrValue;
      }
      for (size_t index = 0; index < count; ++index) {
        auto& entry = entries[index];
        if (*entry.name == name && !entry.keyTime) {
          changed |= entry.values != values || entry.stringKey() != key;
          entry.values = values;
          std::copy(key.begin(), key.end(), entry.key.begin());
          entry.keySize = key.size();
          entry.keep = keep;
          return kOfxStatOK;
        }
      }
      if (count == entries.size()) return kOfxStatErrMemory;
      auto& entry = entries[count++];
      entry = {&name, values, type};
      std::copy(key.begin(), key.end(), entry.key.begin());
      entry.keySize = key.size();
      entry.keep = keep;
      changed = true;
      return kOfxStatOK;
    }

    OfxStatus stageText(const std::string& name, int type, std::string_view value,
                        std::string_view canonical) noexcept {
      if (name.empty() || name.size() > 1024) return syncError = kOfxStatErrValue;
      size_t index = 0;
      while (index < count && (*entries[index].name != name || entries[index].keyTime)) ++index;
      if (index == entries.size()) return syncError = kOfxStatErrMemory;
      auto& entry = entries[index];
      if (index < count && entry.type != type) {
        return syncError = kOfxStatErrValue;
      }
      const auto bytesWithoutOld = privateBytes - entry.text.size();
      if (value.size() > MONDRIAN_OPENFX_MAX_STRING_BYTES - bytesWithoutOld) {
        return syncError = kOfxStatErrMemory;
      }
      const bool differs = value != canonical;
      try {
        // Replace the backing allocation so a shorter value releases old capacity.
        entry.text = std::string(value);
      } catch (const std::bad_alloc&) {
        return syncError = kOfxStatErrMemory;
      }
      privateBytes = bytesWithoutOld + value.size();
      entry.keep = differs;
      if (index == count) {
        entry.name = &name;
        entry.type = type;
        ++count;
      }
      changed = true;
      return kOfxStatOK;
    }

#ifdef OFX_SUPPORTS_PARAMETRIC
    bool permitsParametricKeyframes() const noexcept {
      // A live Viewer transaction carries typed shapes directly. It does
      // not require the Bytes attachment used by that separate suite.
      return captureParametric && (privateSync == PrivateParameterSync::None || captureKeyframes);
    }

    static size_t parametricBytes(const Entry& entry) noexcept {
      size_t bytes = mondrian_openfx_parametric_proposal_bytes(entry.parametric.get());
      for (const auto& key : entry.parametricReplacement)
        bytes += mondrian_openfx_parametric_proposal_bytes(key.value.get());
      return bytes;
    }

    size_t parametricReplacementLimit(const std::string& name) const noexcept {
      size_t bytes = MONDRIAN_OPENFX_MAX_PARAMETRIC_PROPOSAL_BYTES;
      for (size_t i = 0; i < count; ++i) {
        if (*entries[i].name != name) bytes -= parametricBytes(entries[i]);
      }
      return bytes;
    }

    OfxStatus replaceParametric(const std::string& name, ParametricHandle base,
                                std::vector<ParametricKey> keys) noexcept {
      if (name.empty() || name.size() > 1024 || !base) return syncError = kOfxStatErrValue;
      Entry entry{};
      entry.name = &name;
      entry.type = MONDRIAN_OPENFX_PARAMETER_PARAMETRIC;
      entry.replacesCurve = true;
      entry.parametric = std::move(base);
      entry.parametricReplacement = std::move(keys);
      if (parametricBytes(entry) > parametricReplacementLimit(name)) return syncError = kOfxStatErrMemory;
      const auto tail = entries.begin() + count;
      const auto end = std::remove_if(entries.begin(), tail, [&](const Entry& item) {
        return *item.name == name;
      });
      if (end == entries.end()) return syncError = kOfxStatErrMemory;
      for (auto slot = end; slot != tail; ++slot) *slot = Entry{};
      *end = std::move(entry);
      count = static_cast<size_t>(end - entries.begin()) + 1;
      changed = true;
      return kOfxStatOK;
    }

    OfxStatus stageParametric(const std::string& name, std::optional<OfxTime> time, ParametricHandle shape,
                             const MondrianOpenFxParametricCurves* canonical, bool remove = false) {
      if (name.empty() || name.size() > 1024 || (!shape && !time)) return syncError = kOfxStatErrValue;
      if (auto* replacement = replacementFor(name)) {
        auto& keys = replacement->parametricReplacement;
        auto key = time ? std::lower_bound(keys.begin(), keys.end(), *time,
            [](const auto& item, OfxTime frame) { return item.time < frame; }) : keys.end();
        const bool exists = time && key != keys.end() && key->time == *time;
        if (!shape) {
          if (!exists) return kOfxStatErrBadIndex;
          keys.erase(key);
          changed = true;
          return kOfxStatOK;
        }
        auto* old = !time ? &replacement->parametric : exists ? &key->value : nullptr;
        if (old && mondrian_openfx_parametric_matches(old->get(), shape.get(), 1)) return kOfxStatOK;
        const auto remaining = parametricBytes(*replacement) -
            (old ? mondrian_openfx_parametric_proposal_bytes(old->get()) : 0);
        if (remaining + mondrian_openfx_parametric_proposal_bytes(shape.get()) > parametricReplacementLimit(name))
          return syncError = kOfxStatErrMemory;
        if (old) *old = std::move(shape);
        else keys.insert(key, {*time, std::move(shape)});
        changed = true;
        return kOfxStatOK;
      }
      size_t index = count;
      size_t otherBytes = 0;
      for (size_t i = 0; i < count; ++i) {
        if (*entries[i].name == name && entries[i].keyTime == time) {
          if (entries[i].type != MONDRIAN_OPENFX_PARAMETER_PARAMETRIC) {
            return syncError = kOfxStatErrValue;
          }
          index = i;
        } else {
          otherBytes += parametricBytes(entries[i]);
        }
      }
      // A complete shape equal to the bound curve has no pending writeback.
      // Reads in the same callback can use the bound curve immediately.
      // An explicit key whose shape equals the held value still changes the
      // timeline. Only compare keys with the shape at the same committed key.
      if ((!shape && !remove) ||
          (canonical && mondrian_openfx_parametric_matches(canonical, shape.get(), 1))) {
        if (index < count) {
          const auto slot = entries.begin() + index;
          std::move(slot + 1, entries.begin() + count, slot);
          entries[--count] = Entry{};
          changed = true;
        }
        return kOfxStatOK;
      }
      if (index == entries.size() || otherBytes + mondrian_openfx_parametric_proposal_bytes(shape.get()) >
          MONDRIAN_OPENFX_MAX_PARAMETRIC_PROPOSAL_BYTES) return syncError = kOfxStatErrMemory;
      auto& entry = entries[index];
      if (mondrian_openfx_parametric_matches(entry.parametric.get(), shape.get(), 1)) return kOfxStatOK;
      if (index == count) {
        entry.name = &name;
        entry.type = MONDRIAN_OPENFX_PARAMETER_PARAMETRIC;
        entry.keyTime = time;
        ++count;
      }
      entry.parametric = std::move(shape);
      entry.removesKey = remove;
      changed = true;
      return kOfxStatOK;
    }
#endif

    Entry* replacementFor(const std::string& name) noexcept {
      for (size_t index = 0; index < count; ++index) {
        auto& entry = entries[index];
        if (entry.replacesCurve && *entry.name == name) return &entry;
      }
      return nullptr;
    }

    size_t stagedBinaryKeyCount(const std::string* except = nullptr) const noexcept {
      size_t keys = 0;
      for (size_t index = 0; index < count; ++index) {
        const auto& entry = entries[index];
        if (!except || *entry.name != *except) {
          keys += entry.replacement.size() + size_t(entry.keyTime.has_value());
        }
      }
      return keys;
    }

    size_t replacementLimit(const std::string& name) const noexcept {
      size_t others = binaryBytes;
      for (size_t index = 0; index < count; ++index) {
        if (*entries[index].name == name) others -= entries[index].binarySize;
      }
      return maxBinaryBytes - others;
    }

    OfxStatus stageReplacement(const std::string& name, Binary base,
                               std::vector<BinaryKey> keys, size_t size) noexcept {
      if (name.empty() || name.size() > 1024) return syncError = kOfxStatErrValue;
      const auto limit = replacementLimit(name);
      if (size > limit) return syncError = kOfxStatErrMemory;
      const auto tail = entries.begin() + count;
      const auto end = std::remove_if(entries.begin(), tail, [&](const Entry& entry) {
        return entry.type == MONDRIAN_OPENFX_PARAMETER_BYTES && *entry.name == name;
      });
      if (end == entries.end()) return syncError = kOfxStatErrMemory;
      for (auto slot = end; slot != tail; ++slot) *slot = Entry{};
      count = static_cast<size_t>(end - entries.begin()) + 1;
      end->name = &name;
      end->type = MONDRIAN_OPENFX_PARAMETER_BYTES;
      end->binary = std::move(base);
      end->replacement = std::move(keys);
      end->binarySize = size;
      end->replacesCurve = true;
      binaryBytes = maxBinaryBytes - limit + size;
      changed = true;
      return kOfxStatOK;
    }

    OfxStatus stageBinary(const std::string& name, std::optional<OfxTime> time,
        std::shared_ptr<const OFX::Host::Param::BytesStorage> candidate, size_t size,
        bool removesKey = false) noexcept {
      if (name.empty() || name.size() > 1024) return syncError = kOfxStatErrValue;
      size_t index = 0;
      while (index < count &&
             (*entries[index].name != name || entries[index].keyTime != time)) ++index;
      if (index == count && !candidate && !removesKey) return kOfxStatOK;
      if (index == entries.size() || (index == count && time &&
          stagedBinaryKeyCount() == MONDRIAN_OPENFX_MAX_BYTES_KEYS))
        return syncError = kOfxStatErrMemory;
      auto& entry = entries[index];
      if (index < count && entry.type != MONDRIAN_OPENFX_PARAMETER_BYTES) {
        return syncError = kOfxStatErrValue;
      }
      const auto otherBytes = binaryBytes - entry.binarySize;
      if (size > maxBinaryBytes - otherBytes) return syncError = kOfxStatErrMemory;
      if (!candidate && !removesKey) {
        std::move(entries.begin() + index + 1, entries.begin() + count, entries.begin() + index);
        entries[--count] = Entry{};
        binaryBytes = otherBytes;
        changed = true;
        return kOfxStatOK;
      }
      if (index == count) {
        entry.name = &name;
        entry.type = MONDRIAN_OPENFX_PARAMETER_BYTES;
        entry.keyTime = time;
        ++count;
      }
      entry.removesKey = removesKey;
      entry.binary = std::move(candidate);
      entry.binarySize = size;
      binaryBytes = otherBytes + size;
      changed = true;
      return kOfxStatOK;
    }

    void releaseTransferredEdits() noexcept {
      const auto limit = entries.begin() + count;
      const auto end = std::remove_if(entries.begin(), limit, [](const Entry& entry) {
        return entry.type == MONDRIAN_OPENFX_PARAMETER_BYTES ||
               entry.type == MONDRIAN_OPENFX_PARAMETER_PARAMETRIC;
      });
      for (auto slot = end; slot != limit; ++slot) *slot = Entry{};
      count = static_cast<size_t>(end - entries.begin());
      binaryBytes = 0;
      captureBytes = false;
      captureKeyframes = false;
#ifdef OFX_SUPPORTS_PARAMETRIC
      captureParametric = false;
#endif
    }

    void retainDeferredViewerEdits() noexcept {
      const auto limit = entries.begin() + count;
      const auto end = std::remove_if(entries.begin(), limit, [](const Entry& entry) {
        return entry.type != MONDRIAN_OPENFX_PARAMETER_CUSTOM;
      });
      for (auto slot = end; slot != limit; ++slot) *slot = Entry{};
      count = static_cast<size_t>(end - entries.begin());
      privateBytes = 0;
      for (size_t index = 0; index < count; ++index) privateBytes += entries[index].text.size();
      changed = false;
    }

    bool retainPrivateChanges(PrivateParameterSync mode) noexcept {
      const auto limit = entries.begin() + count;
      const auto end = std::remove_if(entries.begin(), limit,
                                      [](const Entry& entry) { return !entry.keep; });
      for (auto slot = end; slot != limit; ++slot) *slot = Entry{};
      count = static_cast<size_t>(end - entries.begin());
      return mode == PrivateParameterSync::Persistent ? count != 0 :
          std::any_of(entries.begin(), end, [](const Entry& entry) {
            return entry.type == MONDRIAN_OPENFX_PARAMETER_CUSTOM;
          });
    }
  };

  struct DeviceImageBinding {
    SourceFrameView source{};
    size_t sourceIndex = 0;
    void* sourceBuffer = nullptr;
    void* outputBuffer = nullptr;
  };

  struct FrameState {
    MondrianOpenFxFrameInfo info{};
    OfxPointD renderScale() const noexcept {
      return {info.render_scale[0], info.render_scale[1]};
    }
    // Borrowed only for an explicitly measured action. Legal callback threads
    // join before CABI return; only Output first-fetch writes the nested clear.
    MondrianOpenFxNativeDiagnostic* renderDiagnostic = nullptr;
    // Parent-issued lifetime namespace survives no reprepare/reopen. Plugins
    // may persist UID-indexed analysis beyond one child, so process counters
    // alone cannot identify image content across fresh owners.
    std::array<uint8_t, 16> imageNamespace{};
    uint64_t imageGeneration = 0;
    std::string sourceIdentifier;
    std::string outputIdentifier;
    bool beginImageBinding() {
      if (std::all_of(imageNamespace.begin(), imageNamespace.end(), [](uint8_t byte) { return byte == 0; }) || imageGeneration == std::numeric_limits<uint64_t>::max()) { return false; }
      ++imageGeneration;
      constexpr char hex[] = "0123456789abcdef";
      char encoded[32];
      for (size_t index = 0; index < imageNamespace.size(); ++index) {
        encoded[index * 2] = hex[imageNamespace[index] >> 4];
        encoded[index * 2 + 1] = hex[imageNamespace[index] & 15];
      }
      const std::string prefix = "mondrian-ofx:" + std::string(encoded, sizeof(encoded)) + ":" + std::to_string(imageGeneration) + ":";
      sourceIdentifier = prefix + "Source";
      outputIdentifier = prefix + "Output";
      return true;
    }

    std::map<std::string, ParameterSource> parameterSources;
    bool applyingParameters = false;
    // Native setters cannot mutate parameters during the ordinary CPU Render
    // callback. This parameter capability is independent of image access.
    bool renderParameterWritesBlocked = false;
    // Interact callbacks cannot modify the retained renderer's parameter values.
    bool readOnlyInteractive = false;
    OverlayParameterEdits* overlayParameterEdits = nullptr;
    bool overlayParameterEditsWritable = false;
    const OverlayParameterEdits* currentOverlayEdits() const noexcept {
      auto* edits = overlayParameterEdits;
      return edits && edits->thread == std::this_thread::get_id() ? edits : nullptr;
    }
    inline static thread_local unsigned customInterpolationDepth = 0;

    OverlayParameterEdits* writableOverlayEdits() const noexcept {
      return !customInterpolationDepth && overlayParameterEditsWritable && currentOverlayEdits()
          ? overlayParameterEdits : nullptr;
    }
    OverlayParameterEdits* privateSyncEdits() const noexcept {
      return !customInterpolationDepth && currentOverlayEdits() &&
          overlayParameterEdits->privateSync != PrivateParameterSync::None
          ? overlayParameterEdits : nullptr;
    }
    OverlayParameterEdits* persistentSyncEdits() const noexcept {
      auto* edits = privateSyncEdits();
      return edits && edits->privateSync == PrivateParameterSync::Persistent ? edits : nullptr;
    }
    OverlayParameterEdits* writableBytesEdits() const noexcept {
      if (privateSyncEdits()) return persistentSyncEdits();
      auto* edits = writableOverlayEdits();
      return edits && edits->captureBytes ? edits : nullptr;
    }
    bool rejectInteractiveKeyWrite() const noexcept {
      if (auto* edits = privateSyncEdits()) edits->syncError = kOfxStatErrUnsupported;
      return customInterpolationDepth || currentOverlayEdits() != nullptr;
    }
    bool constantParameter(const std::string& name) const {
      return parameterSources.count(name) == 0;
    }
    const ParameterSource* curveParameter(const std::string& name) const {
      const auto found = parameterSources.find(name);
      return found != parameterSources.end() && found->second.mode == 2 ? &found->second : nullptr;
    }
    bool permitsParameterWrite(const std::string& name) const {
      if (customInterpolationDepth) return false;
      if (auto* sync = privateSyncEdits()) {
        sync->syncError = kOfxStatErrUnsupported;
        return false;
      }
      return applyingParameters || (!renderParameterWritesBlocked && !readOnlyInteractive && !curveParameter(name));
    }
    int queryParameter(const std::string& name, int operation, double start,
                       double end, int index, int direction, MondrianOpenFxQueryResult& result) const {
      const auto* source = curveParameter(name);
      return source ? source->query(source->context, operation, start, end, index, direction, &result) : 4;
    }
    bool permitsParameterTime(const std::string& name, double time) const {
      return constantParameter(name) || time == info.frame;
    }
    const OfxRGBAColourF* input = nullptr;
    void* output = nullptr;
    size_t outputStorageBytes = 0;
    int outputComponents = MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
    int outputDepth = MONDRIAN_OPENFX_DEPTH_FLOAT;
    size_t outputPixelBytes() const noexcept {
      return packedPixelBytes(outputComponents, outputDepth);
    }
    static constexpr size_t kMaximumAdditionalSourceFrames = 256;
    // Borrowed only during a Metal-enabled Render action.
    const DeviceImageBinding* deviceImages = nullptr;
    const SourceFrameView* sourceFrames = nullptr;
    size_t sourceFrameCount = 0;
    uint64_t sourceBindingRevision = 0;
    const MondrianOpenFxSourceProvider* sourceProvider = nullptr;
    // Unconfigured for the legacy Source ABI; General can configure zero inputs.
    // Named owners retain metadata only between calls. FrameBorrow retires
    // every borrowed view/provider.
    NamedInputs namedInputs;
    const std::map<std::string, OfxRectD>* namedRenderRois = nullptr;
    int inputComponents(std::string_view name) const noexcept {
      const auto* metadata = namedInputs.metadata(name);
      return metadata ? metadata->components : MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
    }
    bool hasInput(const std::string& name) const noexcept {
      return !namedInputs.configured() ? name == "Source" && input : namedInputs.metadata(name) != nullptr;
    }
    std::string inputIdentifier(const std::string& name, size_t index) const {
      if (namedInputs.configured()) {
        return sourceIdentifier + ":input:" + std::to_string(namedInputs.ordinal(name)) +
            ":sample:" + std::to_string(index);
      }
      return index == 0 ? sourceIdentifier : sourceIdentifier + ":set:" +
          std::to_string(sourceBindingRevision) + ":sample:" + std::to_string(index);
    }
    const OfxRectD* inputRenderRoi(const std::string& name) const noexcept {
      if (!namedInputs.configured()) { return sourceRenderRoi; }
      if (!namedRenderRois) { return nullptr; }
      const auto found = namedRenderRois->find(name);
      return found == namedRenderRois->end() ? nullptr : &found->second;
    }
    bool admitsSourceFrame(const SourceFrameView& value, const OfxRectI* requested = nullptr) const noexcept {
      return value.time != info.frame && std::isfinite(value.time) &&
          admitsSourceView(value, info.source_alpha, info.pixel_aspect_ratio, renderScale(), requested);
    }
    // Validate the complete set before replacing the current borrowed view.
    // No allocation, coercion, default-frame substitution or pixel conversion.
    // Cancellation remains the original owner's authority: false may mean a
    // stopped owner, which callers must check before classifying invalid data.
    // The optional host abort callback must not throw or run plugin code.
    bool bindSourceFrames(const SourceFrameView* frames, size_t count,
                          const MondrianOpenFxInvocationControl* control = nullptr) noexcept {
      const auto stopped = [control]() noexcept {
        return control && control->abort && control->abort(control->context);
      };
      if (stopped()) { return false; }
      if ((!frames && count) || count > kMaximumAdditionalSourceFrames ||
          imageHandles.load() != 0 || (count && !input) ||
          sourceBindingRevision == std::numeric_limits<uint64_t>::max()) { return false; }
      for (size_t i = 0; i < count; ++i) {
        const auto& value = frames[i];
        if (!admitsSourceFrame(value)) { return false; }
        const size_t bytes = size_t(value.width) * size_t(value.height) * sizeof(OfxRGBAColourF);
        for (size_t previous = 0; previous < i; ++previous) {
          if (frames[previous].time == value.time) { return false; }
        }
        constexpr size_t chunk = 64 * 1024 / sizeof(OfxRGBAColourF);
        const size_t pixels = bytes / sizeof(OfxRGBAColourF);
        const auto* values = static_cast<const OfxRGBAColourF*>(value.pixels);
        for (size_t start = 0; start < pixels; start += chunk) {
          if (stopped()) { return false; }
          if (!admitsFloatRgbaInput(values + start, std::min(chunk, pixels - start), value.alpha)) {
            return false;
          }
        }
      }
      if (stopped()) { return false; }
      sourceFrames = frames;
      sourceFrameCount = count;
      ++sourceBindingRevision;
      return true;
    }
    bool bindOutputTarget(void* target, size_t bytes) noexcept {
      if (!target || !bytes || imageHandles.load() != 0) { return false; }
      SourceFrameView current{};
      current.pixels = input; current.bytes = pixelCount * sizeof(OfxRGBAColourF);
      if (input && !separateOutput(current, target, bytes)) { return false; }
      for (size_t i = 0; i < sourceFrameCount; ++i) {
        if (!separateOutput(sourceFrames[i], target, bytes)) { return false; }
      }
      if (namedInputs.configured() && !namedInputs.bindOutputTarget(target, bytes)) { return false; }
      output = target;
      outputStorageBytes = bytes;
      return true;
    }
    // Visit a subrectangle of the active Output backing in storage order.
    // Render admission proves the region is contained in outputPixelRod.
    template<class Visit>
    bool visitOutputRows(const OfxRectI& region, Visit visit) const noexcept {
      if (region.x1 >= region.x2 || region.y1 >= region.y2) { return true; }
      const size_t stride = size_t(int64_t(outputPixelRod.x2) - outputPixelRod.x1);
      const size_t width = size_t(int64_t(region.x2) - region.x1);
      const size_t rows = size_t(int64_t(region.y2) - region.y1);
      const size_t pixelBytes = outputPixelBytes();
      auto* start = static_cast<unsigned char*>(output) +
          (size_t(int64_t(outputPixelRod.y2) - region.y2) * stride +
           size_t(int64_t(region.x1) - outputPixelRod.x1)) * pixelBytes;
      if (width == stride) { return visit(start, width * rows); }
      for (size_t y = 0; y < rows; ++y) {
        if (!visit(start + y * stride * pixelBytes, width)) { return false; }
      }
      return true;
    }
    // Zero identifies the original current binding; other indices identify one
    // immutable additional value for this invocation's image namespace.
    bool sourceFrame(OfxTime time, SourceFrameView& view, size_t& index,
                     int* failure = nullptr, const OfxRectI* requested = nullptr,
                     int depth = MONDRIAN_OPENFX_DEPTH_FLOAT) const noexcept {
      if (failure) { *failure = kOfxStatFailed; }
      if (!std::isfinite(time)) { return false; }
      if (depth == MONDRIAN_OPENFX_DEPTH_FLOAT && time == info.frame) {
        view = SourceFrameView{time, input, pixelCount * sizeof(OfxRGBAColourF),
            0, 0, info.width, info.height, info.source_alpha, info.pixel_aspect_ratio,
            {0,0,info.width,info.height}, {}};
        OfxRectD canonical{};
        if (!canonicalRegionOfDefinition({0,0,info.width,info.height},
            info.pixel_aspect_ratio, renderScale(), canonical)) { return false; }
        view.canonical_rod[0] = canonical.x1; view.canonical_rod[1] = canonical.y1;
        view.canonical_rod[2] = canonical.x2; view.canonical_rod[3] = canonical.y2;
        index = 0;
        return separateOutput(view, output, outputStorageBytes);
      }
      bool originallyBound = time == info.frame;
      for (size_t i = 0; i < sourceFrameCount; ++i) {
        if (sourceFrames[i].time != time) { continue; }
        originallyBound = true;
        if (depth == MONDRIAN_OPENFX_DEPTH_FLOAT) {
          view = sourceFrames[i]; index = i + 1; return separateOutput(view, output, outputStorageBytes);
        }
        break;
      }
      if (input && sourceProvider && sourceProvider->fetch &&
          (!sourceProvider->repack_only || originallyBound)) {
        SourceFrameView candidate{};
        size_t ordinal = 0;
        const MondrianOpenFxSourceBounds region = requested ?
            MondrianOpenFxSourceBounds{requested->x1,requested->y1,requested->x2,requested->y2} :
            MondrianOpenFxSourceBounds{};
        const int status = requested && sourceProvider->fetch_region ?
            sourceProvider->fetch_region(sourceProvider->context,time,MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA,depth,&region,&candidate,&ordinal) :
            sourceProvider->fetch(sourceProvider->context, time, MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA, depth, &candidate, &ordinal);
        if (status != kOfxStatOK) {
          if (failure && status == kOfxStatErrMemory) { *failure = status; }
          return false;
        }
        // The trusted service validates immutable pixel contents once, before
        // publication. Repeated fetches validate only POD geometry, not a full
        // raster rescan for every concurrent handle.
        if (candidate.time != time ||
            !admitsSourceView(candidate, info.source_alpha, info.pixel_aspect_ratio, renderScale(),
                              requested, MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA, depth) ||
            ordinal <= sourceFrameCount || ordinal > kMaximumAdditionalSourceFrames ||
            !separateOutput(candidate, output, outputStorageBytes)) { return false; }
        view = candidate;
        index = ordinal;
        return true;
      }
      return false;
    }
    bool sourceGeometry(OfxTime time, MondrianOpenFxSourceGeometry& geometry,
                        int* failure = nullptr) const noexcept {
      if (failure) { *failure = kOfxStatFailed; }
      if (!std::isfinite(time)) { return false; }
      // Current and explicitly supplied frames already own their full domain.
      // A provider without a metadata service may still supply a complete image.
      if (time == info.frame || !sourceProvider || sourceProvider->repack_only || !sourceProvider->geometry) {
        SourceFrameView source{};
        size_t index = 0;
        if (!sourceFrame(time, source, index, failure)) { return false; }
        geometry = {source.time, source.rod.x1, source.rod.y1,
            source.rod.x2-source.rod.x1, source.rod.y2-source.rod.y1, source.pixelAspectRatio,
              {source.canonical_rod[0],source.canonical_rod[1],source.canonical_rod[2],source.canonical_rod[3]}};
        return true;
      }
      for (size_t i = 0; i < sourceFrameCount; ++i) {
        const auto& source = sourceFrames[i];
        if (source.time == time) {
          geometry = {source.time, source.rod.x1, source.rod.y1,
              source.rod.x2-source.rod.x1, source.rod.y2-source.rod.y1, source.pixelAspectRatio,
              {source.canonical_rod[0],source.canonical_rod[1],source.canonical_rod[2],source.canonical_rod[3]}};
          return true;
        }
      }
      if (!input) { return false; }
      MondrianOpenFxSourceGeometry value{};
      const int status = sourceProvider->geometry(sourceProvider->context, time, &value);
      if (status != kOfxStatOK) {
        if (failure && status == kOfxStatErrMemory) { *failure = status; }
        return false;
      }
      const int64_t right = int64_t(value.x) + value.width;
      const int64_t top = int64_t(value.y) + value.height;
      if (value.time != time || value.width < 0 || value.height < 0 ||
          value.width > kMaximumRasterAxis || value.height > kMaximumRasterAxis ||
          value.pixelAspectRatio != info.pixel_aspect_ratio ||
          right > std::numeric_limits<int>::max() || top > std::numeric_limits<int>::max() ||
          !sourceSupportMatches({value.x, value.y, int(right), int(top)}, value.canonical_rod,
              value.pixelAspectRatio, renderScale())) { return false; }
      geometry = value;
      return true;
    }
    bool sourceFrame(const std::string& name, OfxTime time, SourceFrameView& view,
                     size_t& index, int* failure = nullptr, const OfxRectI* requested = nullptr,
                     int components = 0, int depth = MONDRIAN_OPENFX_DEPTH_FLOAT) const noexcept {
      if (failure) { *failure = kOfxStatFailed; }
      const bool found = namedInputs.configured() ?
          namedInputs.frame(name, time, info.frame, renderScale(), view, index, failure, requested, components, depth) :
          name == "Source" && sourceFrame(time, view, index, failure, requested, depth);
      if (!found && failure && *failure == kOfxStatErrMemory) {
        sourceMemoryRefused.store(true, std::memory_order_relaxed);
      }
      return found;
    }
    bool admitsInputLayout(const std::string& name, int components, int depth) const noexcept {
      if (namedInputs.configured()) { return namedInputs.admitsMappedLayout(name, components, depth); }
      return name == "Source" && components == MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA && sampleBytes(depth) &&
          (depth == MONDRIAN_OPENFX_DEPTH_FLOAT || (sourceProvider && sourceProvider->fetch));
    }
    bool sourceGeometry(const std::string& name, OfxTime time,
                        MondrianOpenFxSourceGeometry& geometry, int* failure = nullptr) const noexcept {
      if (failure) { *failure = kOfxStatFailed; }
      const bool found = namedInputs.configured() ?
          namedInputs.geometry(name, time, info.frame, renderScale(), geometry, failure) :
          name == "Source" && sourceGeometry(time, geometry, failure);
      if (!found && failure && *failure == kOfxStatErrMemory) {
        sourceMemoryRefused.store(true, std::memory_order_relaxed);
      }
      return found;
    }
    // Output image support is independent of the caller's fixed viewport.
    // Only Render borrows output storage; no backing survives FrameBorrow.
    // General's derived native output domain is invocation-local metadata, not
    // the host Timeline interval or an input-service availability restriction.
    OfxRangeD outputTimeDomain{};
    bool outputTimeDomainReady = false;
    OfxRectD outputCanonicalRod{};
    OfxRectI outputPixelRod{};
    OfxRectI outputRenderWindow{};
    SparseOutputRaster* sparseOutput = nullptr;
    size_t outputPixelCount = 0;
    bool outputRodReady = false;
    std::atomic<bool> queryingOutputRod{false};
    size_t pixelCount = 0;
    std::atomic<bool> imagesAvailable{false};
    std::atomic<bool> outputAvailable{false};
    // Immutable successful Source ROI, borrowed only through the outer Render
    // ImageAccess. Nested actions never rebind it; their image capabilities
    // decide whether it is readable. All plugin readers join before retirement.
    const OfxRectD* sourceRenderRoi = nullptr;
    mutable std::atomic<size_t> imageHandles{0};
    bool invalidImageLifetime = false;
    // Source callbacks may run on plugin threads. A denied host allocation
    // cannot be recovered by asking the plugin to release private caches.
    mutable std::atomic<bool> sourceMemoryRefused{false};
    // A transient unsupported ordinal-domain change is terminal even if the
    // plugin restores its options or ignores a failed value query.
    mutable std::atomic<bool> invalidChoiceDomain{false};
    // This instance has had at least one writable choice property change.
    // Presentation capture runs after the serialized action has returned.
    mutable std::atomic<bool> choicePresentationChanged{false};
    mutable std::atomic<bool> parameterEnabledChanged{false};
    mutable std::atomic<bool> groupSecretChanged{false};
    mutable std::atomic<bool> timeMarkerPresentationChanged{false};
    bool admitsChoiceDomain(int count, MondrianOpenFxQuery query, const void* context) const {
      MondrianOpenFxQueryResult result{};
      const bool valid = count >= 0 && query && context &&
          query(context, kChoiceOrdinalDomainSizeQuery, 0, 0, 0, 0, &result) == 0 &&
          (result.key_count != 0
              ? result.key_count == static_cast<unsigned int>(count)
              : count <= result.key_index);
      if (!valid) {
        invalidChoiceDomain.store(true, std::memory_order_relaxed);
        return false;
      }
      return true;
    }
    bool admitsChoiceDomain(const std::string& name, int count) const {
      const auto* source = curveParameter(name);
      return !source || admitsChoiceDomain(count, source->query, source->context);
    }
  };
  struct ParameterAssignment {
    FrameState& state;
    explicit ParameterAssignment(FrameState& frame) : state(frame) { state.applyingParameters = true; }
    ~ParameterAssignment() { state.applyingParameters = false; }
  };
  // Restore the prior capability on every exit, including native exceptions;
  // a nested scope must never unblock its enclosing Render callback.
  struct RenderParameterWriteBlock {
    FrameState& state;
    const bool previous;
    explicit RenderParameterWriteBlock(FrameState& frame) noexcept
      : state(frame), previous(frame.renderParameterWritesBlocked) {
      state.renderParameterWritesBlocked = true;
    }
    ~RenderParameterWriteBlock() noexcept { state.renderParameterWritesBlocked = previous; }
    RenderParameterWriteBlock(const RenderParameterWriteBlock&) = delete;
    RenderParameterWriteBlock& operator=(const RenderParameterWriteBlock&) = delete;
    RenderParameterWriteBlock(RenderParameterWriteBlock&&) = delete;
    RenderParameterWriteBlock& operator=(RenderParameterWriteBlock&&) = delete;
  };
  // Every exit, including exceptions, retires caller-owned frame addresses.
  struct FrameBorrow {
    FrameState& state;
    explicit FrameBorrow(FrameState& frame) : state(frame) {
      state.outputTimeDomainReady = false;
      state.sourceMemoryRefused.store(false, std::memory_order_relaxed);
    }
    FrameBorrow(const FrameBorrow&) = delete;
    FrameBorrow& operator=(const FrameBorrow&) = delete;
    FrameBorrow(FrameBorrow&&) = delete;
    FrameBorrow& operator=(FrameBorrow&&) = delete;
    ~FrameBorrow() {
      state.namedInputs.clearBorrowed();
      state.namedRenderRois = nullptr;
      state.sourceProvider = nullptr;
      state.sourceFrames = nullptr;
      state.sourceFrameCount = 0;
      state.sourceBindingRevision = 0;
      state.input = nullptr;
      state.output = nullptr;
      state.outputStorageBytes = 0;
      state.sparseOutput = nullptr;
      state.outputComponents = MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
      state.outputDepth = MONDRIAN_OPENFX_DEPTH_FLOAT;
      state.pixelCount = 0;
      state.outputPixelCount = 0;
      state.outputRodReady = false;
      state.outputTimeDomainReady = false;
      state.imagesAvailable = false;
      state.outputAvailable = false;
      state.sourceRenderRoi = nullptr;
    }
  };
  struct ImageAccess {
    FrameState& state;
    const bool previous;
    const bool previousOutput;
    const bool ownsImages;
    const OfxRectD* previousSourceRoi;
    const bool bindsSourceRoi;
    const std::map<std::string, OfxRectD>* previousNamedRois;
    const bool bindsNamedRois;
    const DeviceImageBinding* previousDeviceImages;
    ImageAccess(FrameState& frame, bool available, bool output = false,
                const OfxRectD* sourceRoi = nullptr,
                const std::map<std::string, OfxRectD>* namedRois = nullptr,
                const DeviceImageBinding* deviceImages = nullptr)
      : state(frame), previous(frame.imagesAvailable), previousOutput(frame.outputAvailable),
        ownsImages(available), previousSourceRoi(frame.sourceRenderRoi),
        bindsSourceRoi(sourceRoi != nullptr), previousNamedRois(frame.namedRenderRois),
        bindsNamedRois(namedRois != nullptr),
        previousDeviceImages(frame.deviceImages) {
      // Like the CPU invocation storage, native storage is inherited by
      // nested Render dispatch. Metadata and UserEdited use no Metal images.
      if (!available || !output) { state.deviceImages = nullptr; }
      else if (deviceImages) { state.deviceImages = deviceImages; }
      if (bindsSourceRoi) { state.sourceRenderRoi = sourceRoi; }
      if (bindsNamedRois) { state.namedRenderRois = namedRois; }
      state.imagesAvailable = available;
      state.outputAvailable = output;
    }
    ~ImageAccess() {
      // A nested metadata action cannot fetch images. Existing handles belong
      // to its suspended caller and remain valid until that caller returns.
      if (ownsImages && state.imageHandles.load() != 0) { state.invalidImageLifetime = true; }
      state.imagesAvailable = previous;
      state.outputAvailable = previousOutput;
      state.deviceImages = previousDeviceImages;
      if (bindsSourceRoi) { state.sourceRenderRoi = previousSourceRoi; }
      if (bindsNamedRois) { state.namedRenderRois = previousNamedRois; }
    }
    ImageAccess(const ImageAccess&) = delete;
    ImageAccess& operator=(const ImageAccess&) = delete;
    ImageAccess(ImageAccess&&) = delete;
    ImageAccess& operator=(ImageAccess&&) = delete;
  };
}
#endif
