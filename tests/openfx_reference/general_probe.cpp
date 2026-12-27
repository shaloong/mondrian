// SPDX-License-Identifier: BSD-3-Clause
// Owned independent General-context image-suite consumer, not vendor evidence.
#include "ofxCore.h"
#include "ofxImageEffect.h"
#include "ofxParam.h"
#include "ofxProperty.h"
#include "ofxTimeLine.h"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#include <memory>
#include <limits>
#include <string>
#include <chrono>
#include <fstream>
#include <thread>

namespace {
OfxHost* host = nullptr;
const OfxPropertySuiteV1* property = nullptr;
const OfxImageEffectSuiteV1* image = nullptr;
const OfxParameterSuiteV1* parameter = nullptr;
const OfxTimeLineSuiteV1* timeline = nullptr;
constexpr const char* names[]{"Backdrop", "Foreground", "Detail"};
bool disconnectedInputs() { const auto* m = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE"); return m && !std::strcmp(m, "disconnected"); }
bool upstreamInputs() { const auto* m = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE"); return m && !std::strcmp(m, "upstream"); }
bool requiredAlphaMask() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return mode && std::strcmp(mode, "required-alpha-mask") == 0;
}
bool switchInputComponents() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return mode && std::strcmp(mode, "switch-input-components") == 0;
}
bool integerInput() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return mode && std::strcmp(mode, "short-input") == 0;
}
bool halfInputOutput() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return mode && std::strcmp(mode, "half-input-output") == 0;
}
bool rgbInput() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return halfInputOutput() || integerInput() || switchInputComponents() ||
      (mode && std::strcmp(mode, "rgb-input") == 0);
}
bool alphaMask() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return requiredAlphaMask() || (mode && std::strcmp(mode, "alpha-mask") == 0);
}
const char* maskName() { return requiredAlphaMask() ? "RequiredMask" : "OptionalMask"; }
bool queryDomain() { const auto* m = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE"); return m && !std::strcmp(m, "domain-query"); }
bool sourceFreeHalf() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return mode && (std::strcmp(mode, "source-free-half") == 0 ||
      std::strcmp(mode, "source-free-half-emission") == 0);
}
bool halfEmission() {
  const char* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return mode && std::strcmp(mode, "source-free-half-emission") == 0;
}
bool sourceFree() {
  const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
  return queryDomain() || disconnectedInputs() || sourceFreeHalf() ||
      (mode && std::strcmp(mode, "source-free") == 0);
}
bool zeroInputs() { const auto* m = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE"); return sourceFree() || (m && !std::strcmp(m, "zero")); }
bool wideOutput() { const auto* m = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE"); return m && !std::strcmp(m, "wide"); }
bool rangeUpdates() { const auto* m = std::getenv("MONDRIAN_OPENFX_GENERAL_RANGE_UPDATES"); return m && !std::strcmp(m, "1"); }
bool domainCase(const char* expected) {
  const auto* value = std::getenv("MONDRIAN_OPENFX_GENERAL_DOMAIN_CASE");
  return value && !std::strcmp(value, expected);
}
const char* packedOutput(double parameter) {
  if (domainCase("only-rgb")) { return kOfxImageComponentRGB; }
  if (domainCase("only-alpha")) { return kOfxImageComponentAlpha; }
  if (domainCase("switch-components")) {
    return parameter < .5 ? kOfxImageComponentRGB : kOfxImageComponentAlpha;
  }
  return nullptr;
}
bool badDomainCase() {
  return domainCase("missing") || domainCase("partial") || domainCase("nan") ||
      domainCase("reversed") || domainCase("dimension") || domainCase("failed") || domainCase("memory") || domainCase("infinite_point");
}
void setHost(OfxHost* value) { host = value; }
struct Instance {
  OfxImageClipHandle inputs[3]{}, output = nullptr, mask = nullptr;
  OfxRectD detail{};
  double detailTime = 2.25;
  bool zero = false;
  bool domainReady = false;
  double domain[2]{}, timelineBounds[2]{};
  int renders = 0, parameterChanges = 0;
  std::string previousInputImage;
};
bool authoredValue(OfxImageEffectHandle effect, double& value) {
  OfxParamSetHandle set = nullptr; OfxParamHandle param = nullptr;
  return image->getParamSet(effect, &set) == kOfxStatOK &&
      parameter->paramGetHandle(set, "Transition", &param, nullptr) == kOfxStatOK &&
      parameter->paramGetValue(param, &value) == kOfxStatOK;
}
const char* selectedInputComponents(OfxImageEffectHandle effect) {
  if (!switchInputComponents()) { return kOfxImageComponentRGB; }
  double value = 0;
  if (!authoredValue(effect, value)) { return nullptr; }
  return value < .5 ? kOfxImageComponentRGB :
      value < .75 ? kOfxImageComponentAlpha : kOfxImageComponentRGBA;
}
Instance* data(OfxImageEffectHandle effect) {
  OfxPropertySetHandle props = nullptr; void* value = nullptr;
  if (image->getPropertySet(effect, &props) != kOfxStatOK ||
      property->propGetPointer(props, kOfxPropInstanceData, 0, &value) != kOfxStatOK) { return nullptr; }
  return static_cast<Instance*>(value);
}
struct Picture {
  OfxPropertySetHandle handle = nullptr;
  void* pixels = nullptr; int row = 0, bounds[4]{}, channels = 0, scalarBytes = 0; double par = 0;
  std::string uid, alpha;
  ~Picture() { if (handle) { image->clipReleaseImage(handle); } }
  bool fetch(OfxImageClipHandle clip, double time, const OfxRectD* region = nullptr,
             const char* expectedComponents = kOfxImageComponentRGBA,
             const char* expectedDepth = kOfxBitDepthFloat) {
    char* identifier = nullptr; char* premultiplication = nullptr; char* depth = nullptr; char* components = nullptr;
    if (image->clipGetImage(clip, time, region, &handle) != kOfxStatOK || !handle ||
        property->propGetPointer(handle, kOfxImagePropData, 0, &pixels) != kOfxStatOK || !pixels ||
        property->propGetInt(handle, kOfxImagePropRowBytes, 0, &row) != kOfxStatOK ||
        property->propGetIntN(handle, kOfxImagePropBounds, 4, bounds) != kOfxStatOK ||
        property->propGetDouble(handle, kOfxImagePropPixelAspectRatio, 0, &par) != kOfxStatOK ||
        property->propGetString(handle, kOfxImagePropUniqueIdentifier, 0, &identifier) != kOfxStatOK || !identifier ||
        property->propGetString(handle, kOfxImageEffectPropPreMultiplication, 0, &premultiplication) != kOfxStatOK || !premultiplication ||
        property->propGetString(handle, kOfxImageEffectPropPixelDepth, 0, &depth) != kOfxStatOK || !depth || std::strcmp(depth, expectedDepth) ||
        property->propGetString(handle, kOfxImageEffectPropComponents, 0, &components) != kOfxStatOK ||
        !components || std::strcmp(components, expectedComponents)) { return false; }
    channels = std::strcmp(expectedComponents, kOfxImageComponentAlpha) == 0 ? 1
             : std::strcmp(expectedComponents, kOfxImageComponentRGB) == 0 ? 3 : 4;
    scalarBytes = std::strcmp(expectedDepth, kOfxBitDepthFloat) == 0 ? sizeof(float) : sizeof(uint16_t);
    const auto width = int64_t(bounds[2]) - bounds[0];
    if (width <= 0 || bounds[3] <= bounds[1] ||
        std::abs(int64_t(row)) < width * channels * int64_t(scalarBytes)) { return false; }
    uid = identifier; alpha = premultiplication; return true;
  }
  char* address(int x, int y) const {
    return static_cast<char*>(pixels) + (y - bounds[1]) * row + channels * scalarBytes * (x - bounds[0]);
  }
  float* at(int x, int y) const { return reinterpret_cast<float*>(address(x, y)); }
  uint16_t laneBits16(int x, int y, int channel) const {
    uint16_t value;
    std::memcpy(&value, address(x, y) + channel * scalarBytes, sizeof(value));
    return value;
  }
  float lane(int x, int y, int channel) const {
    if (scalarBytes == sizeof(float)) { return at(x, y)[channel]; }
    return static_cast<float>(laneBits16(x, y, channel)) / 65535.0f;
  }
  float sample(double x, double y, double sx, double sy, int lane) const {
    const int px = int(std::floor(x * sx / par)), py = int(std::floor(y * sy));
    return px < bounds[0] || px >= bounds[2] || py < bounds[1] || py >= bounds[3] ? 0 : at(px, py)[lane];
  }
  bool knownAlpha() const {
    return alpha == kOfxImageUnPreMultiplied || alpha == kOfxImagePreMultiplied || alpha == kOfxImageOpaque;
  }
  bool sampleStraight(double x, double y, double sx, double sy, int lane, float& value) const {
    value = sample(x, y, sx, sy, lane);
    if (alpha == kOfxImagePreMultiplied) {
      const float coverage = sample(x, y, sx, sy, 3);
      // This probe's straight-RGB algorithm cannot represent zero-alpha emission.
      // Refuse that unsupported input instead of silently discarding its energy.
      if (coverage == 0) { return value == 0; }
      value /= coverage;
    }
    return std::isfinite(value);
  }
};
// Request coordinates are canonical. The returned storage may cover more
// than the clipped request. Check the advertised grid and the valid pixels.
bool sameRegionalPixels(const Picture& full, const Picture& first, const Picture& second,
                        OfxRectD region, OfxRectD clipRod, const double* scale) {
  if (first.handle == second.handle || full.par <= 0 || full.par != first.par ||
      full.par != second.par || full.alpha != first.alpha || full.alpha != second.alpha ||
      region.x1 >= clipRod.x1 || region.x2 <= clipRod.x1) { return false; }
  const auto toPixels = [&](OfxRectD rect) {
    return std::array<double, 4>{
        std::floor(rect.x1 * scale[0] / full.par),
        std::floor(rect.y1 * scale[1]),
        std::ceil(rect.x2 * scale[0] / full.par),
        std::ceil(rect.y2 * scale[1])};
  };
  const auto expectedRod = toPixels(clipRod);
  const auto requested = toPixels({std::max(region.x1, clipRod.x1),
                                  std::max(region.y1, clipRod.y1),
                                  std::min(region.x2, clipRod.x2),
                                  std::min(region.y2, clipRod.y2)});
  if (!(requested[0] < requested[2] && requested[1] < requested[3])) { return false; }
  for (const auto* view : {&full, &first, &second}) {
    std::array<int, 4> rod{};
    double imageScale[2]{};
    const auto rowWidth = int64_t(view->bounds[2]) - view->bounds[0];
    if (property->propGetIntN(view->handle, kOfxImagePropRegionOfDefinition, 4, rod.data()) != kOfxStatOK ||
        property->propGetDoubleN(view->handle, kOfxImageEffectPropRenderScale, 2, imageScale) != kOfxStatOK ||
        !std::equal(rod.begin(), rod.end(), expectedRod.begin()) ||
        imageScale[0] != scale[0] || imageScale[1] != scale[1] ||
        view->bounds[0] < rod[0] || view->bounds[1] < rod[1] ||
        view->bounds[2] > rod[2] || view->bounds[3] > rod[3] ||
        view->bounds[0] > requested[0] || view->bounds[1] > requested[1] ||
        view->bounds[2] < requested[2] || view->bounds[3] < requested[3] ||
        std::abs(int64_t(view->row)) < rowWidth * int64_t(4 * sizeof(float))) { return false; }
  }
  bool hasCoverage = false;
  for (int y = int(requested[1]); y < requested[3]; ++y) {
    for (int x = int(requested[0]); x < requested[2]; ++x) {
      const auto* pixel = full.at(x, y);
      if (std::memcmp(pixel, first.at(x, y), 4 * sizeof(float)) ||
          std::memcmp(pixel, second.at(x, y), 4 * sizeof(float))) { return false; }
      hasCoverage |= pixel[3] > 0;
    }
  }
  return hasCoverage;
}
bool connected(OfxImageEffectHandle effect, const char* name, bool expected, OfxImageClipHandle* clip = nullptr) {
  OfxImageClipHandle value = nullptr; OfxPropertySetHandle props = nullptr; int yes = -1;
  if (image->clipGetHandle(effect, name, &value, &props) != kOfxStatOK ||
      property->propGetInt(props, kOfxImageClipPropConnected, 0, &yes) != kOfxStatOK || yes != int(expected)) { return false; }
  if (clip) { *clip = value; } return true;
}
bool expectedDomain(OfxImageEffectHandle effect, double (&range)[2]) {
  auto* instance = data(effect); if (!instance) { return false; }
  if (domainCase("single")) { range[0] = range[1] = 0; return true; }
  if (domainCase("unbounded")) { range[0] = -std::numeric_limits<double>::infinity(); range[1] = -range[0]; return true; }
  if (domainCase("handled")) {
    OfxParamSetHandle set = nullptr; OfxParamHandle value = nullptr; double current = 0;
    if (image->getParamSet(effect, &set) != kOfxStatOK ||
        parameter->paramGetHandle(set, "Transition", &value, nullptr) != kOfxStatOK ||
        parameter->paramGetValue(value, &current) != kOfxStatOK) { return false; }
    range[0] = current - .5; range[1] = current + 1.5; return true;
  }
  bool required = false;
  range[0] = -std::numeric_limits<double>::infinity(); range[1] = -range[0];
  if (!instance->zero) {
    for (auto* input : instance->inputs) {
      if (!input) { continue; } // The RGB fixture declares a single input.
      OfxPropertySetHandle props = nullptr; int optional = -1; double available[2]{};
      if (image->clipGetPropertySet(input, &props) != kOfxStatOK ||
          property->propGetInt(props, kOfxImageClipPropOptional, 0, &optional) != kOfxStatOK) { return false; }
      if (optional) { continue; }
      if (property->propGetDoubleN(props, kOfxImageEffectPropFrameRange, 2, available) != kOfxStatOK) { return false; }
      range[0] = required ? std::min(range[0], available[0]) : available[0];
      range[1] = required ? std::max(range[1], available[1]) : available[1]; required = true;
    }
  }
  return true;
}
OfxStatus timeDomain(OfxImageEffectHandle effect, OfxPropertySetHandle in, OfxPropertySetHandle out) {
  auto* instance = data(effect);
  if (!instance || in || !out || !expectedDomain(effect, instance->domain) ||
      timeline->getTimeBounds(effect, &instance->timelineBounds[0], &instance->timelineBounds[1]) != kOfxStatOK) { return kOfxStatFailed; }
  instance->domainReady = true;
  if (rangeUpdates()) {
    double current = 0, available[2]{}, unmapped[2]{}; OfxPropertySetHandle props = nullptr;
    if (instance->zero || timeline->getTime(effect, &current) != kOfxStatOK ||
        image->clipGetPropertySet(instance->inputs[2], &props) != kOfxStatOK ||
        property->propGetDoubleN(props, kOfxImageEffectPropFrameRange, 2, available) != kOfxStatOK ||
        property->propGetDoubleN(props, kOfxImageEffectPropUnmappedFrameRange, 2, unmapped) != kOfxStatOK) { return kOfxStatFailed; }
    const double infinity = std::numeric_limits<double>::infinity();
    const double first = current >= 4 ? -infinity : 0, last = current >= 4 ? infinity : 1;
    if (available[0] != first || available[1] != last || unmapped[0] != first || unmapped[1] != last) { return kOfxStatFailed; }
  }
  if (domainCase("failed")) { return kOfxStatFailed; }
  if (domainCase("memory")) { return kOfxStatErrMemory; }
  if (domainCase("missing")) { return kOfxStatOK; }
  if (domainCase("infinite_point")) {
    const double invalid[]{std::numeric_limits<double>::infinity(), std::numeric_limits<double>::infinity()};
    return property->propSetDoubleN(out, kOfxImageEffectPropFrameRange, 2, invalid);
  }
  if (domainCase("partial")) { return property->propSetDouble(out, kOfxImageEffectPropFrameRange, 0, -4); }
  if (domainCase("dimension")) {
    const double invalid[]{-4, 9, 20}; return property->propSetDoubleN(out, kOfxImageEffectPropFrameRange, 3, invalid);
  }
  if (domainCase("nan") || domainCase("reversed")) {
    const double invalid[]{domainCase("nan") ? std::numeric_limits<double>::quiet_NaN() : 9, -4};
    return property->propSetDoubleN(out, kOfxImageEffectPropFrameRange, 2, invalid);
  }
  if (domainCase("handled") || domainCase("single") || domainCase("unbounded")) {
    return property->propSetDoubleN(out, kOfxImageEffectPropFrameRange, 2, instance->domain);
  }
  // ReplyDefault must discard a plugin's residual writes, including a bad range.
  const double residual[]{19, -23};
  if (property->propSetDoubleN(out, kOfxImageEffectPropFrameRange, 2, residual) != kOfxStatOK) { return kOfxStatFailed; }
  return kOfxStatReplyDefault;
}
// Owned-test-only rendezvous. The 40-byte arm contains an eight-byte magic,
// a 16-byte per-attempt token, then little-endian time/author double bits.
// Witnesses append the actual worker's 36-byte nonce. Ordinary runs do no I/O.
OfxStatus pauseForRenderAbort(OfxImageEffectHandle effect, double time, double authored) {
  const char* path = std::getenv("MONDRIAN_OPENFX_GENERAL_RENDER_GATE");
  if (!path) { return kOfxStatOK; }
  std::ifstream arm(path, std::ios::binary);
  if (!arm.is_open()) { return kOfxStatOK; }
  std::array<char, 40> value{};
  arm.read(value.data(), value.size());
  if (arm.gcount() != value.size() || arm.peek() != std::char_traits<char>::eof() ||
      std::memcmp(value.data(), "MOFXGATE", 8)) { return kOfxStatFailed; }
  arm.close(); // The caller can disarm while Render remains live, also on Windows.
  const auto matches = [&](size_t offset, double expected) {
    static_assert(sizeof(double) == sizeof(uint64_t) && std::numeric_limits<double>::is_iec559);
    uint64_t actual = 0, bits = 0;
    for (size_t i = 0; i < 8; ++i) {
      actual |= uint64_t(static_cast<unsigned char>(value[offset + i])) << (i * 8);
    }
    std::memcpy(&bits, &expected, sizeof(bits));
    return actual == bits;
  };
  if (!matches(24, time) || !matches(32, authored)) { return kOfxStatOK; }
  const auto* owner = std::getenv("MONDRIAN_INTERNAL_OPENFX_NONCE");
  if (!owner || std::strlen(owner) != 36) { return kOfxStatFailed; }
  constexpr char hex[] = "0123456789abcdef";
  std::string token;
  token.reserve(32);
  for (size_t i = 8; i < 24; ++i) {
    const auto byte = static_cast<unsigned char>(value[i]);
    token += hex[byte >> 4]; token += hex[byte & 15];
  }
  const auto witness = [&](const char* suffix, const char* magic) {
    std::ofstream output(std::string(path) + "." + token + suffix, std::ios::binary | std::ios::trunc);
    output.write(magic, 8);
    output.write(value.data() + 8, value.size() - 8);
    output.write(owner, 36);
    output.close();
    return bool(output);
  };
  if (!witness(".entered", "MOFXENTR")) { return kOfxStatFailed; }
  for (int poll = 0; poll < 2000; ++poll) {
    if (image->abort(effect)) {
      // A killed worker cannot produce this same-attempt cooperative witness.
      if (!witness(".aborted", "MOFXABRT")) { return kOfxStatFailed; }
      return kOfxStatFailed;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(2));
  }
  return kOfxStatFailed; // A broken gate is never an ordinary successful Render.
}
OfxStatus renderMask(OfxImageClipHandle mask, const Picture& output, double time,
                     const double* scale, const int* window) {
  OfxPropertySetHandle props = nullptr;
  char* mapped = nullptr;
  char* unmapped = nullptr;
  if (image->clipGetPropertySet(mask, &props) != kOfxStatOK ||
      property->propGetString(props, kOfxImageEffectPropComponents, 0, &mapped) != kOfxStatOK ||
      !mapped || std::strcmp(mapped, kOfxImageComponentAlpha) ||
      property->propGetString(props, kOfxImageClipPropUnmappedComponents, 0, &unmapped) != kOfxStatOK ||
      !unmapped || std::strcmp(unmapped, kOfxImageComponentRGBA)) { return kOfxStatFailed; }
  constexpr double history = .25;
  OfxRectD currentRod{}, previousRod{};
  if (image->clipGetRegionOfDefinition(mask, time, &currentRod) != kOfxStatOK ||
      image->clipGetRegionOfDefinition(mask, time - history, &previousRod) != kOfxStatOK ||
      previousRod.x1 >= 0 || previousRod.y1 >= 0) { return kOfxStatFailed; }
  const OfxRectD region{window[0] * output.par / scale[0], window[1] / scale[1],
                        window[2] * output.par / scale[0], window[3] / scale[1]};
  Picture current, tile, previous;
  if (!current.fetch(mask, time, &currentRod, kOfxImageComponentAlpha) ||
      !tile.fetch(mask, time - history, &region, kOfxImageComponentAlpha) ||
      !previous.fetch(mask, time - history, &previousRod, kOfxImageComponentAlpha) ||
      tile.handle == previous.handle || tile.uid != previous.uid || current.uid == previous.uid ||
      tile.par != output.par || previous.par != tile.par || current.par != tile.par) {
    return kOfxStatFailed;
  }
  for (const auto* picture : {&current, &tile, &previous}) {
    if (picture->bounds[0] > window[0] || picture->bounds[1] > window[1] ||
        picture->bounds[2] < window[2] || picture->bounds[3] < window[3]) { return kOfxStatFailed; }
  }
  for (int y = window[1]; y < window[3]; ++y) {
    for (int x = window[0]; x < window[2]; ++x) {
      const float prior = *tile.at(x, y);
      if (prior != *previous.at(x, y)) { return kOfxStatFailed; }
      auto* pixel = output.at(x, y);
      pixel[0] = *current.at(x, y);
      pixel[1] = prior;
      pixel[2] = -3.f;
      pixel[3] = .75f;
    }
  }
  return kOfxStatOK;
}

OfxStatus renderPackedInput(OfxImageEffectHandle effect, Instance& instance,
                            const Picture& output, double time) {
  const auto input = instance.inputs[0];
  const auto* components = selectedInputComponents(effect);
  if (!components) { return kOfxStatFailed; }
  OfxPropertySetHandle props = nullptr;
  char* unmapped = nullptr;
  OfxRectD rod{};
  const OfxRectD region{0, 0, 4, 3};
  Picture current, previous, tile;
  const bool half = halfInputOutput();
  const auto* depth = half ? kOfxBitDepthHalf : integerInput() ? kOfxBitDepthShort : kOfxBitDepthFloat;
  if (image->clipGetPropertySet(input, &props) != kOfxStatOK ||
      property->propGetString(props, kOfxImageClipPropUnmappedComponents, 0, &unmapped) != kOfxStatOK ||
      !unmapped || std::strcmp(unmapped, kOfxImageComponentRGBA) ||
      image->clipGetRegionOfDefinition(input, time - .25, &rod) != kOfxStatOK ||
      rod.x1 != -1 || rod.y1 != -1 || rod.x2 != 5 || rod.y2 != 4 ||
      !current.fetch(input, time, nullptr, components, depth) ||
      !tile.fetch(input, time - .25, &region, components, depth) ||
      !previous.fetch(input, time - .25, nullptr, components, depth) ||
      tile.handle == previous.handle || tile.uid != previous.uid || current.uid == previous.uid ||
      current.row != -6 * current.channels * current.scalarBytes || previous.row != current.row ||
      tile.row != -4 * current.channels * current.scalarBytes) { return kOfxStatFailed; }
  if (switchInputComponents() && instance.renders != 0 &&
      (instance.previousInputImage.empty() || instance.previousInputImage == current.uid)) {
    return kOfxStatFailed;
  }
  const int full[]{-1, -1, 5, 4}, crop[]{0, 0, 4, 3};
  const auto* expectedAlpha = current.channels == 3 ? kOfxImageOpaque :
      time < 4 ? kOfxImagePreMultiplied : kOfxImageUnPreMultiplied;
  for (const auto* picture : {&current, &previous, &tile}) {
    if (picture->alpha != expectedAlpha ||
        !std::equal(picture->bounds, picture->bounds + 4, picture == &tile ? crop : full)) {
      return kOfxStatFailed;
    }
  }
  for (int y = 0; y < 3; ++y) {
    for (int x = 0; x < 4; ++x) {
      for (int lane = 0; lane < tile.channels; ++lane) {
        const bool identical = half ? tile.laneBits16(x, y, lane) == previous.laneBits16(x, y, lane)
                                   : tile.lane(x, y, lane) == previous.lane(x, y, lane);
        if (!identical) { return kOfxStatFailed; }
      }
      if (half) {
        const uint16_t rgba[]{current.laneBits16(x, y, 0), tile.laneBits16(x, y, 1),
                              tile.laneBits16(x, y, 2), 0x3800};
        std::memcpy(output.address(x, y), rgba, sizeof(rgba));
        continue;
      }
      auto* pixel = output.at(x, y);
      pixel[0] = current.lane(x, y, 0);
      pixel[1] = tile.lane(x, y, tile.channels == 1 ? 0 : 1);
      pixel[2] = tile.channels == 1 ? -3.f : tile.lane(x, y, 2);
      pixel[3] = .5f;
    }
  }
  ++instance.renders;
  instance.previousInputImage.clear();
  return kOfxStatOK;
}

OfxStatus render(OfxImageEffectHandle effect, OfxPropertySetHandle in) {
  auto* instance = data(effect); if (!instance) { return kOfxStatFailed; }
  if (!badDomainCase()) {
    OfxPropertySetHandle props = nullptr; double mapped[2]{}, unmapped[2]{}, expected[2]{}, bounds[2]{};
    if (!instance->domainReady || !expectedDomain(effect, expected) ||
        image->clipGetPropertySet(instance->output, &props) != kOfxStatOK ||
        property->propGetDoubleN(props, kOfxImageEffectPropFrameRange, 2, mapped) != kOfxStatOK ||
        property->propGetDoubleN(props, kOfxImageEffectPropUnmappedFrameRange, 2, unmapped) != kOfxStatOK ||
        timeline->getTimeBounds(effect, &bounds[0], &bounds[1]) != kOfxStatOK) { return kOfxStatFailed; }
    for (int i = 0; i < 2; ++i) {
      if (mapped[i] != expected[i] || unmapped[i] != expected[i] || bounds[i] != instance->timelineBounds[i]) { return kOfxStatFailed; }
    }
    instance->domainReady = false; // A second Render must query fresh metadata.
  }
  double time = 0, scale[2]{}; int window[4]{};
  if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
      property->propGetDoubleN(in, kOfxImageEffectPropRenderScale, 2, scale) != kOfxStatOK ||
      property->propGetIntN(in, kOfxImageEffectPropRenderWindow, 4, window) != kOfxStatOK) { return kOfxStatFailed; }
  Picture out, a, again, currentB, b, c, tile, repeatedTile;
  const OfxRectD region{-12.5, 42.5, 44.5, 62.5};
  const char* regional = std::getenv("MONDRIAN_OPENFX_GENERAL_REGIONAL_FETCH");
  const bool regionalFetch = upstreamInputs() && regional && !std::strcmp(regional, "1");
  const char* exactDetail = std::getenv("MONDRIAN_OPENFX_GENERAL_EXACT_DETAIL_ROD");
  const bool checkDetail = upstreamInputs() && exactDetail && !std::strcmp(exactDetail, "1");
  double queryValue = 0;
  if (queryDomain() && !authoredValue(effect, queryValue)) { return kOfxStatFailed; }
  const auto* packed = queryDomain() ? packedOutput(queryValue) : nullptr;
  const bool emission = halfEmission();
  const char* expectedAlpha = packed
      ? (std::strcmp(packed, kOfxImageComponentRGB) == 0 ? kOfxImageOpaque : kOfxImageUnPreMultiplied)
      : queryDomain() ? (queryValue < .5 ? kOfxImagePreMultiplied : kOfxImageOpaque)
                      : emission ? kOfxImagePreMultiplied : kOfxImageUnPreMultiplied;
  const bool halfOutputOnly = sourceFreeHalf();
  if (!out.fetch(instance->output, time, nullptr, packed ? packed : kOfxImageComponentRGBA,
                 halfInputOutput() || halfOutputOnly ? kOfxBitDepthHalf : kOfxBitDepthFloat) ||
      out.alpha != expectedAlpha) { return kOfxStatFailed; }
  if (packed) {
    int rod[4]{};
    if (property->propGetIntN(out.handle, kOfxImagePropRegionOfDefinition, 4, rod) != kOfxStatOK ||
        out.row != -(rod[2] - rod[0]) * out.channels * int(sizeof(float))) { return kOfxStatFailed; }
  }
  if (instance->mask) { return renderMask(instance->mask, out, time, scale, window); }
  if (rgbInput()) { return renderPackedInput(effect, *instance, out, time); }
  if (queryDomain()) {
    if (std::getenv("MONDRIAN_OPENFX_PREFIX_REGION")) {
      const int expected[]{-1, -1, 1, 1};
      if (!std::equal(window, window + 4, expected)) { return kOfxStatFailed; }
    }
    ++instance->renders;
  }
  if (!instance->zero) {
    OfxRectD actual{};
    OfxRectD detailRod{};
    if (checkDetail && image->clipGetRegionOfDefinition(instance->inputs[2], time - .25, &detailRod) != kOfxStatOK) {
      return kOfxStatFailed;
    }
    OfxRectD foregroundRod{};
    if (regionalFetch &&
        (image->clipGetRegionOfDefinition(instance->inputs[1], time + .5, &foregroundRod) != kOfxStatOK ||
         !tile.fetch(instance->inputs[1], time + .5, &region) ||
         !repeatedTile.fetch(instance->inputs[1], time + .5, &region))) { return kOfxStatFailed; }
    if (!a.fetch(instance->inputs[0], time) || !again.fetch(instance->inputs[0], time) ||
        !currentB.fetch(instance->inputs[1], time) || !b.fetch(instance->inputs[1], time + .5) ||
        !c.fetch(instance->inputs[2], time - .25) || a.uid != again.uid || a.uid == currentB.uid ||
        again.alpha != a.alpha ||
        // RoD is time-dependent. Compare the cached metadata at its own time,
        // even when other image requests materialize different glyph crops.
        image->clipGetRegionOfDefinition(instance->inputs[2], instance->detailTime, &actual) != kOfxStatOK ||
        actual.x1 != instance->detail.x1 || actual.x2 != instance->detail.x2 ||
        actual.y1 != instance->detail.y1 || actual.y2 != instance->detail.y2) { return kOfxStatFailed; }
    if (checkDetail) {
      int rod[4]{};
      if (property->propGetIntN(c.handle, kOfxImagePropRegionOfDefinition, 4, rod) != kOfxStatOK ||
          rod[0] >= rod[2] || rod[1] >= rod[3] ||
          detailRod.x1 != rod[0] * c.par / scale[0] || detailRod.x2 != rod[2] * c.par / scale[0] ||
          detailRod.y1 != rod[1] / scale[1] || detailRod.y2 != rod[3] / scale[1]) { return kOfxStatFailed; }
    }
    if (regionalFetch) {
      if (!sameRegionalPixels(b, tile, repeatedTile, region, foregroundRod, scale)) { return kOfxStatFailed; }
      if (image->clipReleaseImage(repeatedTile.handle) != kOfxStatOK) { return kOfxStatFailed; }
      repeatedTile.handle = nullptr;
      const OfxRectD disjoint{4096, 4096, 4100, 4100};
      Picture missing;
      if (image->clipGetImage(instance->inputs[1], time + .5, &disjoint, &missing.handle) != kOfxStatFailed ||
          missing.handle) { return kOfxStatFailed; }
    }
    if (upstreamInputs()) {
      if (a.par != 1 || again.par != a.par || currentB.par != a.par || b.par != a.par || c.par != a.par ||
          !a.knownAlpha() || !currentB.knownAlpha() || !b.knownAlpha() || !c.knownAlpha()) { return kOfxStatFailed; }
    } else if (a.par != 1 || b.par != 2 || c.par != .5 || a.alpha != kOfxImageUnPreMultiplied ||
        currentB.alpha != kOfxImagePreMultiplied || b.alpha != kOfxImagePreMultiplied || c.alpha != kOfxImageOpaque) { return kOfxStatFailed; }
    if (rangeUpdates()) {
      for (double requested : {-4294967296.25, 4294967296.25}) {
        Picture far;
        if (!far.fetch(instance->inputs[2], requested) || far.alpha != c.alpha || far.par != c.par ||
            far.at(far.bounds[0], far.bounds[1])[0] != c.at(c.bounds[0], c.bounds[1])[0]) { return kOfxStatFailed; }
      }
    }
  } else if (!sourceFree() || disconnectedInputs()) {
    OfxImageClipHandle source = nullptr; OfxPropertySetHandle unavailable = nullptr;
    if (!connected(effect, "Source", false, &source) ||
        image->clipGetImage(source, time, nullptr, &unavailable) != kOfxStatFailed || unavailable) { return kOfxStatFailed; }
  }
  double authored = 0;
  if (sourceFree() || upstreamInputs()) {
    OfxParamSetHandle set = nullptr; OfxParamHandle value = nullptr;
    if (image->getParamSet(effect, &set) != kOfxStatOK ||
        parameter->paramGetHandle(set, "Transition", &value, nullptr) != kOfxStatOK ||
        parameter->paramGetValueAtTime(value, time, &authored) != kOfxStatOK) { return kOfxStatFailed; }
  }
  // Output and all successfully fetched input handles stay leased in this action
  // until the cooperative abort returns through their ordinary RAII destructors.
  if (pauseForRenderAbort(effect, time, authored) != kOfxStatOK) { return kOfxStatFailed; }
  for (int y = window[1]; y < window[3]; ++y) {
    for (int x = window[0]; x < window[2]; ++x) {
      if (halfOutputOnly) {
        // Binary16 codes for 8 or 10, -4 or -8, 2^-22, and zero or one-half coverage.
        const uint16_t rgba[]{static_cast<uint16_t>(authored < .5 ? 0x4800 : 0x4900),
            static_cast<uint16_t>(time < 1.5 ? 0xc400 : 0xc800), 0x0004,
            static_cast<uint16_t>(emission ? 0 : 0x3800)};
        std::memcpy(out.address(x, y), rgba, sizeof(rgba));
        continue;
      }
      auto* pixel = out.at(x, y);
      if (packed) {
        if (out.channels == 1) {
          pixel[0] = float(x + 2) * .125f + float(y + 2) * .25f;
        } else {
          pixel[0] = float(x) * .5f;
          pixel[1] = float(y) * .25f;
          pixel[2] = -2.f;
        }
        continue;
      }
      if (queryDomain()) {
        pixel[0] = float(instance->renders); pixel[1] = float(instance->parameterChanges);
        pixel[2] = -2.f; pixel[3] = queryValue < .5 ? 1.5f : 1.f; continue;
      }
      if (instance->zero) {
        pixel[0] = float(2 + authored); pixel[1] = sourceFree() ? float(-1 + time / 16) : -1;
        pixel[2] = 3; pixel[3] = .4f; continue;
      }
      const double cx = (x + .5) * out.par / scale[0], cy = (y + .5) / scale[1];
      const bool inRegion = !regionalFetch ||
          (region.x1 <= cx && cx < region.x2 && region.y1 <= cy && cy < region.y2);
      const Picture& foreground = regionalFetch ? tile : b;
      for (int lane = 0; lane < 3; ++lane) {
        if (upstreamInputs()) {
          float av = 0, bv = 0, cv = 0;
          if (!a.sampleStraight(cx, cy, scale[0], scale[1], lane, av) ||
              (inRegion && !foreground.sampleStraight(cx, cy, scale[0], scale[1], lane, bv)) ||
              !c.sampleStraight(cx, cy, scale[0], scale[1], lane, cv)) { return kOfxStatFailed; }
          pixel[lane] = (av + 2 * bv + 3 * cv) * float(1 + authored);
        } else {
          pixel[lane] = a.sample(cx, cy, scale[0], scale[1], lane) +
              2 * b.sample(cx, cy, scale[0], scale[1], lane) + 3 * c.sample(cx, cy, scale[0], scale[1], lane);
        }
      }
      pixel[3] = .6f;
    }
  }
  return kOfxStatOK;
}
OfxStatus entry(const char* action, const void* raw, OfxPropertySetHandle in, OfxPropertySetHandle out) {
  const auto effect = reinterpret_cast<OfxImageEffectHandle>(const_cast<void*>(raw));
  if (!std::strcmp(action, kOfxActionLoad)) {
    if (!host) { return kOfxStatFailed; }
    property = static_cast<const OfxPropertySuiteV1*>(host->fetchSuite(host->host, kOfxPropertySuite, 1));
    image = static_cast<const OfxImageEffectSuiteV1*>(host->fetchSuite(host->host, kOfxImageEffectSuite, 1));
    parameter = static_cast<const OfxParameterSuiteV1*>(host->fetchSuite(host->host, kOfxParameterSuite, 1));
    timeline = static_cast<const OfxTimeLineSuiteV1*>(host->fetchSuite(host->host, kOfxTimeLineSuite, 1));
    return property && image && parameter && timeline ? kOfxStatOK : kOfxStatFailed;
  }
  if (!std::strcmp(action, kOfxActionUnload)) { return kOfxStatOK; }
  if (!std::strcmp(action, kOfxActionDescribe)) {
    int count = 0; bool general = false;
    if (property->propGetDimension(host->host, kOfxImageEffectPropSupportedContexts, &count) != kOfxStatOK) { return kOfxStatFailed; }
    for (int i = 0; i < count; ++i) { char* context = nullptr;
      if (property->propGetString(host->host, kOfxImageEffectPropSupportedContexts, i, &context) == kOfxStatOK && context &&
          !std::strcmp(context, kOfxImageEffectContextGeneral)) { general = true; }
    }
    if (!general) { return kOfxStatFailed; }
    OfxPropertySetHandle props = nullptr;
    if (image->getPropertySet(effect, &props) != kOfxStatOK) { return kOfxStatFailed; }
    property->propSetString(props, kOfxPropLabel, 0, "General named input probe");
    property->propSetString(props, kOfxImageEffectPropSupportedContexts, 0, kOfxImageEffectContextGeneral);
    property->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 0, kOfxBitDepthFloat);
    if (integerInput() || halfInputOutput() || sourceFreeHalf()) {
      property->propSetString(props, kOfxImageEffectPropSupportedPixelDepths, 1,
                              integerInput() ? kOfxBitDepthShort : kOfxBitDepthHalf);
      property->propSetInt(props, kOfxImageEffectPropSupportsMultipleClipDepths, 0, 1);
    }
    for (const auto* name : {kOfxImageEffectPropSupportsMultiResolution, kOfxImageEffectPropSupportsMultipleClipPARs,
        kOfxImageEffectPropSupportsTiles, kOfxImageEffectPropTemporalClipAccess}) { property->propSetInt(props, name, 0, 1); }
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxImageEffectActionDescribeInContext)) {
    char* context = nullptr;
    if (property->propGetString(in, kOfxImageEffectPropContext, 0, &context) != kOfxStatOK ||
        !context || std::strcmp(context, kOfxImageEffectContextGeneral)) { return kOfxStatFailed; }
    const auto define = [&](const char* name, bool optional, bool alpha, const char* components = kOfxImageComponentRGBA) {
      OfxPropertySetHandle props = nullptr;
      if (image->clipDefine(effect, name, &props) != kOfxStatOK) { return false; }
      const bool output = std::strcmp(name, "Output") == 0;
      const auto* only = output && queryDomain() && !domainCase("switch-components") ? packedOutput(0) : nullptr;
      property->propSetString(props, kOfxImageEffectPropSupportedComponents, 0,
          only ? only : alpha ? kOfxImageComponentAlpha : components);
      if (output && queryDomain() && domainCase("switch-components")) {
        property->propSetString(props, kOfxImageEffectPropSupportedComponents, 1, kOfxImageComponentRGB);
        property->propSetString(props, kOfxImageEffectPropSupportedComponents, 2, kOfxImageComponentAlpha);
      }
      if (switchInputComponents() && std::strcmp(name, "RgbSource") == 0) {
        property->propSetString(props, kOfxImageEffectPropSupportedComponents, 1, kOfxImageComponentRGBA);
        property->propSetString(props, kOfxImageEffectPropSupportedComponents, 2, kOfxImageComponentAlpha);
      }
      property->propSetInt(props, kOfxImageClipPropOptional, 0, optional);
      property->propSetInt(props, kOfxImageClipPropIsMask, 0, alpha);
      property->propSetInt(props, kOfxImageEffectPropSupportsTiles, 0, 1);
      if (std::strcmp(name, "Output")) { property->propSetInt(props, kOfxImageEffectPropTemporalClipAccess, 0, 1); }
      return true;
    };
    if (!define("Output", false, false)) { return kOfxStatFailed; }
    if (rgbInput()) { if (!define("RgbSource", false, false, kOfxImageComponentRGB)) { return kOfxStatFailed; } }
    else if (sourceFree() && !disconnectedInputs()) { /* The descriptor proves an empty input layout. */ }
    else if (zeroInputs()) { if (!define("Source", true, false)) { return kOfxStatFailed; } }
    else {
      for (const auto* name : names) {
        const bool optional = domainCase("all_optional") || (domainCase("optional") && !std::strcmp(name, "Backdrop"));
        if (!define(name, optional, false)) { return kOfxStatFailed; }
      }
      if (!define(maskName(), !requiredAlphaMask(), true)) { return kOfxStatFailed; }
    }
    OfxParamSetHandle set = nullptr; OfxPropertySetHandle props = nullptr;
    if (image->getParamSet(effect, &set) != kOfxStatOK || parameter->paramDefine(set, kOfxParamTypeDouble, "Transition", &props) != kOfxStatOK) { return kOfxStatFailed; }
    property->propSetDouble(props, kOfxParamPropDefault, 0, sourceFreeHalf() ? 0.0 : .25);
    if (queryDomain() || switchInputComponents()) {
      OfxPropertySetHandle effectProps = nullptr;
      if (image->getPropertySet(effect, &effectProps) != kOfxStatOK ||
          property->propSetString(effectProps, kOfxImageEffectPropClipPreferencesSlaveParam, 0, "Transition") != kOfxStatOK) { return kOfxStatFailed; }
    }
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxActionCreateInstance)) {
    const auto* mode = std::getenv("MONDRIAN_OPENFX_GENERAL_MODE");
    if (mode && !std::strcmp(mode, "reject-create")) { return kOfxStatFailed; }
    auto value = std::make_unique<Instance>(); value->zero = zeroInputs();
    OfxPropertySetHandle props = nullptr; char* context = nullptr;
    OfxParamSetHandle set = nullptr; OfxParamHandle ordinary = nullptr;
    if (image->getPropertySet(effect, &props) != kOfxStatOK ||
        property->propGetString(props, kOfxImageEffectPropContext, 0, &context) != kOfxStatOK || !context ||
        std::strcmp(context, kOfxImageEffectContextGeneral) || !connected(effect, "Output", true, &value->output) ||
        image->getParamSet(effect, &set) != kOfxStatOK || parameter->paramGetHandle(set, "Transition", &ordinary, nullptr) != kOfxStatOK ||
        parameter->paramSetValue(ordinary, .75) != kOfxStatOK) { return kOfxStatFailed; }
    if (rgbInput()) { if (!connected(effect, "RgbSource", true, &value->inputs[0])) { return kOfxStatFailed; } }
    else if (value->zero) { if ((!sourceFree() || disconnectedInputs()) && !connected(effect, "Source", false)) { return kOfxStatFailed; } }
    else {
      for (int i = 0; i < 3; ++i) { if (!connected(effect, names[i], true, &value->inputs[i])) { return kOfxStatFailed; } }
      const bool maskConnected = alphaMask();
      if (!connected(effect, maskName(), maskConnected, maskConnected ? &value->mask : nullptr) ||
          image->clipGetRegionOfDefinition(value->inputs[2], 2.25, &value->detail) != kOfxStatOK) { return kOfxStatFailed; }
    }
    if (property->propSetPointer(props, kOfxPropInstanceData, 0, value.get()) != kOfxStatOK) { return kOfxStatFailed; }
    value.release(); return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxActionDestroyInstance)) { delete data(effect); return kOfxStatOK; }
  if (!std::strcmp(action, kOfxImageEffectActionGetTimeDomain)) { return timeDomain(effect, in, out); }
  if (!std::strcmp(action, kOfxActionInstanceChanged)) {
    char* type = nullptr; char* name = nullptr; double time = 0; auto* value = data(effect);
    if (switchInputComponents() && value &&
        property->propGetString(in, kOfxPropType, 0, &type) == kOfxStatOK && type &&
        std::strcmp(type, kOfxTypeParameter) == 0) {
      OfxPropertySetHandle clipProps = nullptr;
      char* components = nullptr;
      const auto input = value->inputs[0];
      Picture before;
      if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
          image->clipGetPropertySet(input, &clipProps) != kOfxStatOK ||
          property->propGetString(clipProps, kOfxImageEffectPropComponents, 0, &components) != kOfxStatOK ||
          !components || !before.fetch(input, time, nullptr, components)) { return kOfxStatFailed; }
      value->previousInputImage = before.uid;
    }
    if (queryDomain() && value && property->propGetString(in, kOfxPropType, 0, &type) == kOfxStatOK && type && !std::strcmp(type, kOfxTypeParameter) &&
        property->propGetString(in, kOfxPropName, 0, &name) == kOfxStatOK && name && !std::strcmp(name, "Transition")) { ++value->parameterChanges; }
    if (value && !value->zero && property->propGetString(in, kOfxPropType, 0, &type) == kOfxStatOK && type && !std::strcmp(type, kOfxTypeClip) &&
        property->propGetString(in, kOfxPropName, 0, &name) == kOfxStatOK && name && !std::strcmp(name, "Detail")) {
      if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
          image->clipGetRegionOfDefinition(value->inputs[2], time, &value->detail) != kOfxStatOK) { return kOfxStatFailed; }
      value->detailTime = time;
    }
    return kOfxStatReplyDefault;
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetRegionOfDefinition)) {
    if (upstreamInputs()) {
      double time = 0; OfxRectD source{}; auto* value = data(effect);
      if (!value || property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK ||
          image->clipGetRegionOfDefinition(value->inputs[0], time, &source) != kOfxStatOK) { return kOfxStatFailed; }
      const double rod[]{source.x1, source.y1, source.x2, source.y2};
      return property->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, rod);
    }
    if (queryDomain()) {
      double value = 0; if (!authoredValue(effect, value)) { return kOfxStatFailed; }
      if (value == 3.) {
        const char* path = std::getenv("MONDRIAN_OPENFX_QUERY_SIGNAL");
        if (!path || !(std::ofstream(path) << "query")) { return kOfxStatFailed; }
        for (int i = 0; i < 2000; ++i) {
          if (image->abort(effect)) { return kOfxStatFailed; }
          std::this_thread::sleep_for(std::chrono::milliseconds(2));
        }
        return kOfxStatFailed;
      }
      if (value == .125) {
        const double tiny[]{.125,1e-300,1.875,1e-200};
        return property->propSetDoubleN(out,kOfxImageEffectPropRegionOfDefinition,4,tiny);
      }
      const double small[]{-2, -2, 10, 4}, large[]{-4, -1, 12, 5}, empty[]{.5, .5, .5, 1.5}, bad[]{5, 0, -5, 4};
      return property->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4,
          value == 2. ? bad : value < 0 ? empty : value < .5 ? small : large);
    }
    if (sourceFree()) {
      OfxPropertySetHandle props = nullptr; double size[2]{}, offset[2]{};
      if (image->getPropertySet(effect, &props) != kOfxStatOK ||
          property->propGetDoubleN(props, kOfxImageEffectPropProjectSize, 2, size) != kOfxStatOK ||
          property->propGetDoubleN(props, kOfxImageEffectPropProjectOffset, 2, offset) != kOfxStatOK) { return kOfxStatFailed; }
      const double rod[]{offset[0], offset[1], offset[0] + size[0], offset[1] + size[1]};
      return property->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, rod);
    }
    const double ordinary[]{0, 0, 4, 3}, wide[]{-1, -1, 5, 4};
    return property->propSetDoubleN(out, kOfxImageEffectPropRegionOfDefinition, 4, wideOutput() ? wide : ordinary);
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetRegionsOfInterest)) {
    if (rgbInput()) { return kOfxStatReplyDefault; }
    double roi[]{-100, -100, 100, 100};
    if (upstreamInputs() && property->propGetDoubleN(in, kOfxImageEffectPropRegionOfInterest, 4, roi) != kOfxStatOK) { return kOfxStatFailed; }
    if (!zeroInputs()) { for (const auto* name : names) { property->propSetDoubleN(out, (std::string("OfxImageClipPropRoI_") + name).c_str(), 4, roi); } }
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetFramesNeeded)) {
    double time = 0; if (property->propGetDouble(in, kOfxPropTime, 0, &time) != kOfxStatOK) { return kOfxStatFailed; }
    if (rgbInput()) {
      const double range[]{time - .25, time};
      return property->propSetDoubleN(out, "OfxImageClipPropFrameRange_RgbSource", 2, range);
    }
    const double offsets[]{0, .5, -.25};
    if (!zeroInputs()) { for (int i = 0; i < 3; ++i) { const double range[]{time + offsets[i], time + offsets[i]};
      property->propSetDoubleN(out, (std::string("OfxImageClipPropFrameRange_") + names[i]).c_str(), 2, range); } }
    if (alphaMask()) {
      const double range[]{time - .25, time};
      return property->propSetDoubleN(out, (std::string("OfxImageClipPropFrameRange_") + maskName()).c_str(), 2, range);
    }
    return kOfxStatOK;
  }
  if (!std::strcmp(action, kOfxImageEffectActionGetClipPreferences)) {
    if (sourceFreeHalf() &&
        property->propSetString(out, "OfxImageClipPropDepth_Output", 0, kOfxBitDepthHalf) != kOfxStatOK) {
      return kOfxStatFailed;
    }
    if (halfEmission()) {
      return property->propSetString(out, kOfxImageEffectPropPreMultiplication,
          0, kOfxImagePreMultiplied);
    }
    if (integerInput() || halfInputOutput()) {
      const auto* inputDepth = halfInputOutput() ? kOfxBitDepthHalf : kOfxBitDepthShort;
      if (property->propSetString(out, "OfxImageClipPropDepth_RgbSource", 0, inputDepth) != kOfxStatOK ||
          (halfInputOutput() && property->propSetString(out, "OfxImageClipPropDepth_Output", 0,
              kOfxBitDepthHalf) != kOfxStatOK)) { return kOfxStatFailed; }
    }
    if (switchInputComponents()) {
      const auto* components = selectedInputComponents(effect);
      if (!components || property->propSetString(out, "OfxImageClipPropComponents_RgbSource", 0, components)
          != kOfxStatOK) { return kOfxStatFailed; }
    }
    if (queryDomain()) {
      double value = 0; if (!authoredValue(effect, value)) { return kOfxStatFailed; }
      if (domainCase("switch-components")) {
        return property->propSetString(out, "OfxImageClipPropComponents_Output", 0, packedOutput(value));
      }
      if (packedOutput(value)) { return kOfxStatReplyDefault; }
      return property->propSetString(out, kOfxImageEffectPropPreMultiplication, 0, value < .5 ? kOfxImagePreMultiplied : kOfxImageOpaque);
    }
    return property->propSetString(out, kOfxImageEffectPropPreMultiplication, 0, kOfxImageUnPreMultiplied);
  }
  if (!std::strcmp(action, kOfxImageEffectActionRender)) { return render(effect, in); }
  return kOfxStatReplyDefault;
}
OfxPlugin plugin{kOfxImageEffectPluginApi, 1, "org.mondrian.fixture.general", 1, 0, setHost, entry};
}
extern "C" {
OfxExport int OfxGetNumberOfPlugins(void) { return 1; }
OfxExport OfxPlugin* OfxGetPlugin(int index) { return index == 0 ? &plugin : nullptr; }
}
