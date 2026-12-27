// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Exercise actual HostSupport image handles backed by invocation-owned values.
// This is not a temporal renderer or a replacement Host.
#include "source_support.h"
#include "ofxhPluginCache.h"
#include "ofxhImageEffectAPI.h"
#include "ofxhClip.h"
#include "host_descriptor.h"
#include "frame_state.h"
#include "effect_instance.h"
#include <array>
#include <climits>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <limits>
#include <memory>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

namespace {
using MondrianOpenFx::SourceFrameView;
void require(bool ok, const char* message) { if (!ok) { throw std::runtime_error(message); } }
struct Observation { OfxPropertySetHandle handle; const void* data; std::string id; };
struct StopProbe { unsigned calls = 0, stopAt; };
int abortBinding(const void* context) {
  auto& probe = *static_cast<StopProbe*>(const_cast<void*>(context));
  return ++probe.calls >= probe.stopAt;
}
Observation fetch(const OfxImageEffectSuiteV1& image, const OfxPropertySuiteV1& property,
                  OfxImageClipHandle clip, const SourceFrameView& expected, OfxPointD expectedScale = {1, 1}) {
  OfxPropertySetHandle handle = nullptr;
  require(image.clipGetImage(clip, expected.time, nullptr, &handle) == kOfxStatOK && handle, "actual image handle");
  void* pixels = nullptr;
  int row = 0, bounds[4]{}, rod[4]{};
  char* id = nullptr;
  double par = 0, scale[2]{};
  require(property.propGetPointer(handle, kOfxImagePropData, 0, &pixels) == kOfxStatOK &&
      property.propGetInt(handle, kOfxImagePropRowBytes, 0, &row) == kOfxStatOK &&
      property.propGetIntN(handle, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      property.propGetIntN(handle, kOfxImagePropRegionOfDefinition, 4, rod) == kOfxStatOK &&
      property.propGetString(handle, kOfxImagePropUniqueIdentifier, 0, &id) == kOfxStatOK && id &&
      property.propGetDouble(handle, kOfxImagePropPixelAspectRatio, 0, &par) == kOfxStatOK &&
      property.propGetDoubleN(handle, kOfxImageEffectPropRenderScale, 2, scale) == kOfxStatOK &&
      scale[0] == expectedScale.x && scale[1] == expectedScale.y,
      "complete actual image metadata");
  const int domain[]{expected.x, expected.y, expected.x + expected.width, expected.y + expected.height};
  require(!std::memcmp(bounds, domain, sizeof(domain)) && !std::memcmp(rod, domain, sizeof(domain)) &&
      row == -expected.width * int(sizeof(OfxRGBAColourF)) && par == expected.pixelAspectRatio,
      "per-time bounds/stride/PAR");
  for (int y = 0; y < expected.height; ++y) {
    auto* actual = static_cast<const unsigned char*>(pixels) + ptrdiff_t(y) * row;
    const auto* wanted = static_cast<const OfxRGBAColourF*>(expected.pixels) +
        size_t(expected.height - 1 - y) * expected.width;
    require(!std::memcmp(actual, wanted, size_t(expected.width) * sizeof(OfxRGBAColourF)), "complete independent RGBA rows");
  }
  OfxRectD canonical{};
  require(image.clipGetRegionOfDefinition(clip, expected.time, &canonical) == kOfxStatOK &&
      canonical.x1 == expected.x * par / expectedScale.x && canonical.x2 == (expected.x + expected.width) * par / expectedScale.x &&
      canonical.y1 == expected.y / expectedScale.y && canonical.y2 == (expected.y + expected.height) / expectedScale.y, "exact canonical RoD at sample time");
  return {handle, pixels, id};
}
// Explicit regions are a host view policy, not an assertion that OFX always
// requires the smallest image. The view borrows the original full-raster stride
// and content identity; its addressable bounds must not replace the full RoD.
void fetchRegion(const OfxImageEffectSuiteV1& image, const OfxPropertySuiteV1& property,
                 OfxImageClipHandle clip, const SourceFrameView& full,
                 const OfxRectD& requested, const OfxRectI& expected,
                 const std::string& fullId, bool exact = true, bool defaultRequest = false) {
  struct Lease {
    const OfxImageEffectSuiteV1& api;
    OfxPropertySetHandle handle = nullptr;
    ~Lease() { if (handle) { api.clipReleaseImage(handle); } }
  } lease{image};
  require(image.clipGetImage(clip, full.time, defaultRequest ? nullptr : &requested, &lease.handle) == kOfxStatOK && lease.handle,
          "source region has an independent image lease");
  void* data = nullptr;
  int row = 0, bounds[4]{}, rod[4]{};
  char* id = nullptr;
  require(property.propGetPointer(lease.handle, kOfxImagePropData, 0, &data) == kOfxStatOK && data &&
      property.propGetInt(lease.handle, kOfxImagePropRowBytes, 0, &row) == kOfxStatOK &&
      property.propGetIntN(lease.handle, kOfxImagePropBounds, 4, bounds) == kOfxStatOK &&
      property.propGetIntN(lease.handle, kOfxImagePropRegionOfDefinition, 4, rod) == kOfxStatOK &&
      property.propGetString(lease.handle, kOfxImagePropUniqueIdentifier, 0, &id) == kOfxStatOK && id,
      "region view metadata");
  const int complete[]{full.x, full.y, full.x + full.width, full.y + full.height};
  const bool inside = bounds[0] >= complete[0] && bounds[1] >= complete[1] &&
      bounds[2] <= complete[2] && bounds[3] <= complete[3];
  const bool covers = bounds[0] <= expected.x1 && bounds[1] <= expected.y1 &&
      bounds[2] >= expected.x2 && bounds[3] >= expected.y2;
  require(inside && (exact ? !std::memcmp(bounds, &expected.x1, sizeof(bounds)) : covers) &&
      !std::memcmp(rod, complete, sizeof(rod)) && id == fullId &&
      row == -full.width * int(sizeof(OfxRGBAColourF)),
      exact ? "addressable view bounds differ from complete RoD without repacking rows" :
              "rounded canonical demand must cover the independently required pixel interval");
  const auto* fullPixels = static_cast<const OfxRGBAColourF*>(full.pixels);
  const auto* expectedData = fullPixels +
      size_t(full.y + full.height - 1 - bounds[1]) * full.width + (bounds[0] - full.x);
  require(data == expectedData, "view points directly into the original immutable source");
  for (int y = bounds[1]; y < bounds[3]; ++y) {
    auto* actual = static_cast<const unsigned char*>(data) + ptrdiff_t(y - bounds[1]) * row;
    const auto* wanted = fullPixels + size_t(full.y + full.height - 1 - y) * full.width + (bounds[0] - full.x);
    require(!std::memcmp(actual, wanted, size_t(bounds[2] - bounds[0]) * sizeof(OfxRGBAColourF)),
            "cropped rows retain exact signed/HDR RGBA channels");
  }
}
int exercise(MondrianOpenFx::Host& host, const char* binaryPath, const char* bundlePath) {
  OFX::Host::ImageEffect::PluginCache images(host);
  OFX::Host::PluginCache plugins;
  images.registerInCache(plugins);
  OFX::Host::PluginBinary binary(binaryPath, bundlePath, &plugins);
  require(!binary.isInvalid() && binary.getNPlugins() == 1, "one actual Basic plugin");
  auto* plugin = dynamic_cast<OFX::Host::ImageEffect::ImageEffectPlugin*>(&binary.getPlugin(0));
  require(plugin && plugin->getIdentifier() == "uk.co.thefoundry.BasicGainPlugin", "pinned official Basic class");
  std::array<OfxRGBAColourF, 6> current{}, past{}, future{};
  for (size_t i = 0; i < 6; ++i) {
    current[i] = {float(i), -.25f, 2.5f, .5f};
    past[i] = {float(i + 8), -2.0f, .125f, .75f};
    future[i] = {-float(i + 8), .5f, 8.0f, .25f};
  }
  const auto savedCurrent = current, savedPast = past, savedFuture = future;
  MondrianOpenFx::FrameState frame;
  frame.info.render_scale[0] = frame.info.render_scale[1] = 1;
  frame.info.width = 3; frame.info.height = 2; frame.info.frame = .25;
  frame.info.first_frame = -1000; frame.info.last_frame = 1000;
  frame.info.frame_rate = 24; frame.info.pixel_aspect_ratio = 2;
  frame.info.source_alpha = 0;
  frame.imageNamespace[0] = 1;
  // This host-side image-wrapper control does not turn Basic into a temporal
  // algorithm. Declare the synthetic instance's access before constructing it.
  auto* descriptor = plugin->getContext(kOfxImageEffectContextFilter);
  require(descriptor, "actual context descriptor");
  descriptor->getProps().setIntProperty(kOfxImageEffectPropTemporalClipAccess, 1);
  descriptor->getClips().at("Source")->getProps().setIntProperty(kOfxImageEffectPropTemporalClipAccess, 1);
  descriptor->getProps().setIntProperty(kOfxImageEffectPropSupportsTiles, 1);
  descriptor->getClips().at("Source")->getProps().setIntProperty(kOfxImageEffectPropSupportsTiles, 1);
  std::unique_ptr<OFX::Host::ImageEffect::Instance> instance(plugin->createInstance(kOfxImageEffectContextFilter, &frame));
  require(instance && instance->createInstanceAction() == kOfxStatOK, "actual SDK instance");
  const auto& image = *static_cast<const OfxImageEffectSuiteV1*>(host.fetchSuite(kOfxImageEffectSuite, 1));
  const auto& property = *static_cast<const OfxPropertySuiteV1*>(host.fetchSuite(kOfxPropertySuite, 1));
  OfxImageClipHandle source = nullptr;
  require(image.clipGetHandle(instance->getHandle(), "Source", &source, nullptr) == kOfxStatOK && source, "original Source clip");
  std::array<SourceFrameView, 2> values{{
      {-1.5, past.data(), sizeof(past), -2, 3, 2, 3, 0, 2, {-2,3,0,6}},
      {2.25, future.data(), sizeof(future), 4, -3, 3, 2, 0, 2, {4,-3,7,-1}}}};
  for (auto& value : values) { value = rasterSource(value); }
  SourceFrameView now{.25, current.data(), sizeof(current), 0, 0, 3, 2, 0, 2, {0,0,3,2}};
  auto rebound = values;
  rebound[0].pixels = future.data();
  const std::vector<OfxRGBAColourF> large(8192, OfxRGBAColourF{.25f, -.5f, 2, .75f});
  const SourceFrameView largeView{-1.75, large.data(), large.size() * sizeof(OfxRGBAColourF), 0, 0, 4096, 2, 0, 2, {0,0,4096,2}, {0,0,8192,2}};
  std::vector<SourceFrameView> maximum;
  for (int i = 0; i < 256; ++i) { maximum.push_back(SourceFrameView{i - 128.5, current.data(), sizeof(OfxRGBAColourF), 0, 0, 1, 1, 0, 2, {0,0,1,1}, {0,0,2,1}}); }
  std::string firstId;
  {
    MondrianOpenFx::FrameBorrow borrow(frame);
    frame.input = current.data(); frame.pixelCount = 6;
    require(frame.beginImageBinding() && frame.bindSourceFrames(values.data(), values.size()), "complete immutable set admitted");
    MondrianOpenFx::ImageAccess access(frame, true);
    auto a = fetch(image, property, source, values[0]);
    auto b = fetch(image, property, source, values[0]);
    auto c = fetch(image, property, source, values[1]);
    auto d = fetch(image, property, source, now);
    require(a.handle != b.handle && a.data == b.data && a.id == b.id &&
        a.id != c.id && a.id != d.id && frame.imageHandles == 4, "independent handles and per-value identities");
    firstId = a.id;
    require(!frame.bindSourceFrames(nullptr, 0), "cannot replace a set while images are leased");
    for (const auto& value : {d, c, b, a}) { require(image.clipReleaseImage(value.handle) == kOfxStatOK, "release original handle"); }
    require(frame.imageHandles == 0, "all independent handles released");
    const OfxRectD roi{-2,3.25,0,4.75};
    {
      MondrianOpenFx::ImageAccess rendering(frame,true,true,&roi);
      require(frame.sourceRenderRoi == &roi, "outer Render borrows the immutable ROI");
      fetchRegion(image,property,source,values[0],roi,{-1,3,0,5},firstId,true,true);
      {
        MondrianOpenFx::ImageAccess changing(frame,true);
        const auto full=fetch(image,property,source,values[0]);
        require(image.clipReleaseImage(full.handle)==kOfxStatOK,
                "UserEdited access retains full-image default outside Render");
      }
      fetchRegion(image,property,source,values[0],roi,{-1,3,0,5},firstId,true,true);
      const OfxRectD overrideRoi{-4,4,0,6};
      fetchRegion(image,property,source,values[0],overrideRoi,{-2,4,0,6},firstId);
    }
    require(!frame.sourceRenderRoi, "Render ROI retires before its stack value");
    const auto fullAfterRoi=fetch(image,property,source,values[0]);
    require(image.clipReleaseImage(fullAfterRoi.handle)==kOfxStatOK,
            "later actions cannot inherit a stale default ROI");
    fetchRegion(image, property, source, values[0], {-2, 3.25, 0, 4.75}, {-1, 3, 0, 5}, firstId);
    OfxPropertySetHandle missing = reinterpret_cast<OfxPropertySetHandle>(&frame);
    require(image.clipGetImage(source, -1.49, nullptr, &missing) == kOfxStatFailed && !missing, "missing exact time is not rounded/substituted");
    OfxRectD missingRod{};
    require(image.clipGetRegionOfDefinition(source, -1.49, &missingRod) == kOfxStatFailed,
        "missing time has no fabricated current-frame RoD");
    std::atomic<unsigned> failed{0};
    std::vector<std::thread> readers;
    for (int i = 0; i < 8; ++i) {
      readers.emplace_back([&] {
        try {
          auto one = fetch(image, property, source, values[0]);
          auto two = fetch(image, property, source, values[1]);
          fetchRegion(image, property, source, values[0], {-2, 3.25, 0, 4.75}, {-1, 3, 0, 5}, firstId);
          if (one.id != firstId || one.handle == two.handle ||
              image.clipReleaseImage(two.handle) != kOfxStatOK ||
              image.clipReleaseImage(one.handle) != kOfxStatOK) { ++failed; }
        } catch (...) { ++failed; }
      });
    }
    for (auto& reader : readers) { reader.join(); }
    require(failed == 0 && frame.imageHandles == 0, "concurrent read-only images retain independent handles");
    require(frame.info.frame == now.time && frame.info.width == 3 && frame.info.height == 2 &&
        frame.info.pixel_aspect_ratio == 2 && frame.info.frame_rate == 24,
        "historical image access cannot replace the output-time/grid authority");
    auto refuse = [&](SourceFrameView invalid) {
      require(!frame.bindSourceFrames(&invalid, 1) && frame.sourceFrames == values.data() && frame.sourceFrameCount == 2,
          "invalid snapshot cannot partially replace the accepted set");
    };
    auto invalid = values[0]; invalid.time = std::numeric_limits<double>::quiet_NaN(); refuse(invalid);
    invalid = values[0]; invalid.time = now.time; refuse(invalid);
    invalid = values[0]; invalid.time = std::numeric_limits<double>::infinity(); refuse(invalid);
    invalid = values[0]; invalid.pixels = nullptr; refuse(invalid);
    invalid = values[0]; invalid.bytes -= 16; refuse(invalid);
    invalid = values[0]; invalid.width = 0; refuse(invalid);
    invalid = values[0]; invalid.x = INT_MAX; refuse(invalid);
    invalid = values[0]; invalid.alpha = 1; refuse(invalid);
    invalid = values[0]; invalid.pixelAspectRatio = 1; refuse(invalid);
    invalid = values[0]; invalid.pixelAspectRatio = std::numeric_limits<double>::infinity(); refuse(invalid);
    auto nonfinite = past; nonfinite[3].g = std::numeric_limits<float>::quiet_NaN();
    invalid = values[0]; invalid.pixels = nonfinite.data(); refuse(invalid);
    std::array<SourceFrameView, 2> duplicate{values[0], values[0]};
    require(!frame.bindSourceFrames(duplicate.data(), 2) && frame.sourceFrames == values.data(), "duplicate exact times refused atomically");
    require(!frame.bindSourceFrames(nullptr, 1) && !frame.bindSourceFrames(values.data(), 257), "invalid list shape bounded before reading");
    auto recovered = fetch(image, property, source, values[0]);
    require(recovered.id == firstId && image.clipReleaseImage(recovered.handle) == kOfxStatOK, "accepted value survives all refusals");
    const double nominalFirst = frame.info.first_frame, nominalLast = frame.info.last_frame;
    frame.info.first_frame = frame.info.last_frame = std::floor(now.time);
    auto outsideNominal = fetch(image, property, source, values[0]);
    OfxRectD actualRod{};
    require(outsideNominal.id == firstId &&
        image.clipGetRegionOfDefinition(source, values[0].time, &actualRod) == kOfxStatOK &&
        actualRod.x1 < actualRod.x2 && actualRod.y1 < actualRod.y2 &&
        frame.info.first_frame == std::floor(now.time) && frame.info.last_frame == std::floor(now.time) &&
        image.clipReleaseImage(outsideNominal.handle) == kOfxStatOK,
        "actual supplied legacy Source preserves pixels, RoD and identity outside unchanged nominal metadata");
    frame.info.first_frame = nominalFirst; frame.info.last_frame = nominalLast;
    for (unsigned stopAt : {3u, 4u}) {
      StopProbe stop{0, stopAt};
      MondrianOpenFxInvocationControl control{};
      control.context = &stop; control.abort = abortBinding;
      const auto revision = frame.sourceBindingRevision;
      require(!frame.bindSourceFrames(&largeView, 1, &control) && stop.calls == stopAt &&
          frame.sourceFrames == values.data() && frame.sourceFrameCount == 2 && frame.sourceBindingRevision == revision,
          "original-owner stop during scan or before publication preserves the accepted binding");
      auto afterStop = fetch(image, property, source, values[0]);
      require(afterStop.id == firstId && image.clipReleaseImage(afterStop.handle) == kOfxStatOK,
          "no partial publication or stale borrow after canceled admission");
    }
    require(frame.bindSourceFrames(rebound.data(), rebound.size()), "new immutable snapshot after handles release");
    auto changed = fetch(image, property, source, rebound[0]);
    require(changed.id != firstId && image.clipReleaseImage(changed.handle) == kOfxStatOK,
        "same time and array slot cannot reuse an old snapshot identity");
    require(frame.bindSourceFrames(maximum.data(), maximum.size()), "exact additional-frame count limit");
    auto atLimit = fetch(image, property, source, maximum.back());
    require(image.clipReleaseImage(atLimit.handle) == kOfxStatOK, "last admitted value works");
  }
  require(!frame.sourceFrames && !frame.sourceFrameCount && !frame.input && frame.imageHandles == 0 && !frame.invalidImageLifetime,
      "original invocation retires every borrowed address and image capability");
  {
    MondrianOpenFx::FrameBorrow borrow(frame);
    frame.input = current.data(); frame.pixelCount = 6;
    require(frame.beginImageBinding() && frame.bindSourceFrames(values.data(), values.size()), "same owner binds next invocation");
    MondrianOpenFx::ImageAccess access(frame, true);
    auto again = fetch(image, property, source, values[0]);
    require(again.id != firstId && image.clipReleaseImage(again.handle) == kOfxStatOK, "reused backing cannot retain stale image identity");
  }
  // Density changes retain this exact instance and all temporal pixel origins.
  // Only metadata and canonical geometry change; row bytes and pixels do not.
  for (const auto scale : {OfxPointD{.5,.5}, OfxPointD{.75,.5}, OfxPointD{1,1}}) {
    frame.info.render_scale[0] = scale.x; frame.info.render_scale[1] = scale.y;
    for (auto& value : values) { value = rasterSource(value, scale.x, scale.y); }
    MondrianOpenFx::FrameBorrow borrow(frame);
    frame.input = current.data(); frame.pixelCount = 6;
    require(frame.beginImageBinding() && frame.bindSourceFrames(values.data(),values.size()), "sampled immutable temporal set");
    MondrianOpenFx::ImageAccess access(frame,true);
    for (const auto& value : {now,values[0],values[1]}) {
      const auto observed = fetch(image,property,source,value,scale);
      const OfxRectD requested{(value.x + 1.2) * value.pixelAspectRatio / scale.x,
          (value.y + .2) / scale.y, (value.x + 1.8) * value.pixelAspectRatio / scale.x,
          (value.y + value.height - .2) / scale.y};
      const OfxRectI wanted{value.x + 1, value.y, value.x + 2, value.y + value.height};
      const OfxRectI complete{value.x, value.y, value.x + value.width, value.y + value.height};
      fetchRegion(image, property, source, value, requested, wanted, observed.id);
      fetchRegion(image, property, source, value, {-1e200, -1e200, 1e200, 1e200}, complete, observed.id);
      // Both independently declared capabilities must admit a sub-RoD image.
      // Read the live instance value, including changes since construction.
      instance->getProps().setIntProperty(kOfxImageEffectPropSupportsTiles, 0);
      fetchRegion(image, property, source, value, requested, complete, observed.id);
      instance->getProps().setIntProperty(kOfxImageEffectPropSupportsTiles, 1);
      auto* input = instance->getClip("Source");
      input->getProps().setIntProperty(kOfxImageEffectPropSupportsTiles, 0);
      fetchRegion(image, property, source, value, requested, complete, observed.id);
      input->getProps().setIntProperty(kOfxImageEffectPropSupportsTiles, 1);
      for (const auto& absent : {OfxRectD{1e200, 1e200, 1e201, 1e201},
          OfxRectD{.25, .25, .25, .75}, OfxRectD{1, 0, 0, 1},
          OfxRectD{0, 0, std::numeric_limits<double>::infinity(), 1},
          OfxRectD{0, 0, 1, std::numeric_limits<double>::quiet_NaN()}}) {
        OfxPropertySetHandle missing = nullptr;
        require(image.clipGetImage(source, value.time, &absent, &missing) == kOfxStatFailed && !missing,
                "empty, disjoint or invalid source demand creates no image handle");
      }
      require(image.clipReleaseImage(observed.handle) == kOfxStatOK, "sampled image release");
    }
    require(frame.imageHandles == 0 && !frame.invalidImageLifetime, "sampled leases settle on their original owner");
  }
  // A tiny image can sit at either signed coordinate limit. Projection must
  // clamp before conversion and pointer offsets must remain local to backing.
  for (const int origin : {INT_MIN, INT_MAX - 3}) {
    auto edge = values[0]; edge.x = origin; edge.y = origin; edge.rod={origin,origin,origin+edge.width,origin+edge.height};
    frame.info.render_scale[0] = .75; frame.info.render_scale[1] = .5;
    edge = rasterSource(edge, .75, .5);
    MondrianOpenFx::FrameBorrow borrow(frame);
    frame.input = current.data(); frame.pixelCount = current.size();
    require(frame.beginImageBinding() && frame.bindSourceFrames(&edge, 1), "signed-edge image admitted");
    MondrianOpenFx::ImageAccess access(frame, true);
    auto whole = fetch(image, property, source, edge, {.75, .5});
    const OfxRectD requested{(origin + 1.2) * 2 / .75, (origin + .2) / .5,
                             (origin + 1.8) * 2 / .75, (origin + 1.8) / .5};
    fetchRegion(image, property, source, edge, requested,
                {origin + 1, origin, origin + 2, origin + 2}, whole.id);
    require(image.clipReleaseImage(whole.handle) == kOfxStatOK && frame.imageHandles == 0,
            "signed-edge views retire without changing image ownership");
  }
  // This binary64 edge is strictly above 1/3, but ordinary multiply/divide
  // rounds its pixel projection back to 1. Both axes must still cover pixel 1.
  // OFX permits a larger view: coverage here is normative, tightness is not.
  for (const bool horizontal : {true, false}) {
    const OfxPointD scale = horizontal ? OfxPointD{6, 1} : OfxPointD{1, 3};
    frame.info.render_scale[0] = scale.x; frame.info.render_scale[1] = scale.y;
    MondrianOpenFx::FrameBorrow borrow(frame);
    frame.input = current.data(); frame.pixelCount = current.size();
    require(frame.beginImageBinding() && frame.bindSourceFrames(nullptr, 0), "rounded-edge image admitted");
    MondrianOpenFx::ImageAccess access(frame, true);
    auto whole = fetch(image, property, source, now, scale);
    const double edge = std::nextafter(1.0 / 3.0, 1.0);
    const OfxRectD requested = horizontal ? OfxRectD{0, 0, edge, 1} : OfxRectD{0, 0, 6, edge};
    const OfxRectI required = horizontal ? OfxRectI{0, 0, 2, 1} : OfxRectI{0, 0, 3, 2};
    fetchRegion(image, property, source, now, requested, required, whole.id, false);
    require(image.clipReleaseImage(whole.handle) == kOfxStatOK && frame.imageHandles == 0,
            "rounded-edge views retire without changing image ownership");
  }
  require(!std::memcmp(current.data(), savedCurrent.data(), sizeof(current)) &&
      !std::memcmp(past.data(), savedPast.data(), sizeof(past)) && !std::memcmp(future.data(), savedFuture.data(), sizeof(future)),
      "borrowed upstream pixels never mutated or owned by image wrappers");
  std::puts("SourceFrameBindings PASS: exact views, domains, identities, refusals, concurrent handles and invocation retirement");
  return 0;
}
}
static void finalImagePeriod() {
  const OfxRGBAColourF pixel{1.f, 2.f, 3.f, 1.f};
  const std::array<int, 2> windows[]{{0, 1}, {-4, 4}, {3, 2}};
  for (const auto& interval : windows) {
    const int first = interval[0], count = interval[1];
    MondrianOpenFx::FrameState frame;
    frame.info.frame = first + 0.25; // Separate from the queried half-frame grid.
    frame.info.first_frame = first;
    frame.info.last_frame = first + count - 1;
    frame.info.frame_rate = 16.;
    frame.info.pixel_aspect_ratio = 1.;
    frame.info.render_scale[0] = frame.info.render_scale[1] = 1.;
    frame.info.source_alpha = 0;
    for (int half = 2 * first - 1; half <= 2 * (first + count); ++half) {
      const SourceFrameView source{half / 2., &pixel, sizeof(pixel), 0, 0, 1, 1, 0, 1., {0, 0, 1, 1}, {0,0,1,1}};
      // Independent integer sample-grid oracle for the exact half-open owner.
      const bool expected = half >= 2 * first && half < 2 * (first + count);
      require(MondrianOpenFx::admitsFrameSample(first, first + count - 1, source.time) == expected,
              "output duration still admits the exact final image period");
      require(frame.admitsSourceFrame(source),
              "real supplied input views are independent of nominal metadata");
    }
  }
}

int main(int argc, char** argv) {
  try {
    require(argc == 3, "official Basic binary and bundle required");
    finalImagePeriod();
    MondrianOpenFx::Host host;
    struct Binding { ~Binding() { OFX::Host::ImageEffect::gImageEffectHost = nullptr; } } binding;
    return exercise(host, argv[1], argv[2]);
  } catch (const std::exception& error) {
    std::fprintf(stderr, "SourceFrameBindings FAILED: %s\n", error.what());
    return 1;
  }
}
