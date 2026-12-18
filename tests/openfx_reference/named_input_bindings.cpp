// Owned native input-contract controls; not third-party/context compatibility.
#include "source_support.h"
#include "frame_state.h"
#include <array>
#include <atomic>
#include <cstdio>
#include <optional>
#include <stdexcept>
#include <thread>
#include <type_traits>
#include <vector>

static_assert(!std::is_copy_constructible<MondrianOpenFx::FrameBorrow>::value &&
              !std::is_move_constructible<MondrianOpenFx::FrameBorrow>::value,
              "an invocation has exactly one borrow-retirement owner");

static void require(bool value, const char* reason) {
  if (!value) { throw std::runtime_error(reason); }
}
struct Provider {
  MondrianOpenFxSourceFrame image;
  std::atomic<unsigned> pixels{0}, rods{0};
  size_t ordinal = 1;
  int status = kOfxStatOK;
  std::optional<std::array<double, 2>> extent;
  static int fetch(const void* context, double time, int, int, MondrianOpenFxSourceFrame* image, size_t* index) {
    auto& provider = *const_cast<Provider*>(static_cast<const Provider*>(context));
    ++provider.pixels;
    if (provider.extent && !MondrianOpenFx::admitsFrameSample(
        (*provider.extent)[0], (*provider.extent)[1], time)) { return kOfxStatFailed; }
    if (provider.status != kOfxStatOK) { return provider.status; }
    *image = provider.image; image->time = time; *index = provider.ordinal;
    return kOfxStatOK;
  }
  static int geometry(const void* context, double time, MondrianOpenFxSourceGeometry* geometry) {
    auto& provider = *const_cast<Provider*>(static_cast<const Provider*>(context));
    ++provider.rods;
    if (provider.extent && !MondrianOpenFx::admitsFrameSample(
        (*provider.extent)[0], (*provider.extent)[1], time)) { return kOfxStatFailed; }
    if (provider.status != kOfxStatOK) { return provider.status; }
    const auto& image = provider.image;
    *geometry = sourceGeometry(image); geometry->time = time;
    return kOfxStatOK;
  }
};
static void setMetadata(MondrianOpenFxNamedInput& input, const MondrianOpenFxSourceFrame& frame) {
  input.components = MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
  input.alpha = frame.alpha;
  input.current = sourceGeometry(frame);
}
static int abortCountdown(const void* context) {
  return (*const_cast<int*>(static_cast<const int*>(context)))-- == 0;
}
static void physicalImagePeriod() {
  OfxRGBAColourF pixel{1, 2, 3, 1};
  for (const auto& bounds : {std::array<int, 2>{0, 1}, {-4, 4}, {3, 2}}) {
    const int first = bounds[0], count = bounds[1], end = first + count;
    MondrianOpenFxSourceFrame current{first + 0.25, &pixel, sizeof(pixel),
        0, 0, 1, 1, 0, 1, {0, 0, 1, 1}};
    current = rasterSource(current);
    Provider provider{current};
    provider.extent = std::array<double, 2>{double(first), double(end - 1)};
    MondrianOpenFxSourceProvider callbacks{&provider, Provider::fetch, Provider::geometry, nullptr};
    MondrianOpenFxNamedInput input{"SourceFrom", std::strlen("SourceFrom"),
        double(first), double(end - 1), &current, 1, &callbacks};
    setMetadata(input, current);
    MondrianOpenFx::FrameState state;
    state.info.frame = current.time;
    state.info.render_scale[0] = state.info.render_scale[1] = 1;
    require(state.namedInputs.configure(&input, 1, current.time, {1, 1}),
        "named current image admits the final image period");
    for (int halfFrame = 2 * first - 1; halfFrame <= 2 * end; ++halfFrame) {
      const double time = halfFrame / 2.0;
      const bool expected = halfFrame >= 2 * first && halfFrame < 2 * end;
      const unsigned pixels = provider.pixels, rods = provider.rods;
      MondrianOpenFxSourceFrame image{};
      MondrianOpenFxSourceGeometry geometry{};
      size_t index = 0;
      require(state.sourceFrame("SourceFrom", time, image, index) == expected &&
          state.sourceGeometry("SourceFrom", time, geometry) == expected,
          "named image and geometry agree with the half-open sample grid");
      require(provider.pixels == pixels + 1 && provider.rods == rods + 1,
          "the physical producer, not nominal metadata, decides image availability");
      if (expected) {
        require(image.time == time && image.pixels == &pixel && geometry.time == time &&
            geometry.width == 1 && geometry.height == 1,
            "named callbacks preserve exact subframe time and original backing");
      }
    }
  }
}
static void actualProducerOutsideNominalRange() {
  OfxRGBAColourF pixel{-2, 4, .5f, 1};
  constexpr double current = 1.25;
  MondrianOpenFxSourceFrame image{current, &pixel, sizeof(pixel), -1, 3, 1, 1, 2, 1.5, {-1,3,0,4}};
  image = rasterSource(image);
  Provider producer{image};
  MondrianOpenFxSourceProvider callbacks{&producer, Provider::fetch, Provider::geometry, nullptr};
  MondrianOpenFxNamedInput input{"SourceFrom", std::strlen("SourceFrom"), 1, 1, &image, 1, &callbacks};
  setMetadata(input, image);
  MondrianOpenFx::NamedInputs binding;
  require(binding.configure(&input, 1, current, {1, 1}), "valid nominal metadata");
  for (double time : {-1.25, 3.75}) {
    MondrianOpenFxSourceFrame view{}; size_t index = 999;
    MondrianOpenFxSourceGeometry geometry{};
    require(binding.frame("SourceFrom", time, current, {1, 1}, view, index) &&
        view.time == time && view.pixels == &pixel && index == producer.ordinal,
        "advisory frame range refused a real producer image");
    require(binding.geometry("SourceFrom", time, current, {1, 1}, geometry) &&
        geometry.time == time && geometry.width == 1 && geometry.height == 1,
        "advisory frame range refused real producer geometry");
    require(binding.metadata("SourceFrom")->first == 1 && binding.metadata("SourceFrom")->last == 1,
        "fetching outside nominal range must not widen declared metadata");
  }
  const unsigned pixels = producer.pixels, rods = producer.rods;
  for (double time : {std::numeric_limits<double>::quiet_NaN(),
       std::numeric_limits<double>::infinity(), -std::numeric_limits<double>::infinity()}) {
    MondrianOpenFxSourceFrame view{}; size_t index = 999;
    MondrianOpenFxSourceGeometry geometry{};
    require(!binding.frame("SourceFrom", time, current, {1, 1}, view, index) &&
        !binding.geometry("SourceFrom", time, current, {1, 1}, geometry) &&
        producer.pixels == pixels && producer.rods == rods,
        "invalid request time refuses before producer callbacks");
  }
  producer.status = kOfxStatFailed;
  MondrianOpenFxSourceFrame view{}; size_t index = 999;
  require(!binding.frame("SourceFrom", -1.25, current, {1, 1}, view, index),
      "real upstream absence never substitutes the current image");
  producer.status = kOfxStatErrMemory;
  int failure = kOfxStatOK;
  require(!binding.frame("SourceFrom", -1.25, current, {1, 1}, view, index, &failure) &&
      failure == kOfxStatErrMemory,
      "outside nominal metadata retains the actual producer's memory refusal");
}
static void currentOutsideInputRange() {
  constexpr double current = 1.25;
  OfxRGBAColourF pixel{-2, 4, .5f, 1};
  for (const auto& range : {std::array<double, 3>{-16, -1, -1.25}, {2, 48, 3.75}}) {
    MondrianOpenFxSourceFrame history{range[2], &pixel, sizeof(pixel), -1, 3, 1, 1, 2, 1.5, {-1,3,0,4}};
    history = rasterSource(history);
    Provider producer{history};
    MondrianOpenFxSourceProvider callbacks{&producer, Provider::fetch, Provider::geometry, nullptr};
    MondrianOpenFxNamedInput input{"SourceFrom", std::strlen("SourceFrom"),
        range[0], range[1], &history, 1, &callbacks};
    setMetadata(input, history);
    input.current.time = current;
    input.current.width = 0;
    input.current.canonical_rod[2] = input.current.canonical_rod[0];
    MondrianOpenFx::NamedInputs binding;
    require(binding.configure(&input, 1, current, {1, 1}),
        "current absence outside an independent input range retains its historical payload");
    MondrianOpenFxSourceFrame view{}; size_t index = 999;
    require(binding.frame("SourceFrom", range[2], current, {1, 1}, view, index) &&
        view.time == range[2] && view.pixels == &pixel && index > 0 && index <= input.frame_count,
        "historical input remains the exact supplied image");
    const size_t historicalIndex = index;
    require(binding.frame("SourceFrom", range[2], current, {1, 1}, view, index) &&
        view.pixels == &pixel && index == historicalIndex,
        "repeated historical reads retain their additional-image identity");
    require(!binding.frame("SourceFrom", current, current, {1, 1}, view, index) &&
        producer.pixels == 0 && producer.rods == 0,
        "proven current absence cannot execute a producer callback");
    auto currentImage = history; currentImage.time = current;
    auto present = input; present.current.width = 1;
    present.current.canonical_rod[2] = history.canonical_rod[2]; present.frames = &currentImage;
    require(binding.configure(&present, 1, current, {1, 1}) &&
        binding.frame("SourceFrom", current, current, {1, 1}, view, index) &&
        view.pixels == &pixel && index == 0,
        "real current pixels outside nominal metadata retain current-image identity");
    require(binding.bind(&input, 1, current, {1, 1}),
        "proven current absence may replace the real current view");
    auto outside = history; outside.time = current;
    auto invalid = input; invalid.frames = &outside;
    require(!binding.configure(&invalid, 1, current, {1, 1}),
        "current absence cannot contradict a nonempty current payload");
    invalid = input; invalid.first_frame = std::numeric_limits<double>::quiet_NaN();
    require(!binding.configure(&invalid, 1, current, {1, 1}), "empty metadata still rejects NaN range");
    invalid = input; invalid.first_frame = invalid.last_frame = std::numeric_limits<double>::infinity();
    require(!binding.configure(&invalid, 1, current, {1, 1}), "empty metadata rejects an infinite point");
    invalid = input; invalid.first_frame = invalid.last_frame + 1;
    require(!binding.configure(&invalid, 1, current, {1, 1}), "empty metadata still rejects inverted range");
    require(binding.metadata("SourceFrom")->first == range[0] &&
        binding.metadata("SourceFrom")->last == range[1],
        "all invalid updates leave the original selected domain intact");
  }
}
static void nominalRangeUpdates() {
  constexpr double time = 1.25;
  const double infinity = std::numeric_limits<double>::infinity();
  OfxRGBAColourF pixel{-2, 4, .5f, 1};
  auto image = rasterSource(MondrianOpenFxSourceFrame{time, &pixel, sizeof(pixel),
      0, 0, 1, 1, 2, 1, {0, 0, 1, 1}});
  Provider producer{image};
  MondrianOpenFxSourceProvider provider{&producer, Provider::fetch, Provider::geometry, nullptr};
  MondrianOpenFxNamedInput input{"Detail", 6, 0, 1, nullptr, 0, &provider};
  setMetadata(input, image);
  MondrianOpenFx::NamedInputs binding;
  require(binding.configure(&input, 1, time, {1, 1}), "range update initial metadata");
  const size_t ordinal = binding.ordinal("Detail");
  for (const auto& range : {std::array<double, 2>{-infinity, infinity},
       {-infinity, -2}, {3, infinity}, {-7, 5}, {0, 1}}) {
    input.first_frame = range[0]; input.last_frame = range[1];
    bool changed = false;
    require(binding.bind(&input, 1, time, {1, 1}, nullptr, nullptr, 0, &changed) && changed,
        "new nominal range must publish on the same input owner and notify clip change");
    require(binding.metadata("Detail")->first == range[0] && binding.metadata("Detail")->last == range[1] &&
        binding.ordinal("Detail") == ordinal, "range updates preserve connection identity");
    changed = true;
    require(binding.bind(&input, 1, time, {1, 1}, nullptr, nullptr, 0, &changed) && !changed,
        "unchanged nominal metadata emits no new clip change");
    for (double query : {-4294967296.25, 4294967296.25}) {
      MondrianOpenFxSourceFrame value{}; MondrianOpenFxSourceGeometry geometry{}; size_t index = 0;
      require(binding.frame("Detail", query, time, {1, 1}, value, index) && value.time == query &&
          value.pixels == &pixel && binding.geometry("Detail", query, time, {1, 1}, geometry),
          "nominal range never substitutes a finite fetch boundary");
    }
  }
  for (const auto& range : {std::array<double, 2>{infinity, infinity},
       {-infinity, -infinity}, {5, -7}, {std::numeric_limits<double>::quiet_NaN(), 1}}) {
    auto invalid = input; invalid.first_frame = range[0]; invalid.last_frame = range[1];
    require(!binding.bind(&invalid, 1, time, {1, 1}) &&
        binding.metadata("Detail")->first == input.first_frame &&
        binding.metadata("Detail")->last == input.last_frame,
        "invalid temporal metadata cannot partially replace the last admitted range");
  }
  binding.clearBorrowed();
  require(binding.metadata("Detail")->first == input.first_frame && binding.ordinal("Detail") == ordinal,
      "borrow retirement retains current metadata without pixels or new identity");
}
static void metadataWithoutCurrentPixels() {
  OfxRGBAColourF pixel{-2, 4, .5f, 1};
  MondrianOpenFxSourceFrame image{2.25, &pixel, sizeof(pixel), -1, 3, 1, 1, 2, 1.5, {-1,3,0,4}};
  image = rasterSource(image);
  Provider producer{image};
  MondrianOpenFxSourceProvider callbacks{&producer, Provider::fetch, Provider::geometry, nullptr};
  MondrianOpenFxNamedInput input{"SourceFrom", std::strlen("SourceFrom"), -4, 6, nullptr, 0, &callbacks};
  setMetadata(input, image);
  MondrianOpenFx::FrameState state;
  state.info.frame = image.time;
  state.info.render_scale[0] = state.info.render_scale[1] = 1;
  require(state.namedInputs.configure(&input, 1, image.time, {1, 1}),
      "initial port facts do not require current pixel backing");
  require(producer.pixels == 0 && producer.rods == 0,
      "configuration executes no source callback");
  const auto* metadata = state.namedInputs.metadata("SourceFrom");
  require(metadata && metadata->alpha == 2 && metadata->par == 1.5,
      "metadata retains the selected port's independent alpha and PAR");
  MondrianOpenFxSourceGeometry geometry{};
  require(state.sourceGeometry("SourceFrom", image.time, geometry) && geometry.x == -1 &&
      geometry.y == 3 && geometry.width == 1 && geometry.height == 1 && producer.rods == 0,
      "current RoD is an original scalar fact without a pixel borrow");
  MondrianOpenFxSourceFrame value{}; size_t index = 0;
  require(state.sourceFrame("SourceFrom", image.time, value, index) && value.pixels == &pixel &&
      index == producer.ordinal, "current pixels may be resolved on the original provider");
  auto absent = input;
  absent.current.width = absent.current.height = 0;
  absent.current.canonical_rod[2] = absent.current.canonical_rod[0];
  absent.current.canonical_rod[3] = absent.current.canonical_rod[1];
  MondrianOpenFx::NamedInputs initiallyAbsent;
  const unsigned beforeAbsence = producer.pixels;
  require(initiallyAbsent.configure(&absent, 1, image.time, {1, 1}) &&
      initiallyAbsent.geometry("SourceFrom", image.time, image.time, {1, 1}, geometry) &&
      !geometry.width && !geometry.height &&
      !initiallyAbsent.frame("SourceFrom", image.time, image.time, {1, 1}, value, index) &&
      producer.pixels == beforeAbsence,
      "first configuration can retain original port facts with proven current absence");
  bool changed = false;
  require(state.namedInputs.bind(&absent, 1, image.time, {1, 1}, nullptr, nullptr, 0, &changed) && changed,
      "proven current absence changes geometry without disconnecting the port");
  const unsigned calls = producer.pixels;
  require(state.sourceGeometry("SourceFrom", image.time, geometry) && !geometry.width && !geometry.height &&
      !state.sourceFrame("SourceFrom", image.time, value, index) && producer.pixels == calls,
      "known current absence has empty RoD and never runs pixel work");
  require(state.sourceFrame("SourceFrom", image.time - .5, value, index) && value.pixels == &pixel &&
      value.time == image.time - .5, "current absence does not suppress historical image access");
  auto invalid = input;
  invalid.alpha = 0;
  invalid.frames = &image; invalid.frame_count = 1;
  require(!state.namedInputs.bind(&invalid, 1, image.time, {1, 1}) &&
      state.sourceGeometry("SourceFrom", image.time, geometry) && !geometry.width,
      "pixels contradicting the declared association refuse before replacing current absence");
  invalid = input; invalid.current.time += .25;
  require(!state.namedInputs.bind(&invalid, 1, image.time, {1, 1}), "geometry cannot belong to another time");
  invalid = input; invalid.current.pixelAspectRatio = std::numeric_limits<double>::quiet_NaN();
  require(!state.namedInputs.configure(&invalid, 1, image.time, {1, 1}), "unknown PAR is not a port fact");
  invalid = input; invalid.current.x = std::numeric_limits<int>::max();
  require(!state.namedInputs.bind(&invalid, 1, image.time, {1, 1}), "geometry overflow refuses before addition");
  auto mismatch = input; mismatch.frames = &image; mismatch.frame_count = 1; mismatch.current.x -= 1;
  require(!state.namedInputs.bind(&mismatch, 1, image.time, {1, 1}), "current pixels cannot contradict the declared RoD");
  require(state.namedInputs.bind(&input, 1, image.time, {1, 1}, nullptr, nullptr, 0, &changed) && changed,
      "valid geometry recovers on the same native owner");
  state.namedInputs.clearBorrowed();
  require(!state.sourceFrame("SourceFrom", image.time - .5, value, index) &&
      state.sourceGeometry("SourceFrom", image.time, geometry) && geometry.width == 1,
      "borrow retirement retains only owned scalar metadata");
}
static void preciseSupport() {
  OfxRGBAColourF pixel{-2,4,.5f,1};
  MondrianOpenFxSourceFrame source{2.25,&pixel,sizeof(pixel),-1,3,1,1,2,1.5,{-1,3,0,4},
      {-1.25,3.125,-.25,3.875}};
  MondrianOpenFxNamedInput input{"Detail",6,-4,6,&source,1,nullptr};
  setMetadata(input,source);
  MondrianOpenFx::NamedInputs inputs;
  require(inputs.configure(&input,1,2.25,{1,1}) && inputs.bind(&input,1,2.25,{1,1}),
      "fractional source support admits its exact pixel enclosure");
  MondrianOpenFxSourceGeometry geometry{};
  require(inputs.geometry("Detail",2.25,2.25,{1,1},geometry) &&
      std::equal(std::begin(source.canonical_rod),std::end(source.canonical_rod),geometry.canonical_rod),
      "continuous metadata survives independently from pixel bounds");
  auto refined = source; refined.canonical_rod[0] = -1.125;
  auto replacement = input; replacement.frames = &refined; setMetadata(replacement, refined);
  bool domainChanged = false;
  require(inputs.bind(&replacement,1,2.25,{1,1},nullptr,nullptr,0,&domainChanged) && domainChanged,
      "continuous support edits inside the same pixel enclosure must notify Clip change");
  require(inputs.geometry("Detail",2.25,2.25,{1,1},geometry) && geometry.canonical_rod[0] == -1.125,
      "continuous support update retains the exact newly admitted value");
  auto later = refined; later.time = 2.5;
  replacement.frames = &later; setMetadata(replacement, later); domainChanged = true;
  require(inputs.bind(&replacement,1,2.5,{1,1},nullptr,nullptr,0,&domainChanged) && !domainChanged,
      "a different sample time alone must not synthesize a Clip domain change");
  require(inputs.bind(&input,1,2.25,{1,1},nullptr,nullptr,0,&domainChanged) && domainChanged,
      "continuous support can be restored on the original input binding");
  auto changed=input; changed.current.canonical_rod[0]=-.875;
  require(!inputs.bind(&changed,1,2.25,{1,1}),
      "same pixel enclosure cannot conceal a change in published support");
  auto invalid=source; invalid.canonical_rod[0]=-2.; changed=input; changed.frames=&invalid;
  require(!inputs.bind(&changed,1,2.25,{1,1}),"non-enclosing canonical support is refused");
  auto regional = source; regional.rod = {-4096,-4096,4096,4096};
  regional = rasterSource(regional);
  const OfxRectI demand{-1,3,0,4};
  require(MondrianOpenFx::admitsSourceView(regional,2,1.5,{1,1},&demand),
      "a small regional view need not allocate its complete large source RoD");
  require(!MondrianOpenFx::admitsSourceView(regional,2,1.5,{1,1}),
      "the same small view cannot masquerade as complete pixel delivery");
  const OfxRectD outside{-1.5,3.25,-1.375,3.75}; OfxRectI bounds{};
  require(!MondrianOpenFx::imageViewBounds({-1,3,0,4},1.5,{1,1},&outside,true,bounds,
      MondrianOpenFx::sourceCanonicalRegion(source.canonical_rod)),
      "a demand in the rounded pixel fringe has no continuous coverage");
}
static void backingBeyondSupport() {
  std::array<OfxRGBAColourF,9> backing{};
  std::fill(backing.begin(),backing.end(),OfxRGBAColourF{1000,-1000,37,1});
  backing[4]={-2,4,.5f,1};
  MondrianOpenFxSourceFrame source{2.25,backing.data(),sizeof(backing),-2,2,3,3,2,1.5,
      {-1,3,0,4},{-1.25,3.125,-.25,3.875}};
  MondrianOpenFxNamedInput input{"Detail",6,-4,6,&source,1,nullptr};setMetadata(input,source);
  MondrianOpenFx::NamedInputs inputs;
  require(inputs.configure(&input,1,2.25,{1,1}) && inputs.bind(&input,1,2.25,{1,1}),
      "allocation enclosing support must be admitted without a crop copy");
  MondrianOpenFxSourceFrame view{};size_t index=99;
  require(inputs.frame("Detail",2.25,2.25,{1,1},view,index) && index==0 &&
      view.pixels==backing.data() && view.x==-2 && view.y==2 && view.width==3 && view.height==3,
      "original backing bounds and pointer survive full support delivery");
  MondrianOpenFxSourceGeometry geometry{};
  require(inputs.geometry("Detail",2.25,2.25,{1,1},geometry) &&
      geometry.x==-1 && geometry.y==3 && geometry.width==1 && geometry.height==1 &&
      std::equal(std::begin(source.canonical_rod),std::end(source.canonical_rod),geometry.canonical_rod),
      "support metadata is independent from the larger allocation");
  const OfxRectI fringe{-2,2,-1,3};
  require(!inputs.frame("Detail",2.25,2.25,{1,1},view,index,nullptr,&fringe),
      "allocated fringe cannot satisfy a request outside published support");
  require(!inputs.bindOutputTarget(backing.data(),sizeof(OfxRGBAColourF)),
      "unexposed source backing is still immutable for alias admission");
}
static void representationUpdates() {
  OfxRGBAColourF pixel{-2, 4, .5f, .5f};
  auto image = rasterSource(MondrianOpenFxSourceFrame{
      2.25, &pixel, sizeof(pixel), 0, 0, 1, 1, 1, 1, {0,0,1,1}});
  Provider producer{image};
  MondrianOpenFxSourceProvider callbacks{&producer, Provider::fetch, Provider::geometry, nullptr};
  MondrianOpenFxNamedInput input{"Backdrop", 8, -4, 6, nullptr, 0, &callbacks};
  setMetadata(input, image);
  MondrianOpenFx::NamedInputs inputs;
  require(inputs.configure(&input, 1, image.time, {1, 1}), "associated input owner");
  auto replacement = input; replacement.alpha = 0;
  bool changed = false;
  require(inputs.bind(&replacement, 1, image.time, {1, 1}, nullptr, nullptr, 0, &changed) &&
      changed && inputs.metadata("Backdrop")->alpha == 0 && producer.pixels == 0 && producer.rods == 0,
      "an upstream edit publishes actual association and clip change without running its producer");
  MondrianOpenFxSourceFrame value{}; size_t index = 0;
  require(!inputs.frame("Backdrop", image.time, image.time, {1, 1}, value, index),
      "late pixels must match the newly committed association");
  producer.image.alpha = 0;
  require(inputs.frame("Backdrop", image.time, image.time, {1, 1}, value, index) &&
      value.alpha == 0 && value.pixels == &pixel && pixel.r == -2 && pixel.a == .5f,
      "accepted late pixels retain their exact HDR values and association");
  changed = true;
  require(inputs.bind(&replacement, 1, image.time, {1, 1}, nullptr, nullptr, 0, &changed) && !changed,
      "unchanged association does not emit another clip change");
  for (int alpha : {2, 1, 0}) {
    pixel.a = alpha == 2 ? 1.f : .5f;
    image.alpha = alpha;
    replacement.frames = &image; replacement.frame_count = 1; replacement.alpha = alpha;
    changed = false;
    require(inputs.bind(&replacement, 1, image.time, {1, 1}, nullptr, nullptr, 0, &changed) &&
        changed && inputs.metadata("Backdrop")->alpha == alpha,
        "opaque, associated and straight edits update the same owner");
  }
  auto invalid = replacement; invalid.alpha = 3;
  require(!inputs.bind(&invalid, 1, image.time, {1, 1}) && inputs.metadata("Backdrop")->alpha == 0,
      "unknown association cannot replace accepted metadata");
  invalid = replacement; invalid.alpha = 1;
  require(!inputs.bind(&invalid, 1, image.time, {1, 1}) && inputs.metadata("Backdrop")->alpha == 0,
      "eager pixels cannot contradict a replacement association");
  invalid = replacement; invalid.alpha = 2; image.alpha = 2;
  require(!inputs.bind(&invalid, 1, image.time, {1, 1}) && inputs.metadata("Backdrop")->alpha == 0,
      "opaque declaration still requires unit pixel alpha");

  image.alpha = 0;
  auto second = replacement; second.clip_name = "Detail"; second.clip_name_length = 6;
  std::array<MondrianOpenFxNamedInput, 2> pair{replacement, second};
  MondrianOpenFx::NamedInputs complete;
  require(complete.configure(pair.data(), pair.size(), image.time, {1, 1}), "two unchanged input owners");
  pair[0].alpha = 1; pair[0].frames = nullptr; pair[0].frame_count = 0; pair[1].alpha = 3;
  require(!complete.bind(pair.data(), pair.size(), image.time, {1, 1}) &&
      complete.metadata("Backdrop")->alpha == 0 && complete.metadata("Detail")->alpha == 0,
      "a later invalid port cannot partially commit an earlier valid association change");

  input.clip_name = "Source"; input.clip_name_length = 6; input.alpha = 0;
  MondrianOpenFx::NamedInputs current;
  require(current.configure(&input, 1, image.time, {1, 1}, nullptr,
      MondrianOpenFx::NamedInputs::SamplingBinding::CurrentSource), "prepared current Source");
  replacement = input; replacement.alpha = 1;
  require(!current.bind(&replacement, 1, image.time, {1, 1}) &&
      current.metadata("Source")->alpha == 0 && current.bind(&input, 1, image.time, {1, 1}),
      "single Source preserves its separately prepared storage contract and recovers");
}
static void mappedComponentsKeepInitialBorrowTyped() {
  const OfxRGBAColourF rgba{-2.0f, 4.0f, .25f, .5f};
  const std::array<float, 3> rgb{rgba.r, rgba.g, rgba.b};
  const auto initial = rasterSource(MondrianOpenFxSourceFrame{
      2, &rgba, sizeof(rgba), 0,0,1,1,0,1,{0,0,1,1}});
  const std::array<uint16_t, 3> shortRgb{0, 65535, 16384};
  std::array<MondrianOpenFxSourceFrame, 2> packed{initial, initial};
  packed[0].pixels = rgb.data();
  packed[0].bytes = sizeof(rgb);
  packed[1].pixels = shortRgb.data();
  packed[1].bytes = sizeof(shortRgb);
  const MondrianOpenFxSourceProvider provider{&packed,
      [](const void* data, double time, int components, int depth,
         MondrianOpenFxSourceFrame* output, size_t* ordinal) {
        if (components != MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB ||
            (depth != MONDRIAN_OPENFX_DEPTH_FLOAT && depth != MONDRIAN_OPENFX_DEPTH_SHORT)) {
          return kOfxStatFailed;
        }
        const size_t slot = depth == MONDRIAN_OPENFX_DEPTH_SHORT ? 1 : 0;
        *output = (*static_cast<const std::array<MondrianOpenFxSourceFrame, 2>*>(data))[slot];
        output->time = time;
        *ordinal = slot + 1;
        return kOfxStatOK;
      }, nullptr, nullptr};
  MondrianOpenFxNamedInput input{"Detail", 6, 0, 4, &initial, 1, &provider};
  setMetadata(input, initial);
  MondrianOpenFx::NamedInputs inputs;
  require(inputs.configure(&input, 1, 2, {1, 1}) && inputs.bind(&input, 1, 2, {1, 1}),
      "prepared default RGBA borrow");
  MondrianOpenFxSourceFrame view{};
  size_t ordinal = 99;
  require(inputs.frame("Detail", 2, 2, {1, 1}, view, ordinal) &&
      view.pixels == &rgba && ordinal == 0, "the matching view retains its exact eager backing");
  require(inputs.admitsMappedLayout("Detail", MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB) &&
      inputs.frame("Detail", 2, 2, {1, 1}, view, ordinal, nullptr, nullptr,
                   MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB) &&
      view.pixels == rgb.data() && view.bytes == sizeof(rgb) && ordinal == 1,
      "remapping requests typed backing from the original provider");
  require(inputs.frame("Detail", 2, 2, {1, 1}, view, ordinal, nullptr, nullptr,
                       MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB, MONDRIAN_OPENFX_DEPTH_SHORT) &&
      view.pixels == shortRgb.data() && view.bytes == sizeof(shortRgb) && ordinal == 2,
      "same time and components can resolve a distinct native depth");
  packed[1].bytes = sizeof(rgb);
  require(!inputs.frame("Detail", 2, 2, {1, 1}, view, ordinal, nullptr, nullptr,
                        MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB, MONDRIAN_OPENFX_DEPTH_SHORT),
      "a provider cannot return the Float byte count for a Short view");
  input.provider = nullptr;
  require(inputs.bind(&input, 1, 2, {1, 1}) &&
      !inputs.admitsMappedLayout("Detail", MONDRIAN_OPENFX_FLOAT_COMPONENT_RGB),
      "a fixed backing cannot be reinterpreted");
}

int main() {
  try {
    preciseSupport();
    backingBeyondSupport();
    physicalImagePeriod();
    actualProducerOutsideNominalRange();
    currentOutsideInputRange();
    nominalRangeUpdates();
    metadataWithoutCurrentPixels();
    representationUpdates();
    mappedComponentsKeepInitialBorrowTyped();
    std::array<OfxRGBAColourF, 2> a{{{-2.0f, 4.0f, .25f, .5f}, {8.0f, -.5f, 3.0f, .75f}}};
    std::array<OfxRGBAColourF, 2> b{{{.125f, 2.0f, -1.0f, 1.0f}, {4.0f, 7.0f, .5f, 1.0f}}};
    MondrianOpenFxSourceFrame from{2, a.data(), sizeof(a), -1, 0, 2, 1, 0, 1, {-1,0,1,1}};
    MondrianOpenFxSourceFrame to{2, b.data(), sizeof(b), 4, 2, 1, 2, 2, 2, {4,2,5,4}};
    from = rasterSource(from, .5, 1); to = rasterSource(to, .5, 1);
    Provider pa{from}, pb{to};
    pa.extent = std::array<double, 2>{0, 4};
    pb.extent = std::array<double, 2>{1, 3};
    MondrianOpenFxSourceProvider sa{&pa, Provider::fetch, Provider::geometry, nullptr};
    MondrianOpenFxSourceProvider sb{&pb, Provider::fetch, Provider::geometry, nullptr};
    std::array<MondrianOpenFxNamedInput, 2> inputs{{
        {"SourceFrom", std::strlen("SourceFrom"), 0, 4, &from, 1, &sa},
        {"SourceTo", std::strlen("SourceTo"), 1, 3, &to, 1, &sb}}};
    setMetadata(inputs[0], from); setMetadata(inputs[1], to);
    const OfxPointD scale{.5,1};
    MondrianOpenFx::FrameState state;
    state.info.frame = 2; state.info.render_scale[0] = scale.x; state.info.render_scale[1] = scale.y;
    state.imageNamespace[0] = 1;
    require(state.namedInputs.configure(inputs.data(), inputs.size(), 2, scale), "configure two distinct images");
    require(state.beginImageBinding(), "image namespace");
    require(state.inputIdentifier("SourceFrom", 0) != state.inputIdentifier("SourceTo", 0), "equal-time input image identities must differ");
    const auto firstOrdinal = state.namedInputs.ordinal("SourceFrom");
    auto reordered = inputs; std::swap(reordered[0], reordered[1]);
    require(state.namedInputs.bind(reordered.data(), reordered.size(), 2, scale), "name binding independent of array order");
    require(state.namedInputs.ordinal("SourceFrom") == firstOrdinal, "stable input namespace");
    require(state.namedInputs.metadata("SourceFrom")->alpha == 0 && state.namedInputs.metadata("SourceTo")->alpha == 2, "independent alpha");
    require(state.namedInputs.metadata("SourceFrom")->par == 1 && state.namedInputs.metadata("SourceTo")->par == 2, "independent PAR");
    require(state.namedInputs.metadata("SourceFrom")->first == 0 && state.namedInputs.metadata("SourceTo")->first == 1, "independent ranges");
    const auto read = [&](const char* name, double time, const OfxRGBAColourF* expected, size_t expectedIndex) {
      MondrianOpenFxSourceFrame view{}; size_t index = 999;
      require(state.sourceFrame(name, time, view, index), "selected image must exist");
      require(view.pixels == expected && index == expectedIndex, "exact selected backing/ordinal");
    };
    read("SourceFrom", 2, a.data(), 0); read("SourceTo", 2, b.data(), 0);
    MondrianOpenFxSourceGeometry geometry{};
    require(state.sourceGeometry("SourceTo", 2, geometry) && geometry.x == 4 && geometry.y == 2 &&
        geometry.width == 1 && geometry.height == 2 && geometry.pixelAspectRatio == 2, "actual input geometry");
    require(state.sourceGeometry("SourceFrom", 3, geometry) && pa.rods == 1 && pa.pixels == 0 && pb.rods == 0, "metadata request selects input without pixels");
    read("SourceFrom", 3, a.data(), 1); read("SourceTo", 3, b.data(), 1);
    require(pa.pixels == 1 && pb.pixels == 1, "independent providers");
    MondrianOpenFxSourceFrame view{}; size_t index = 0; int failure = 0;
    require(!state.sourceFrame("Source", 2, view, index) && !state.sourceFrame("SourceTo", 4, view, index), "unknown and absent input cannot borrow another Clip");
    require(pa.pixels == 1 && pb.pixels == 2,
        "unknown names refuse before callback; the selected physical producer proves absence");
    pb.status = kOfxStatErrMemory;
    require(!state.sourceFrame("SourceTo", 3, view, index, &failure) && failure == kOfxStatErrMemory, "selected provider memory error");
    pb.status = kOfxStatOK;
    auto invalid = inputs; invalid[1] = invalid[0];
    require(!state.namedInputs.bind(invalid.data(), invalid.size(), 2, scale), "duplicate input refused atomically");
    read("SourceTo", 2, b.data(), 0);
    auto bad = to; bad.pixelAspectRatio = 1; invalid = inputs; invalid[1].frames = &bad;
    require(!state.namedInputs.bind(invalid.data(), invalid.size(), 2, scale), "PAR configuration drift");
    bad = to; bad.bytes -= sizeof(float);
    require(!state.namedInputs.bind(invalid.data(), invalid.size(), 2, scale), "truncated buffer refused");
    bad = to; bad.rod = {std::numeric_limits<int>::min(),0,std::numeric_limits<int>::max(),2};
    require(!state.namedInputs.configure(invalid.data(), invalid.size(), 2, scale), "overflowing geometry refused before arithmetic");
    read("SourceTo", 2, b.data(), 0);
    require(!state.namedInputs.bind(inputs.data(), inputs.size(), 2, scale, nullptr,
        a.data() + 1, sizeof(OfxRGBAColourF)), "partial writable overlap refused atomically");
    read("SourceFrom", 2, a.data(), 0); read("SourceTo", 2, b.data(), 0);
    auto writable = a;
    require(state.namedInputs.bind(inputs.data(), inputs.size(), 2, scale, nullptr,
        writable.data(), sizeof(writable)), "disjoint writable span");
    pa.image.pixels = writable.data();
    require(!state.sourceFrame("SourceFrom", 3, view, index), "provider cannot return the writable output as input");
    pa.image = from;
    auto shared = inputs; shared[1].frames = &from; setMetadata(shared[1], from);
    MondrianOpenFx::NamedInputs readOnlyAlias;
    require(readOnlyAlias.configure(shared.data(), shared.size(), 2, scale), "read-only input aliasing remains legal");
    // Every cooperative cancellation point refuses without publishing a partial
    // replacement. Discover the finite point count instead of fixing a call count.
    auto nextA = a, nextB = b;
    nextA.front().r -= 1; nextB.front().g += 1;
    auto nextFrom = from, nextTo = to;
    nextFrom.pixels = nextA.data(); nextTo.pixels = nextB.data();
    auto replacement = inputs;
    replacement[0].frames = &nextFrom; replacement[1].frames = &nextTo;
    bool completed = false;
    for (int stopAfter = 0; stopAfter < 1000; ++stopAfter) {
      int remaining = stopAfter;
      MondrianOpenFxInvocationControl control{};
      control.context = &remaining; control.abort = abortCountdown;
      if (state.namedInputs.bind(replacement.data(), replacement.size(), 2, scale, &control)) { completed = true; break; }
      read("SourceFrom", 2, a.data(), 0); read("SourceTo", 2, b.data(), 0);
    }
    require(completed, "bounded cancellation validation completes");
    read("SourceFrom", 2, nextA.data(), 0); read("SourceTo", 2, nextB.data(), 0);
    require(state.namedInputs.bind(inputs.data(), inputs.size(), 2, scale), "restore original complete binding");
    std::atomic<bool> correct{true};
    const auto concurrentRead = [&](const char* name, const OfxRGBAColourF* expected) {
      for (unsigned i = 0; i < 100; ++i) {
        MondrianOpenFxSourceFrame value{}; size_t ordinal = 99;
        if (!state.sourceFrame(name, 2, value, ordinal) || value.pixels != expected || ordinal != 0) { correct = false; }
      }
    };
    std::thread left(concurrentRead, "SourceFrom", a.data()), right(concurrentRead, "SourceTo", b.data());
    left.join(); right.join(); require(correct, "concurrent immutable input reads");
    {
      MondrianOpenFx::FrameBorrow borrowed(state);
    }
    require(!state.sourceFrame("SourceFrom", 2, view, index) && !state.sourceFrame("SourceTo", 3, view, index), "FrameBorrow retires every input and provider");
    // Only owned exact metadata remains readable after the original borrow.
    require(state.sourceGeometry("SourceTo", 2, geometry) && geometry.x == 4, "metadata survives without pixel ownership");
    // The caller's one resource bank already admits these borrowed backings.
    // Two independently valid views must not inherit the old additional-Source
    // allocation cap. Shared read-only backing keeps this control economical.
    std::vector<OfxRGBAColourF> highResolution(size_t(2304) * 2048, OfxRGBAColourF{-2,4,.5f,.25f});
    MondrianOpenFxSourceFrame large{2,highResolution.data(),highResolution.size() * sizeof(OfxRGBAColourF),
        0,0,2304,2048,0,1,{0,0,2304,2048}};
    large = rasterSource(large, scale.x, scale.y);
    auto largeInputs = inputs;
    for (auto& input : largeInputs) { input.frames = &large; input.provider = nullptr; setMetadata(input, large); }
    MondrianOpenFx::NamedInputs highResolutionInputs;
    require(highResolutionInputs.configure(largeInputs.data(), largeInputs.size(), 2, scale),
        "individually valid borrowed inputs use the caller's aggregate resource authority");
    std::puts("NamedInputBindings PASS: Clip identity, per-input metadata/providers, atomic refusal/cancellation, immutable concurrency and complete borrow retirement");
    return 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr, "NamedInputBindings FAILED: %s\n", error.what()); return 1;
  }
}
