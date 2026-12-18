// SPDX-License-Identifier: BSD-3-Clause
// Actual native ABI/owned plugin proof; no Product/Catalog/graph compatibility claim.
#include "source_support.h"
#include "render.h"
#include "ofxPixels.h"
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <limits>
#include <random>
#include <stdexcept>
#include <string>
#include <vector>
namespace {
void require(bool value, const char* why) { if (!value) { throw std::runtime_error(why); } }
void environment(const char* name, const char* value) {
#ifdef _WIN32
  require(_putenv_s(name, value ? value : "") == 0, "owned mode");
#else
  require((value ? setenv(name, value, 1) : unsetenv(name)) == 0, "owned mode");
#endif
}
void mode(const char* value) { environment("MONDRIAN_OPENFX_GENERAL_MODE", value); }
void domainCase(const char* value) { environment("MONDRIAN_OPENFX_GENERAL_DOMAIN_CASE", value); }
struct Session {
  MondrianOpenFxSession* value = nullptr;
  ~Session() { mondrian_openfx_session_destroy(value); }
  Session() = default; Session(const Session&) = delete; Session& operator=(const Session&) = delete;
};
struct Control {
  bool stop = false, allow = true;
  size_t requested = 0;
  static int abort(const void* raw) { return static_cast<const Control*>(raw)->stop ? 1 : 0; }
  static int memory(const void* raw, size_t, size_t bytes) {
    auto& self = *const_cast<Control*>(static_cast<const Control*>(raw)); self.requested = bytes;
    return self.allow ? 1 : 0;
  }
  MondrianOpenFxInvocationControl abi() const {
    MondrianOpenFxInvocationControl value{}; value.context = this; value.abort = abort; value.acquire_memory = memory; return value;
  }
};
struct Inputs {
  std::array<OfxRGBAColourF, 60> a{}, b{}, c{};
  std::array<std::array<MondrianOpenFxSourceFrame, 2>, 3> frames{};
  std::array<MondrianOpenFxNamedInput, 3> values{};
  Inputs() {
    std::fill(a.begin(), a.end(), OfxRGBAColourF{-2, .5f, 4, .25f});
    std::fill(b.begin(), b.end(), OfxRGBAColourF{.1f, 3, -.5f, .5f});
    std::fill(c.begin(), c.end(), OfxRGBAColourF{7, -1, .25f, 1});
    frames[0][0] = {2.25, a.data(), 36 * sizeof(OfxRGBAColourF), -1,-2,6,6,0,1,{-1,-2,5,4}};
    // Read-only aliases do not merge independent clip/image identities.
    frames[1][0] = {2.25, a.data(), 20 * sizeof(OfxRGBAColourF), -1,-1,4,5,1,2,{-1,-1,3,4}};
    frames[1][1] = frames[1][0]; frames[1][1].time = 2.75; frames[1][1].pixels = b.data();
    frames[2][0] = {2.25, c.data(), 50 * sizeof(OfxRGBAColourF), -2,-1,10,5,2,.5,{-2,-1,8,4}};
    frames[2][1] = frames[2][0]; frames[2][1].time = 2;
    const char* names[]{"Backdrop", "Foreground", "Detail"};
    for (size_t i = 0; i < values.size(); ++i) {
      auto& input = values[i]; const auto& frame = frames[i][0];
      input.clip_name = names[i]; input.clip_name_length = std::strlen(names[i]);
      input.first_frame = 0; input.last_frame = 1; // Metadata, not a fetch clamp.
      input.frames = frames[i].data(); input.frame_count = i == 0 ? 1 : 2; input.alpha = frame.alpha;
      for (auto& value : frames[i]) { if (value.width) { value = rasterSource(value); } }
      input.current = sourceGeometry(frame);
      input.components = MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
    }
  }
  void changeThirdGeometry() {
    for (auto& f : frames[2]) { f.x = -3; f.width = 12; f.bytes = 60 * sizeof(OfxRGBAColourF); f.rod = {-3,-1,9,4}; }
    for (auto& value : frames[2]) { value = rasterSource(value); }
    values[2].current = sourceGeometry(frames[2][0]);
  }
};
MondrianOpenFxFrameInfo info() {
  MondrianOpenFxFrameInfo value{};
  value.width = 4; value.height = 3; value.project_width = 4; value.project_height = 3;
  value.project_pixel_aspect_ratio = value.pixel_aspect_ratio = 1;
  value.frame = 2.25; value.frame_rate = 24; value.first_frame = 0; value.last_frame = 8;
  value.render_scale[0] = value.render_scale[1] = 1; return value;
}
int create(const char* binary, const char* bundle, Session& owner, const MondrianOpenFxNamedInput* inputs, size_t count,
           const MondrianOpenFxInvocationControl* control = nullptr, Session* retired = nullptr) {
  const auto frame = info(); std::array<uint8_t, 16> space{};
  std::random_device random;
  for (auto& byte : space) { byte = static_cast<uint8_t>(random()); }
  space[0] |= 1; // Each attempted native owner has its own nonzero image namespace.
  return mondrian_openfx_session_create_named(binary, bundle, "org.mondrian.fixture.general", 1, 0, 4,
      space.data(), 12 * sizeof(OfxRGBAColourF), &frame, inputs, count, nullptr, 0, control, nullptr,
      &owner.value, retired ? &retired->value : nullptr);
}
void pixels(const std::array<OfxRGBAColourF, 12>& output, bool zero = false) {
  for (const auto& p : output) {
    const float expected[]{zero ? 2.f : -2.f + 2 * .1f + 3 * 7,
        zero ? -1.f : .5f + 2 * 3 - 3, zero ? 3.f : 4.f - 1 + 3 * .25f, zero ? .4f : .6f};
    const float actual[]{p.r, p.g, p.b, p.a};
    for (int lane = 0; lane < 4; ++lane) { require(std::abs(actual[lane] - expected[lane]) < 1e-5f, "independent three-input HDR/alpha output"); }
  }
}
struct Parameter {
  bool found = false;
  struct Clip { std::string name; int optional, temporal, mask; uint32_t components; };
  std::vector<Clip> clips;
  static int receive(void* raw, const MondrianOpenFxParameterInfo* value) {
    auto& self = *static_cast<Parameter*>(raw);
    if (std::string(value->name, value->name_length) == "Transition") { self.found = value->kind == 1; }
    return 0;
  }
  static int receiveClip(void* raw, const MondrianOpenFxClipInfo* value) {
    auto& self = *static_cast<Parameter*>(raw);
    self.clips.push_back({std::string(value->name, value->name_length), value->optional,
        value->temporal_access, value->is_mask, value->supported_components});
    return 0;
  }
  static int refuseClip(void*, const MondrianOpenFxClipInfo*) { return 1; }
};
struct OutputTarget {
  Control* control;
  std::vector<OfxRGBAColourF> pixels;
  MondrianOpenFxOutputImageSpec requested{};
  int calls = 0;
  bool cancel = false, shortCapacity = false, bad = false;
  void* alias = nullptr;
  size_t aliasBytes = 0;
  static int acquire(const void* raw, const MondrianOpenFxOutputImageSpec* spec,
                     void** data, size_t, size_t* bytes) noexcept {
    auto& self = *const_cast<OutputTarget*>(static_cast<const OutputTarget*>(raw));
    try {
      ++self.calls; self.requested = *spec;
      const int64_t width = int64_t(spec->bounds[2]) - spec->bounds[0];
      const int64_t height = int64_t(spec->bounds[3]) - spec->bounds[1];
      if (width <= 0 || height <= 0 || spec->row_bytes != size_t(width) * sizeof(OfxRGBAColourF) ||
          spec->bytes != spec->row_bytes * size_t(height)) { self.bad = true; return -1; }
      if (!Control::memory(self.control, 0, spec->bytes)) { return 0; }
      if (self.alias) { *data = self.alias; *bytes = self.aliasBytes; }
      else {
        self.pixels.assign(spec->bytes / sizeof(OfxRGBAColourF), OfxRGBAColourF{31, 32, 33, 34});
        *data = self.pixels.data(); *bytes = spec->bytes - (self.shortCapacity ? sizeof(OfxRGBAColourF) : 0);
      }
      if (self.cancel) { self.control->stop = true; }
      return 1;
    } catch (...) { self.bad = true; return -1; }
  }
  MondrianOpenFxOutputTargetProvider abi() const { return {this, acquire}; }
};
bool empty(const MondrianOpenFxOutputImageSpec& value) {
  return value.bytes == 0 && value.row_bytes == 0 &&
      std::all_of(std::begin(value.bounds), std::end(value.bounds), [](int v) { return v == 0; }) &&
      std::all_of(std::begin(value.domain.pixel_rod), std::end(value.domain.pixel_rod), [](int v) { return v == 0; }) &&
      std::all_of(std::begin(value.domain.canonical_rod), std::end(value.domain.canonical_rod), [](double v) { return v == 0; });
}
void fullImages(const char* binary, const char* bundle) {
  mode("domain-query"); domainCase(nullptr);
  Session owner; require(create(binary, bundle, owner, nullptr, 0) == 0, "full image owner");
  const auto frame = info(); Control control; OutputTarget target{&control};
  const auto abi = control.abi(); const auto output = target.abi();
  auto report = std::make_unique<MondrianOpenFxRenderReport>();
  MondrianOpenFxOutputImageSpec spec{};
  MondrianOpenFxParameter value{}; value.name = "Transition"; value.kind = 1;
  const auto render = [&](double parameter) {
    value.value[0] = parameter;
    return mondrian_openfx_session_render_image(owner.value, nullptr, 12 * sizeof(OfxRGBAColourF),
        &frame, &value, 1, report.get(), &abi, nullptr, nullptr, 0, nullptr, nullptr, 0, &output, &spec);
  };
  control.allow = false;
  require(render(.25) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED &&
      empty(spec) && target.pixels.empty() && target.calls == 1 && !target.bad &&
      control.requested == report->required_transient_bytes, "full target memory refusal before allocation/DSP");
  control.allow = true;
  require(render(.25) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_IMAGE &&
      spec.bytes == 12 * 6 * sizeof(OfxRGBAColourF) && spec.row_bytes == 12 * sizeof(OfxRGBAColourF) &&
      spec.alpha == MONDRIAN_OPENFX_ALPHA_PREMULTIPLIED && spec.bounds[0] == -2 && spec.bounds[1] == -2 &&
      spec.bounds[2] == 10 && spec.bounds[3] == 4, "complete image retains signed bounds and actual PM alpha");
  const auto nativeOwner = report->feedback.owner;
  require(std::all_of(target.pixels.begin(), target.pixels.end(), [](const auto& p) { return p.r == 1 && p.b == -2 && p.a == 1.5f; }),
      "every full-domain pixel, including outside viewport, was rendered once after refusal");
  const auto first = target.pixels; const float changes = first.front().g;
  std::array<OfxRGBAColourF, 12> viewport{};
  require(mondrian_openfx_session_render_named(owner.value, viewport.data(), sizeof(viewport), &frame,
      nullptr, 0, &value, 1, report.get(), &abi, nullptr) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME &&
      !std::memcmp(first.data(), target.pixels.data(), spec.bytes), "ordinary viewport render cannot overwrite a returned caller owner");
  require(render(.75) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_IMAGE &&
      spec.alpha == MONDRIAN_OPENFX_ALPHA_OPAQUE && spec.bounds[0] == -4 && spec.bounds[1] == -1 &&
      spec.bounds[2] == 12 && spec.bounds[3] == 5 && report->feedback.owner == nativeOwner &&
      std::all_of(target.pixels.begin(), target.pixels.end(), [changes](const auto& p) { return p.r == 3 && p.g == changes + 1 && p.b == -2 && p.a == 1; }),
      "same owner changes full geometry/alpha, preserves exact parameter notification and target Render count");
  const auto saved = target.pixels; const auto calls = target.calls;
  require(render(-.25) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_IMAGE &&
      spec.bytes == 0 && spec.row_bytes == 0 && spec.domain.canonical_rod[0] == .5 &&
      spec.domain.canonical_rod[2] == .5 && target.calls == calls && target.pixels.size() == saved.size() &&
      !std::memcmp(saved.data(), target.pixels.data(), saved.size() * sizeof(OfxRGBAColourF)), "empty support allocates/renders nothing and retains actual support");
  require(render(.25) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_IMAGE &&
      target.pixels.front().r == 4 && report->feedback.owner == nativeOwner, "empty support does not advance Render");
  const auto retained = target.pixels;
  mondrian_openfx_session_destroy(owner.value); owner.value = nullptr;
  require(!std::memcmp(retained.data(), target.pixels.data(), retained.size() * sizeof(OfxRGBAColourF)), "caller target outlives native instance");
  for (const bool cancel : {false, true}) {
    Session badOwner; require(create(binary, bundle, badOwner, nullptr, 0) == 0, "invalid target test owner");
    Control stopped; OutputTarget denied{&stopped}; denied.cancel = cancel; denied.shortCapacity = !cancel;
    const auto deniedAbi = denied.abi(); const auto stopAbi = stopped.abi(); value.value[0] = .25;
    require(mondrian_openfx_session_render_image(badOwner.value, nullptr, sizeof(viewport), &frame,
        &value, 1, report.get(), &stopAbi, nullptr, nullptr, 0, nullptr, nullptr, 0, &deniedAbi, &spec) != 0 &&
        empty(spec) && denied.calls == 1 && !denied.bad &&
        std::all_of(denied.pixels.begin(), denied.pixels.end(), [](const auto& p) { return p.r == 31 && p.a == 34; }),
        "short target and owner stop refuse before Output first-fetch writes; no image publication");
  }
  mode(nullptr);
  Inputs inputs; Session named;
  require(create(binary, bundle, named, inputs.values.data(), inputs.values.size()) == 0, "named full image owner");
  MondrianOpenFxOutputDomain domain{};
  require(mondrian_openfx_session_query_output_domain(named.value, nullptr, sizeof(viewport), &frame,
      nullptr, 0, report.get(), nullptr, nullptr, nullptr, 0, nullptr, inputs.values.data(), inputs.values.size(), &domain) == 0 &&
      report->completion == MONDRIAN_OPENFX_OUTPUT_DOMAIN, "nonempty named metadata query borrows no fictitious output span");
  Control namedControl; OutputTarget namedTarget{&namedControl}; const auto namedAbi = namedTarget.abi();
  require(mondrian_openfx_session_render_image(named.value, nullptr, sizeof(viewport), &frame,
      nullptr, 0, report.get(), nullptr, nullptr, nullptr, 0, nullptr, inputs.values.data(), inputs.values.size(), &namedAbi, &spec) == 0 &&
      report->completion == MONDRIAN_OPENFX_RENDER_IMAGE &&
      std::equal(std::begin(spec.bounds), std::end(spec.bounds), domain.pixel_rod), "complete named source image retains independently queried support");
  const int width = spec.bounds[2] - spec.bounds[0];
  const auto inside = [](int x, int y, int left, int bottom, int right, int top) { return x >= left && y >= bottom && x < right && y < top; };
  for (size_t i = 0; i < namedTarget.pixels.size(); ++i) {
    const int x = spec.bounds[0] + int(i % size_t(width));
    const int y = spec.bounds[3] - 1 - int(i / size_t(width));
    const bool a = inside(x, y, -1, -2, 5, 4);
    const bool b = inside(int(std::floor((x + .5) / 2)), y, -1, -1, 3, 4);
    const bool c = inside(int(std::floor((x + .5) / .5)), y, -2, -1, 8, 4);
    const float expected[]{(a ? -2.f : 0.f) + (b ? .2f : 0.f) + (c ? 21.f : 0.f),
        (a ? .5f : 0.f) + (b ? 6.f : 0.f) + (c ? -3.f : 0.f),
        (a ? 4.f : 0.f) + (b ? -1.f : 0.f) + (c ? .75f : 0.f), .6f};
    const auto& p = namedTarget.pixels[i]; const float actual[]{p.r,p.g,p.b,p.a};
    for (int lane = 0; lane < 4; ++lane) { require(std::abs(actual[lane] - expected[lane]) < 1e-5f, "full image row order and independent spatial/PAR/HDR source oracle"); }
  }
  std::vector<OfxRGBAColourF> alias(std::max(size_t(36), namedTarget.pixels.size()), OfxRGBAColourF{-2,.5f,4,.25f});
  inputs.frames[0][0].pixels = alias.data();
  const auto before = alias; namedTarget.alias = alias.data(); namedTarget.aliasBytes = alias.size() * sizeof(OfxRGBAColourF);
  require(mondrian_openfx_session_render_image(named.value, nullptr, sizeof(viewport), &frame,
      nullptr, 0, report.get(), nullptr, nullptr, nullptr, 0, nullptr, inputs.values.data(), inputs.values.size(), &namedAbi, &spec) != 0 &&
      empty(spec) && !std::memcmp(before.data(), alias.data(), before.size() * sizeof(OfxRGBAColourF)), "late target rejects read-only source overlap before any write");
  std::puts("GeneralFullImageTarget PASS: full bounds/rows/alpha/pixels, empty support, original memory refusal/recovery, cancellation/capacity/alias refusal and caller ownership; native ABI only");
}
void execute(const char* binary, const char* bundle) {
  mode(nullptr);
  domainCase(nullptr);
  Parameter parameter; std::array<char, 256> label{}; size_t length = 0;
  auto notices = std::make_unique<MondrianOpenFxDescribeNotices>();
  require(mondrian_openfx_describe(binary, bundle, "org.mondrian.fixture.general", 1, 0, 4,
      label.data(), label.size(), &length, Parameter::receive, &parameter, notices.get()) == 0 &&
      parameter.found && notices->complete && !notices->fatal, "General actual native context description");
  parameter.found = false;
  int frameOrder = -1;
  MondrianOpenFxInstancePolicy instancePolicy{-1, -1};
  require(mondrian_openfx_describe_with_clips(binary, bundle, "org.mondrian.fixture.general", 1, 0, 4,
       label.data(), label.size(), &length, Parameter::receive, Parameter::receiveClip, &parameter,
        notices.get(), &frameOrder, 0, 0, 0, nullptr, nullptr, &instancePolicy) == 0 &&
       parameter.found && notices->complete && !notices->fatal && parameter.clips.size() == 5 && frameOrder == 0 &&
       instancePolicy.single == 0 && instancePolicy.exclusive_render == 0,
      "parameters and real declared Clip inventory from one native description");
  const char* declared[]{"Output", "Backdrop", "Foreground", "Detail", "OptionalMask"};
  for (size_t i = 0; i < parameter.clips.size(); ++i) {
    const auto& clip = parameter.clips[i];
    require(clip.name == declared[i] && clip.optional == int(i == 4) && clip.temporal == int(i != 0) &&
        clip.mask == int(i == 4) && clip.components == (i == 4 ? MONDRIAN_OPENFX_COMPONENT_ALPHA : MONDRIAN_OPENFX_COMPONENT_RGBA),
        "copied declaration order, required/optional, temporal, mask and standard component facts survive native teardown");
  }
  require(mondrian_openfx_describe_with_clips(binary, bundle, "org.mondrian.fixture.general", 1, 0, 4,
       label.data(), label.size(), &length, Parameter::receive, Parameter::refuseClip, &parameter,
        notices.get(), &frameOrder, 0, 0, 0, nullptr, nullptr, &instancePolicy) == 8 &&
       instancePolicy.single == -1 && instancePolicy.exclusive_render == -1 &&
      notices->complete && !notices->fatal, "Clip callback refusal retires the same metadata owner");
  require(mondrian_openfx_describe_with_clips(binary, bundle, "org.mondrian.fixture.general", 1, 0, 4,
       label.data(), label.size(), &length, Parameter::receive, nullptr, &parameter,
        notices.get(), &frameOrder, 0, 0, 0, nullptr, nullptr, &instancePolicy) == 2 && !notices->complete,
      "null inventory callback cannot silently select the old ABI");
  Inputs inputs;
  {
    // Distinguish skipping Create from constructing and discarding a live instance.
    mode("reject-create");
    Session rejected;
    require(create(binary, bundle, rejected, inputs.values.data(), inputs.values.size()) == 4 && !rejected.value,
            "the fixture must reject any Create action that reaches it");
    Control control;
    auto abi = control.abi();
    abi.admit_instance = [](const void* raw, int, int) {
      auto& state = *const_cast<Control*>(static_cast<const Control*>(raw));
      state.stop = true;
      return 1;
    };
    Session owner, retired;
    const int result = create(binary, bundle, owner, inputs.values.data(), inputs.values.size(), &abi, &retired);
    mode(nullptr);
    require(control.stop && result == 6 && !owner.value && retired.value,
            "cancellation at instance admission must return only the closed module owner");
  }
  { Session invalid; require(create(binary, bundle, invalid, nullptr, 3) == 2 && !invalid.value, "null named array rejected before native loading"); }
  { auto duplicate = inputs.values; duplicate[2] = duplicate[0]; Session invalid;
    require(create(binary, bundle, invalid, duplicate.data(), duplicate.size()) == 2 && !invalid.value, "duplicate declared names refused"); }
  { Session invalid; require(create(binary, bundle, invalid, inputs.values.data(), 2) != 0 && !invalid.value, "required third input cannot disappear"); }
  { auto unknown = inputs.values; unknown[2].clip_name = "Unknown"; unknown[2].clip_name_length = 7; Session invalid;
    require(create(binary, bundle, invalid, unknown.data(), unknown.size()) != 0 && !invalid.value, "unknown binding cannot replace required input"); }
  for (const char* name : {"Unknown", "OptionalMask"}) {
    std::array<MondrianOpenFxNamedInput, 4> extended{};
    std::copy(inputs.values.begin(), inputs.values.end(), extended.begin());
    extended[3] = inputs.values[0]; extended[3].clip_name = name; extended[3].clip_name_length = std::strlen(name);
    Session invalid;
    require(create(binary, bundle, invalid, extended.data(), extended.size()) == 7 && !invalid.value,
        "unknown extra binding and connected Alpha-only clip refuse the RGBA profile before CreateInstance");
  }
  {
    Session owner; require(create(binary, bundle, owner, inputs.values.data(), inputs.values.size()) == 0 && owner.value, "General actual three-name native instance");
    std::array<OfxRGBAColourF, 12> output{}; auto report = std::make_unique<MondrianOpenFxRenderReport>(); const auto frame = info();
    Control control; const auto abi = control.abi();
    const auto render = [&](const MondrianOpenFxNamedInput* values, size_t count) {
      return mondrian_openfx_session_render_named(owner.value, output.data(), sizeof(output), &frame, values, count, nullptr, 0, report.get(), &abi, nullptr);
    };
    require(render(inputs.values.data(), inputs.values.size()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME && report->output_alpha == MONDRIAN_OPENFX_ALPHA_STRAIGHT, "General native pixels"); pixels(output);
    auto reordered = inputs.values; std::swap(reordered[0], reordered[2]);
    require(render(reordered.data(), reordered.size()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "immutable name mapping independent of packet order"); pixels(output);
    inputs.changeThirdGeometry();
    require(render(inputs.values.data(), inputs.values.size()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "third input clip-change notification on same instance"); pixels(output);
    auto duplicate = inputs.values; duplicate[2] = duplicate[0];
    require(render(duplicate.data(), duplicate.size()) != 0 && report->completion == MONDRIAN_OPENFX_RENDER_UNSET, "bad complete binding refuses atomically");
    const auto savedA = inputs.a, savedB = inputs.b, savedC = inputs.c;
    require(mondrian_openfx_session_render_named(owner.value, inputs.c.data() + 4, sizeof(output), &frame,
        inputs.values.data(), inputs.values.size(), nullptr, 0, report.get(), &abi, nullptr) == 2 &&
        report->completion == MONDRIAN_OPENFX_RENDER_UNSET &&
        !std::memcmp(savedA.data(), inputs.a.data(), sizeof(savedA)) &&
        !std::memcmp(savedB.data(), inputs.b.data(), sizeof(savedB)) &&
        !std::memcmp(savedC.data(), inputs.c.data(), sizeof(savedC)), "third-input output overlap refuses without changing any source");
    const auto savedOutput = output;
    control.stop = true;
    require(render(inputs.values.data(), inputs.values.size()) == 6 && report->completion == MONDRIAN_OPENFX_RENDER_UNSET &&
        !std::memcmp(savedOutput.data(), output.data(), sizeof(output)) && control.requested == 0, "original cancellation refuses before render or memory acquisition");
    control.stop = false;
    require(render(inputs.values.data(), inputs.values.size()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "same native owner recovers after refused input packet"); pixels(output);
  }
  // Different required ranges make union, intersection, host duration and the
  // optional input's wider range distinguishable. Pixel availability stays the
  // original service's decision, including requests outside nominal metadata.
  for (const char* choice : {"default", "handled", "single", "unbounded", "optional", "all_optional"}) {
    domainCase(choice); Inputs timed;
    const double first[]{-80, 3, -2}, last[]{90, 9, 7};
    for (size_t i = 0; i < timed.values.size(); ++i) {
      timed.values[i].first_frame = first[i]; timed.values[i].last_frame = last[i];
    }
    {
    Session owner; require(create(binary, bundle, owner, timed.values.data(), timed.values.size()) == 0 && owner.value,
        "General time-domain owner");
    const auto frame = info(); std::array<OfxRGBAColourF, 12> output{}; auto report = std::make_unique<MondrianOpenFxRenderReport>();
    const auto render = [&](const MondrianOpenFxParameter* value = nullptr) {
      return mondrian_openfx_session_render_named(owner.value, output.data(), sizeof(output), &frame,
          timed.values.data(), timed.values.size(), value, value ? 1 : 0, report.get(), nullptr, nullptr);
    };
    require(render() == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "General default/handled/optional/infinite domain consumed by actual Render"); pixels(output);
    // Parameters and nominal source labels change on the same owner. Names and
    // representation remain bound; Timeline duration and pixel authorization do not change.
    MondrianOpenFxParameter edited{}; edited.name = "Transition"; edited.kind = 1; edited.value[0] = .875;
    require(render(&edited) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,
        "same General instance refreshes parameter-dependent domain without changing Timeline authority"); pixels(output);
    const double infinity = std::numeric_limits<double>::infinity();
    for (const auto& range : {std::array<double, 2>{-11, 17}, {-infinity, infinity},
         {-infinity, 9}, {3, infinity}, {3, 9}}) {
      timed.values[1].first_frame = range[0]; timed.values[1].last_frame = range[1];
      require(render(&edited) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,
          "finite/unbounded range updates refresh the same General owner"); pixels(output);
      for (const auto& bad : {std::array<double, 2>{infinity, infinity},
           {-infinity, -infinity}, {17, -11}, {std::numeric_limits<double>::quiet_NaN(), 9}}) {
        auto invalid = timed.values; invalid[1].first_frame = bad[0]; invalid[1].last_frame = bad[1];
        const auto before = output;
        require(mondrian_openfx_session_render_named(owner.value, output.data(), sizeof(output), &frame,
            invalid.data(), invalid.size(), &edited, 1, report.get(), nullptr, nullptr) != 0 &&
            report->completion == MONDRIAN_OPENFX_RENDER_UNSET && !std::memcmp(output.data(), before.data(), sizeof(output)),
            "invalid nominal range refuses atomically before Render/output writes");
        require(render(&edited) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,
            "invalid nominal metadata preserves the healthy original owner"); pixels(output);
      }
    }
    require(render(&edited) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,
        "original finite range is restored on the same General owner"); pixels(output);
    }
    timed.values[1].first_frame = -std::numeric_limits<double>::infinity();
    timed.values[1].last_frame = std::numeric_limits<double>::infinity();
    Session fresh; require(create(binary, bundle, fresh, timed.values.data(), timed.values.size()) == 0 && fresh.value,
        "unbounded source metadata can also create a fresh General owner");
    const auto frame = info(); std::array<OfxRGBAColourF, 12> output{}; auto report = std::make_unique<MondrianOpenFxRenderReport>();
    require(mondrian_openfx_session_render_named(fresh.value, output.data(), sizeof(output), &frame,
        timed.values.data(), timed.values.size(), nullptr, 0, report.get(), nullptr, nullptr) == 0 &&
        report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "fresh preparation consumes updated input domain"); pixels(output);
  }
  for (const char* invalid : {"missing", "partial", "nan", "reversed", "dimension", "failed", "memory", "infinite_point"}) {
    domainCase(invalid); Session owner;
    require(create(binary, bundle, owner, inputs.values.data(), inputs.values.size()) == 0 && owner.value, "invalid-domain test owner");
    const auto frame = info(); std::array<OfxRGBAColourF, 12> output{}; const auto before = output;
    auto report = std::make_unique<MondrianOpenFxRenderReport>();
    require(mondrian_openfx_session_render_named(owner.value, output.data(), sizeof(output), &frame,
        inputs.values.data(), inputs.values.size(), nullptr, 0, report.get(), nullptr, nullptr) != 0 &&
        report->completion == MONDRIAN_OPENFX_RENDER_UNSET && !std::memcmp(output.data(), before.data(), sizeof(output)),
        "invalid/error time domain refuses before native Render/output writes");
  }
  domainCase(nullptr);
  mode("wide");
  {
    Session owner; require(create(binary, bundle, owner, inputs.values.data(), inputs.values.size()) == 0 && owner.value, "General expanded output domain instance");
    const auto frame = info(); std::array<OfxRGBAColourF, 12> output{}; auto report = std::make_unique<MondrianOpenFxRenderReport>();
    Control control; control.allow = false; const auto abi = control.abi(); const auto saved = output;
    const auto render = [&] { return mondrian_openfx_session_render_named(owner.value, output.data(), sizeof(output), &frame,
        inputs.values.data(), inputs.values.size(), nullptr, 0, report.get(), &abi, nullptr); };
    require(render() == 0 && report->completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED && report->required_transient_bytes > sizeof(output) &&
        control.requested == report->required_transient_bytes && !std::memcmp(saved.data(), output.data(), sizeof(output)), "expanded General domain respects original memory refusal");
    control.allow = true;
    require(render() == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "same General owner recovers after memory refusal"); pixels(output);
  }
  mode("zero");
  {
    Session owner; require(create(binary, bundle, owner, nullptr, 0) == 0 && owner.value, "zero-input General is configured, not legacy Source");
    const auto frame = info(); std::array<OfxRGBAColourF, 12> output{}; auto report = std::make_unique<MondrianOpenFxRenderReport>();
    require(mondrian_openfx_session_render(owner.value, nullptr, output.data(), sizeof(output), &frame, nullptr, 0,
        report.get(), nullptr, nullptr) == 2 && report->completion == MONDRIAN_OPENFX_RENDER_UNSET, "legacy entry cannot borrow a zero-input named owner");
    require(mondrian_openfx_session_render_named(owner.value, output.data(), sizeof(output), &frame, nullptr, 0, nullptr, 0, report.get(), nullptr, nullptr) == 0 &&
        report->completion == MONDRIAN_OPENFX_RENDER_FRAME, "General source-free canvas and optional Source remain disconnected"); pixels(output, true);
  }
  mode(nullptr);
  fullImages(binary, bundle);
}
}
int main(int argc, char** argv) {
  try {
    require(argc == 3, "explicit owned plugin binary and bundle"); execute(argv[1], argv[2]);
    std::puts("GeneralExecution PASS: three declared input names, zero-input/optional-disconnected, temporal/PAR/HDR/alpha/UID, packet order, third-input change, unknown/format/alias refusal, cancellation and memory refusal/recovery, time-domain defaults/overrides/atomic refusals; native ABI only"); return 0;
  } catch (const std::exception& error) { mode(nullptr); std::fprintf(stderr, "GeneralExecution FAILED: %s\n", error.what()); return 1; }
}
