// Invocation-borrowed input images selected by declared OFX Clip identity.
#ifndef MONDRIAN_OPENFX_NAMED_INPUTS_H
#define MONDRIAN_OPENFX_NAMED_INPUTS_H
#include "render.h"
#include "image_domain.h"
#include "frame_time.h"
#include "ofxImageEffect.h"
#include "ofxPixels.h"
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <limits>
#include <string>
#include <string_view>
#include <vector>

#ifdef MONDRIAN_OPENFX_RUST_FLOAT_SCAN
extern "C" int mondrian_openfx_float_samples_are_finite(const void* samples, size_t count) noexcept;
#endif

namespace MondrianOpenFx {

// The Float32 ABI admits every finite IEEE value, including negative/HDR RGB.
// Inspect representation without changing pixels or relying on fast-math.
inline bool finiteFloatRgba(const void* pixel) noexcept {
  static_assert(std::numeric_limits<float>::is_iec559 && sizeof(float) == sizeof(uint32_t),
                "OFX Float32 requires IEEE binary32");
  uint32_t bits[4];
  static_assert(sizeof(bits) == sizeof(OfxRGBAColourF), "OFX RGBA has four packed float lanes");
  std::memcpy(bits, pixel, sizeof(bits));
  constexpr uint32_t exponent = 0x7f800000u;
  return (bits[0] & exponent) != exponent && (bits[1] & exponent) != exponent &&
         (bits[2] & exponent) != exponent && (bits[3] & exponent) != exponent;
}

inline bool finiteFloatRgbaSpan(const void* pixels, size_t count) noexcept {
#ifdef MONDRIAN_OPENFX_RUST_FLOAT_SCAN
  static_assert(sizeof(OfxRGBAColourF) == 4 * sizeof(float), "OFX RGBA has four packed float lanes");
  return mondrian_openfx_float_samples_are_finite(pixels, count * 4) != 0;
#else
  // The SDK's standalone C++ probes also build the host without linking Rust.
  const auto* bytes = static_cast<const unsigned char*>(pixels);
  for (size_t index = 0; index < count; ++index) {
    if (!finiteFloatRgba(bytes + index * sizeof(OfxRGBAColourF))) { return false; }
  }
  return true;
#endif
}

inline bool admitsFloatRgbaInput(const OfxRGBAColourF* pixels, size_t count, int alpha) noexcept {
  if (alpha != MONDRIAN_OPENFX_ALPHA_OPAQUE) { return finiteFloatRgbaSpan(pixels, count); }
  for (size_t index = 0; index < count; ++index) {
    const auto& pixel = pixels[index];
    if (!finiteFloatRgba(&pixel) || pixel.a != 1.0f) { return false; }
  }
  return true;
}

inline int componentsFromName(std::string_view name) noexcept {
  if (name == kOfxImageComponentRGBA) { return MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA; }
  if (name == kOfxImageComponentRGB) { return MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB; }
  if (name == kOfxImageComponentAlpha) { return MONDRIAN_OPENFX_FLOAT_COMPONENT_ALPHA; }
  return 0;
}

inline const char* componentName(int components) noexcept {
  switch (components) {
    case MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA: return kOfxImageComponentRGBA;
    case MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB: return kOfxImageComponentRGB;
    case MONDRIAN_OPENFX_FLOAT_COMPONENT_ALPHA: return kOfxImageComponentAlpha;
    default: return nullptr;
  }
}

inline int depthFromName(std::string_view name) noexcept {
  if (name == kOfxBitDepthFloat) { return MONDRIAN_OPENFX_DEPTH_FLOAT; }
  if (name == kOfxBitDepthHalf) { return MONDRIAN_OPENFX_DEPTH_HALF; }
  if (name == kOfxBitDepthShort) { return MONDRIAN_OPENFX_DEPTH_SHORT; }
  if (name == kOfxBitDepthByte) { return MONDRIAN_OPENFX_DEPTH_BYTE; }
  return 0;
}

inline size_t sampleBytes(int depth) noexcept {
  switch (depth) {
    case MONDRIAN_OPENFX_DEPTH_BYTE: return sizeof(uint8_t);
    case MONDRIAN_OPENFX_DEPTH_SHORT:
    case MONDRIAN_OPENFX_DEPTH_HALF: return sizeof(uint16_t);
    case MONDRIAN_OPENFX_DEPTH_FLOAT: return sizeof(float);
    default: return 0;
  }
}

inline size_t packedPixelBytes(int components, int depth) noexcept {
  return componentName(components) ? size_t(components) * sampleBytes(depth) : 0;
}

inline size_t floatComponentBytes(int components) noexcept {
  return packedPixelBytes(components, MONDRIAN_OPENFX_DEPTH_FLOAT);
}

inline uint16_t halfBits(const unsigned char* address) noexcept {
  uint16_t bits;
  std::memcpy(&bits, address, sizeof(bits));
  return bits;
}

inline bool finiteHalfSpan(const unsigned char* first, size_t bytes) noexcept {
  if (bytes % sizeof(uint16_t)) { return false; }
  // In each binary16 lane, adding one exponent step sets its sign bit
  // exactly when all exponent bits were set. The masked sum cannot carry
  // into the adjacent lane. memcpy also admits unaligned packed rows.
  constexpr uint64_t exponents = 0x7c007c007c007c00ULL;
  constexpr uint64_t steps = 0x0400040004000400ULL;
  constexpr uint64_t signs = 0x8000800080008000ULL;
  while (bytes >= sizeof(uint64_t)) {
    uint64_t lanes;
    std::memcpy(&lanes, first, sizeof(lanes));
    if (((lanes & exponents) + steps) & signs) { return false; }
    first += sizeof(lanes);
    bytes -= sizeof(lanes);
  }
  for (size_t offset = 0; offset < bytes; offset += sizeof(uint16_t)) {
    if ((halfBits(first + offset) & 0x7c00u) == 0x7c00u) { return false; }
  }
  return true;
}

// Compatibility viewport output already validated the complete binary16 region.
inline float promoteFiniteHalf(const unsigned char* address) noexcept {
  const uint16_t bits = halfBits(address);
  const uint32_t magnitude = bits & 0x7fffu;
  if (magnitude < 0x0400u) {
    const float subnormal = static_cast<float>(magnitude) * 0x1p-24f;
    return bits & 0x8000u ? -subnormal : subnormal;
  }
  // Normal values widen exactly: move the fraction from 10 to 23 bits
  // and translate the exponent bias from binary16 to binary32.
  const uint32_t result = (uint32_t(bits & 0x8000u) << 16) |
      ((magnitude << 13) + ((127u - 15u) << 23));
  float value;
  std::memcpy(&value, &result, sizeof(value));
  return value;
}

inline bool finiteFloatSample(float value) noexcept {
  uint32_t bits;
  std::memcpy(&bits, &value, sizeof(bits));
  return (bits & 0x7f800000u) != 0x7f800000u;
}

// Geometry/representation checks shared by the legacy Source and named inputs.
// Time/range identity is checked separately against the selected input.
inline bool admitsSourceView(const MondrianOpenFxSourceFrame& value, int alpha,
    double par, OfxPointD scale, const OfxRectI* requested = nullptr,
    int components = MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA,
    int depth = MONDRIAN_OPENFX_DEPTH_FLOAT) noexcept {
  const size_t pixelBytes = packedPixelBytes(components, depth);
  const size_t alignment = sampleBytes(depth);
  if (!std::isfinite(value.time) || !value.pixels || !pixelBytes ||
      reinterpret_cast<uintptr_t>(value.pixels) % alignment ||
      value.width <= 0 || value.height <= 0 ||
      value.width > kMaximumRasterAxis || value.height > kMaximumRasterAxis ||
      alpha < 0 || alpha > 2 || value.alpha != alpha ||
      !std::isfinite(par) || par <= 0.0 || value.pixelAspectRatio != par) { return false; }
  const int64_t right = int64_t(value.x) + value.width;
  const int64_t top = int64_t(value.y) + value.height;
  const auto& rod = value.rod;
  if (right > std::numeric_limits<int>::max() || top > std::numeric_limits<int>::max() ||
      rod.x1 >= rod.x2 || rod.y1 >= rod.y2 ||
      int64_t(rod.x2) - rod.x1 > kMaximumRasterAxis ||
      int64_t(rod.y2) - rod.y1 > kMaximumRasterAxis) { return false; }
  const OfxRectI wanted = requested ? *requested : OfxRectI{rod.x1, rod.y1, rod.x2, rod.y2};
  // Storage may extend beyond support. Expose only a supported, fully backed
  // view; keep the original allocation stride and full-span alias protection.
  if (wanted.x1 < rod.x1 || wanted.y1 < rod.y1 || wanted.x2 > rod.x2 || wanted.y2 > rod.y2 ||
      wanted.x1 >= wanted.x2 || wanted.y1 >= wanted.y2 || value.x > wanted.x1 ||
      value.y > wanted.y1 || right < wanted.x2 || top < wanted.y2) { return false; }
  if (!sourceSupportMatches({rod.x1, rod.y1, rod.x2, rod.y2}, value.canonical_rod, par, scale)) { return false; }
  const size_t bytes = size_t(value.width) * size_t(value.height) * pixelBytes;
  return bytes == value.bytes;
}

inline bool separateOutput(const MondrianOpenFxSourceFrame& view,
                           const void* output, size_t bytes) noexcept {
  if (!output) { return bytes == 0; }
  const uintptr_t read = reinterpret_cast<uintptr_t>(view.pixels);
  const uintptr_t write = reinterpret_cast<uintptr_t>(output);
  const uintptr_t maximum = std::numeric_limits<uintptr_t>::max();
  if (!bytes || view.bytes > maximum - read || bytes > maximum - write) { return false; }
  return read + view.bytes <= write || write + bytes <= read;
}

class NamedInputs {
public:
  enum class SamplingBinding { FixedPorts, CurrentSource };
  static constexpr size_t maximumInputs = 64;
  static constexpr size_t maximumAdditionalFrames = 256;
  struct Metadata {
    std::string name;
    double first, last;
    int alpha;
    double par;
    MondrianOpenFxSourceGeometry current;
    int components;
  };
private:
  struct Binding {
    Metadata metadata;
    const MondrianOpenFxNamedInput* borrowed = nullptr;
  };
  std::vector<Binding> _bindings;
  // A configured named layout may contain zero connected inputs (General).
  // Empty storage alone cannot select the legacy single-Source ABI.
  bool _configured = false;
  SamplingBinding _samplingBinding = SamplingBinding::FixedPorts;
  // Invocation-only writable publication span. Inputs may share read-only
  // backing with one another, but no image view may overlap this output.
  const void* _output = nullptr;
  size_t _outputBytes = 0;

  static bool stopped(const MondrianOpenFxInvocationControl* control) noexcept {
    return control && control->abort && control->abort(control->context);
  }
  static bool validName(const MondrianOpenFxNamedInput& input) noexcept {
    return input.clip_name && input.clip_name_length > 0 && input.clip_name_length <= 256 &&
        std::memchr(input.clip_name, 0, input.clip_name_length) == nullptr;
  }
  static bool nameMatches(const Metadata& metadata, const MondrianOpenFxNamedInput& input) noexcept {
    return validName(input) && metadata.name.size() == input.clip_name_length &&
        std::memcmp(metadata.name.data(), input.clip_name, input.clip_name_length) == 0;
  }
  const Binding* find(std::string_view name) const noexcept {
    for (const auto& binding : _bindings) {
      if (binding.metadata.name == name) { return &binding; }
    }
    return nullptr;
  }
  static const MondrianOpenFxSourceFrame* currentFrame(const MondrianOpenFxNamedInput& input,
                                                       double time) noexcept {
    for (size_t i = 0; i < input.frame_count; ++i) {
      if (input.frames[i].time == time) { return &input.frames[i]; }
    }
    return nullptr;
  }
  static MondrianOpenFxSourceGeometry geometryOf(const MondrianOpenFxSourceFrame& frame) noexcept {
    return {frame.time, frame.rod.x1, frame.rod.y1,
        frame.rod.x2 - frame.rod.x1, frame.rod.y2 - frame.rod.y1, frame.pixelAspectRatio,
        {frame.canonical_rod[0],frame.canonical_rod[1],frame.canonical_rod[2],frame.canonical_rod[3]}};
  }
  static bool validGeometry(const MondrianOpenFxSourceGeometry& value,
      double time, double par, OfxPointD scale) noexcept {
    const int64_t right = int64_t(value.x) + value.width;
    const int64_t top = int64_t(value.y) + value.height;
    return value.time == time && std::isfinite(time) && value.width >= 0 && value.height >= 0 &&
        value.width <= kMaximumRasterAxis && value.height <= kMaximumRasterAxis &&
        value.pixelAspectRatio == par &&
        right <= std::numeric_limits<int>::max() && top <= std::numeric_limits<int>::max() &&
        sourceSupportMatches({value.x, value.y, int(right), int(top)}, value.canonical_rod, par, scale);
  }
  static bool sameSpatialDomain(const MondrianOpenFxSourceGeometry& a,
                                const MondrianOpenFxSourceGeometry& b) noexcept {
    return a.x == b.x && a.y == b.y && a.width == b.width &&
        a.height == b.height && a.pixelAspectRatio == b.pixelAspectRatio &&
        std::equal(std::begin(a.canonical_rod), std::end(a.canonical_rod), b.canonical_rod);
  }
  static bool sameGeometry(const MondrianOpenFxSourceGeometry& a,
                           const MondrianOpenFxSourceGeometry& b) noexcept {
    return a.time == b.time && sameSpatialDomain(a, b);
  }
  template <class Pixel, class Validate>
  static bool validateSampleSpans(const MondrianOpenFxSourceFrame& view,
      const MondrianOpenFxInvocationControl* control, Validate valid) noexcept {
    const auto* pixels = static_cast<const Pixel*>(view.pixels);
    const size_t count = view.bytes / sizeof(Pixel);
    constexpr size_t chunk = 64 * 1024 / sizeof(Pixel);
    for (size_t start = 0; start < count; start += chunk) {
      if (stopped(control)) { return false; }
      if (!valid(pixels + start, std::min(chunk, count - start))) { return false; }
    }
    return true;
  }

  static bool validate(const MondrianOpenFxNamedInput& input, const Metadata& metadata,
      double time, OfxPointD scale, const MondrianOpenFxInvocationControl* control,
      size_t& bytes, size_t& additional, const void* output = nullptr,
      size_t outputBytes = 0, bool currentSourceSampling = false) noexcept {
    const double par = currentSourceSampling ? input.current.pixelAspectRatio : metadata.par;
    if (!nameMatches(metadata, input) || !admitsNominalFrameRange(input.first_frame, input.last_frame) ||
        !floatComponentBytes(input.components) || input.components != metadata.components ||
        (currentSourceSampling && input.alpha != metadata.alpha) || input.alpha < 0 || input.alpha > 2 ||
        !validGeometry(input.current, time, par, scale) ||
        (!input.frames && input.frame_count) || input.frame_count > maximumAdditionalFrames + 1) { return false; }
    const auto* current = currentFrame(input, time);
    const size_t count = input.frame_count - (current ? 1 : 0);
    if (count > maximumAdditionalFrames - additional) { return false; }
    additional += count;
    for (size_t i = 0; i < input.frame_count; ++i) {
      const auto& view = input.frames[i];
      if (stopped(control) || !std::isfinite(view.time) ||
          !admitsSourceView(view, input.alpha, par, scale, nullptr, input.components) ||
          (view.time == time && !sameGeometry(geometryOf(view), input.current)) ||
          !separateOutput(view, output, outputBytes) ||
          // This table only borrows views; the original caller admits all
          // simultaneous backing. Retain checked accounting, not a second
          // aggregate allocation policy that rejects legal large inputs.
          view.bytes > std::numeric_limits<size_t>::max() - bytes) { return false; }
      for (size_t previous = 0; previous < i; ++previous) {
        if (input.frames[previous].time == view.time) { return false; }
      }
      bytes += view.bytes;
      if (input.components == MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA) {
        const int alpha = input.alpha;
        if (!validateSampleSpans<OfxRGBAColourF>(view, control, [alpha](const auto* pixels, size_t count) {
          return admitsFloatRgbaInput(pixels, count, alpha);
        })) { return false; }
      } else {
        const bool opaqueAlpha = input.alpha == MONDRIAN_OPENFX_ALPHA_OPAQUE &&
            input.components == MONDRIAN_OPENFX_FLOAT_COMPONENT_ALPHA;
        if (!validateSampleSpans<float>(view, control, [opaqueAlpha](const float* pixels, size_t count) {
          return std::all_of(pixels, pixels + count, [opaqueAlpha](float value) {
            return finiteFloatSample(value) && (!opaqueAlpha || value == 1.0f);
          });
        })) { return false; }
      }
    }
    return !stopped(control);
  }
public:
  NamedInputs() = default;
  NamedInputs(const NamedInputs&) = delete;
  NamedInputs& operator=(const NamedInputs&) = delete;
  NamedInputs(NamedInputs&&) = default;
  NamedInputs& operator=(NamedInputs&&) = default;
  bool empty() const noexcept { return _bindings.empty(); }
  bool configured() const noexcept { return _configured; }
  size_t size() const noexcept { return _bindings.size(); }
  const Metadata* metadataAt(size_t index) const noexcept {
    return index < _bindings.size() ? &_bindings[index].metadata : nullptr;
  }
  const Metadata* metadata(std::string_view name) const noexcept {
    const auto* binding = find(name);
    return binding ? &binding->metadata : nullptr;
  }
  // Read only an explicit current borrow. An optional identity check must not
  // materialize a producer or fetch another frame just to attempt a copy.
  const MondrianOpenFxSourceFrame* boundFrame(const std::string& name, double time) const noexcept {
    const auto* binding = find(name);
    return binding && binding->borrowed ? currentFrame(*binding->borrowed, time) : nullptr;
  }
  // Called before native instance creation. Only metadata is owned; clearBorrowed
  // retires every source pointer/context at the original call's exit.
  bool configure(const MondrianOpenFxNamedInput* inputs, size_t count, double time, OfxPointD scale,
                 const MondrianOpenFxInvocationControl* control = nullptr,
                 SamplingBinding samplingBinding = SamplingBinding::FixedPorts) {
    if ((!inputs && count) || count > maximumInputs || !std::isfinite(time) || stopped(control)) { return false; }
    if (samplingBinding == SamplingBinding::CurrentSource &&
        (count != 1 || !validName(inputs[0]) || inputs[0].clip_name_length != 6 ||
         std::memcmp(inputs[0].clip_name, "Source", 6) != 0 ||
         inputs[0].components != MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA)) { return false; }
    std::vector<Binding> candidate;
    candidate.reserve(count);
    size_t bytes = 0, additional = 0;
    for (size_t i = 0; i < count; ++i) {
      const auto& input = inputs[i];
      if (!validName(input) || (!input.frames && input.frame_count) ||
          input.frame_count > maximumAdditionalFrames + 1) { return false; }
      Metadata metadata{std::string(input.clip_name, input.clip_name_length),
          input.first_frame, input.last_frame, input.alpha, input.current.pixelAspectRatio,
          input.current, input.components};
      for (const auto& previous : candidate) {
        if (previous.metadata.name == metadata.name) { return false; }
      }
      if (metadata.name == "Output" || !validate(input, metadata, time, scale, control, bytes, additional)) { return false; }
      candidate.push_back({std::move(metadata), &input});
    }
    _bindings.swap(candidate);
    _configured = true;
    _samplingBinding = samplingBinding;
    _output = nullptr; _outputBytes = 0;
    return true;
  }
  // Validate the complete connection configuration before publishing any borrow.
  // Names stay bound. Named ports retain PAR; their association follows an
  // upstream Clip edit and notifies the same instance after atomic admission.
  // The mandated current Source retains its separately prepared association and
  // follows the actual invocation's sampling after its context checks FrameInfo.
  // Nominal ranges are per-invocation upstream
  // facts and may change after a trim or a finite/unbounded source update.
  // No allocation, decoder, graph work or foreign plugin code is performed.
  bool bind(const MondrianOpenFxNamedInput* inputs, size_t count, double time, OfxPointD scale,
            const MondrianOpenFxInvocationControl* control = nullptr,
            const void* output = nullptr, size_t outputBytes = 0,
            bool* metadataChanged = nullptr) noexcept {
    if (!_configured || (!inputs && count) || count != _bindings.size() || !std::isfinite(time) || stopped(control)) { return false; }
    size_t bytes = 0, additional = 0;
    for (size_t i = 0; i < count; ++i) {
      const auto& input = inputs[i];
      for (size_t previous = 0; previous < i; ++previous) {
        if (input.clip_name_length == inputs[previous].clip_name_length && validName(input) &&
            std::memcmp(input.clip_name, inputs[previous].clip_name, input.clip_name_length) == 0) { return false; }
      }
      const Metadata* metadata = nullptr;
      for (const auto& binding : _bindings) {
        if (nameMatches(binding.metadata, input)) { metadata = &binding.metadata; break; }
      }
      if (!metadata || !validate(input, *metadata, time, scale, control, bytes, additional, output, outputBytes,
          _samplingBinding == SamplingBinding::CurrentSource)) { return false; }
    }
    if (stopped(control)) { return false; }
    _output = output; _outputBytes = outputBytes;
    bool changed = false;
    for (auto& binding : _bindings) {
      for (size_t i = 0; i < count; ++i) {
        if (!nameMatches(binding.metadata, inputs[i])) { continue; }
        binding.borrowed = &inputs[i];
        const auto& next = inputs[i].current;
        const auto& previous = binding.metadata.current;
        changed = changed || binding.metadata.alpha != inputs[i].alpha || !sameSpatialDomain(next, previous) ||
            binding.metadata.first != inputs[i].first_frame ||
            binding.metadata.last != inputs[i].last_frame;
        binding.metadata.first = inputs[i].first_frame;
        binding.metadata.last = inputs[i].last_frame;
        binding.metadata.alpha = inputs[i].alpha;
        binding.metadata.par = next.pixelAspectRatio;
        binding.metadata.current = next;
        break;
      }
    }
    if (metadataChanged) { *metadataChanged = changed; }
    return true;
  }
  void clearBorrowed() noexcept {
    for (auto& binding : _bindings) { binding.borrowed = nullptr; }
    _output = nullptr; _outputBytes = 0;
  }
  // Full-image storage is selected only after preferences/RoD. Rebind its write
  // span without replaying input preparation or changing immutable metadata.
  bool bindOutputTarget(const void* output, size_t bytes) noexcept {
    for (const auto& binding : _bindings) {
      if (!binding.borrowed) { return false; }
      for (size_t i = 0; i < binding.borrowed->frame_count; ++i) {
        if (!separateOutput(binding.borrowed->frames[i], output, bytes)) { return false; }
      }
    }
    _output = output; _outputBytes = bytes;
    return true;
  }
  bool hasTemporalSource(const std::string& name, double time) const noexcept {
    const auto* binding = find(name);
    if (!binding || !binding->borrowed) { return false; }
    const auto& input = *binding->borrowed;
    return input.frame_count > (currentFrame(input, time) ? 1u : 0u) ||
        (input.provider && input.provider->fetch && !input.provider->repack_only);
  }
  // Namespacing is independent from input-array order and provider ordinals.
  size_t ordinal(const std::string& name) const noexcept {
    const auto* binding = find(name);
    return binding ? size_t(binding - _bindings.data()) + 1 : 0;
  }
  bool admitsMappedLayout(const std::string& name, int components,
                          int depth = MONDRIAN_OPENFX_DEPTH_FLOAT) const noexcept {
    const auto* binding = find(name);
    return binding && packedPixelBytes(components, depth) &&
        ((depth == MONDRIAN_OPENFX_DEPTH_FLOAT && components == binding->metadata.components) ||
         (binding->borrowed && binding->borrowed->provider && binding->borrowed->provider->fetch));
  }
  bool frame(const std::string& name, double time, double currentTime, OfxPointD scale,
      MondrianOpenFxSourceFrame& view, size_t& index, int* failure = nullptr,
      const OfxRectI* requested = nullptr, int components = 0,
      int depth = MONDRIAN_OPENFX_DEPTH_FLOAT) const noexcept {
    if (failure) { *failure = kOfxStatFailed; }
    const auto* binding = find(name);
    // FrameRange describes the upstream clip; the actual producer determines
    // availability at this exact request time, including outside that metadata.
    if (!binding || !binding->borrowed || !std::isfinite(time)) { return false; }
    const auto& current = binding->metadata.current;
    if (current.time == time && (!current.width || !current.height)) { return false; }
    const auto& input = *binding->borrowed;
    if (!components) { components = input.components; }
    if (!packedPixelBytes(components, depth)) { return false; }
    size_t additional = 0;
    for (size_t i = 0; i < input.frame_count; ++i) {
      const auto& candidate = input.frames[i];
      const bool current = candidate.time == currentTime;
      if (!current) { ++additional; }
      if (candidate.time == time && components == input.components && depth == MONDRIAN_OPENFX_DEPTH_FLOAT) {
        if (!admitsSourceView(candidate, binding->metadata.alpha, binding->metadata.par, scale,
                              requested, components)) { return false; }
        view = candidate; index = current ? 0 : additional; return true;
      }
    }
    const auto* provider = input.provider;
    if (!provider || !provider->fetch ||
        (provider->repack_only && !currentFrame(input, time))) { return false; }
    MondrianOpenFxSourceFrame candidate{};
    size_t supplied = 0;
    const MondrianOpenFxSourceBounds region = requested ?
        MondrianOpenFxSourceBounds{requested->x1, requested->y1, requested->x2, requested->y2} : MondrianOpenFxSourceBounds{};
    const int status = requested && provider->fetch_region ?
        provider->fetch_region(provider->context, time, components, depth, &region, &candidate, &supplied) :
        provider->fetch(provider->context, time, components, depth, &candidate, &supplied);
    if (status != kOfxStatOK) {
      if (failure && status == kOfxStatErrMemory) { *failure = status; }
      return false;
    }
    if (candidate.time != time || supplied <= additional || supplied > maximumAdditionalFrames ||
        !admitsSourceView(candidate, binding->metadata.alpha, binding->metadata.par, scale,
                          requested, components, depth) ||
        !separateOutput(candidate, _output, _outputBytes)) { return false; }
    view = candidate; index = supplied; return true;
  }
  bool geometry(const std::string& name, double time, double currentTime, OfxPointD scale,
      MondrianOpenFxSourceGeometry& geometry, int* failure = nullptr) const noexcept {
    if (failure) { *failure = kOfxStatFailed; }
    const auto* binding = find(name);
    if (!binding || !std::isfinite(time)) { return false; }
    if (binding->metadata.current.time == time) { geometry = binding->metadata.current; return true; }
    if (!binding->borrowed) { return false; }
    const auto& input = *binding->borrowed;
    if (const auto* known = currentFrame(input, time)) { geometry = geometryOf(*known); return true; }
    if (input.provider && input.provider->repack_only) { return false; }
    if (!input.provider || !input.provider->geometry) {
      MondrianOpenFxSourceFrame image{}; size_t index = 0;
      if (!frame(name, time, currentTime, scale, image, index, failure)) { return false; }
      geometry = geometryOf(image); return true;
    }
    MondrianOpenFxSourceGeometry value{};
    const int status = input.provider->geometry(input.provider->context, time, &value);
    if (status != kOfxStatOK) {
      if (failure && status == kOfxStatErrMemory) { *failure = status; }
      return false;
    }
    if (!validGeometry(value, time, binding->metadata.par, scale)) { return false; }
    geometry = value; return true;
  }
};
}
#endif
