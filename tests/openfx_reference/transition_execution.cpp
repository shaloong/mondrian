// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Actual product C ABI and an independent plugin fixture; no Catalog/graph claim.
#include "source_support.h"
#include "render.h"
#include "ofxPixels.h"
#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <memory>
#include <limits>
#include <stdexcept>
#include <string>
#include <vector>

namespace {
void require(bool value, const char* why) { if (!value) { throw std::runtime_error(why); } }
void environment(const char* name, const char* value) {
#ifdef _WIN32
  require(_putenv_s(name, value ? value : "") == 0, "test environment");
#else
  require((value ? setenv(name, value, 1) : unsetenv(name)) == 0, "test environment");
#endif
}
struct Trace {
  std::filesystem::path directory, file;
  Trace() {
    const auto stamp = std::chrono::steady_clock::now().time_since_epoch().count();
    for (unsigned i = 0; i < 64; ++i) {
      auto path = std::filesystem::temp_directory_path() / ("mondrian-transition-" + std::to_string(stamp) + "-" + std::to_string(i));
      if (std::filesystem::create_directory(path)) { directory = path; break; }
    }
    require(!directory.empty(), "unique test trace directory");
    file = directory / "actions.log";
    environment("MONDRIAN_OPENFX_TRANSITION_ACTION_LOG", file.string().c_str());
  }
  uintmax_t size() const { return std::filesystem::exists(file) ? std::filesystem::file_size(file) : 0; }
  ~Trace() {
    environment("MONDRIAN_OPENFX_TRANSITION_ACTION_LOG", nullptr);
    environment("MONDRIAN_OPENFX_TRANSITION_MODE", nullptr);
    std::error_code error; std::filesystem::remove(file, error); std::filesystem::remove(directory, error);
  }
};
struct Session {
  MondrianOpenFxSession* value = nullptr;
  ~Session() { mondrian_openfx_session_destroy(value); }
  Session() = default;
  Session(const Session&) = delete;
  Session& operator=(const Session&) = delete;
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
struct Provider {
  MondrianOpenFxSourceFrame frame{};
  double expected = 0;
  unsigned calls = 0;
  bool wrongTime = false;
  static int fetch(const void* raw, double time, int, int, MondrianOpenFxSourceFrame* output, size_t* index) {
    auto& self = *const_cast<Provider*>(static_cast<const Provider*>(raw));
    ++self.calls; self.wrongTime = self.wrongTime || time != self.expected;
    *output = self.frame; output->time = time; *index = 1; return 0;
  }
  static int geometry(const void* raw, double time, MondrianOpenFxSourceGeometry* output) {
    const auto& value = static_cast<const Provider*>(raw)->frame;
    *output = sourceGeometry(value); output->time = time;
    return 0;
  }
};
struct Inputs {
  // Extra capacity permits a legitimate, partially overlapping writable span.
  std::array<OfxRGBAColourF, 16> a{}, b{}, temporalA{}, temporalB{};
  MondrianOpenFxSourceFrame from{}, to{};
  std::array<MondrianOpenFxNamedInput, 2> values{};
  void refreshMetadata(double sx = 1, double sy = 1) {
    from = rasterSource(from, sx, sy); to = rasterSource(to, sx, sy);
    const MondrianOpenFxSourceFrame* frames[]{&from, &to};
    for (size_t i = 0; i < values.size(); ++i) {
      const auto& f = *frames[i];
      values[i].alpha = f.alpha;
      values[i].current = sourceGeometry(f);
      values[i].components = MONDRIAN_OPENFX_FLOAT_COMPONENT_RGBA;
    }
  }
  Inputs(double time, bool geometry) {
    for (size_t i = 0; i < a.size(); ++i) {
      a[i] = {-2 - float(i) / 4, 4 + float(i), .25f, .25f + float(i) / 32};
      b[i] = {8 + float(i) / 2, -1 - float(i) / 8, 2, 1};
      temporalA[i] = a[i]; temporalA[i].r -= 4;
      temporalB[i] = b[i]; temporalB[i].g += 8;
    }
    from = {time, a.data(), 8 * sizeof(OfxRGBAColourF), 0,0,4,2,0,1,{0,0,4,2}};
    to = {time, b.data(), 8 * sizeof(OfxRGBAColourF), 0,0,4,2,2,1,{0,0,4,2}};
    if (geometry) {
      from = {time, a.data(), 12 * sizeof(OfxRGBAColourF), -2,-1,4,3,0,1,{-2,-1,2,2}};
      to = {time, b.data(), 6 * sizeof(OfxRGBAColourF), 1,0,2,3,2,2,{1,0,3,3}};
    }
    values = {{{"SourceFrom", std::strlen("SourceFrom"), -16,32,&from,1,nullptr},
               {"SourceTo", std::strlen("SourceTo"), -24,48,&to,1,nullptr}}};
    refreshMetadata();
  }
};
std::array<float,4> sample(const MondrianOpenFxSourceFrame& view, double cx, double cy,
                          double sx, double sy, bool roi, bool from) {
  if (roi && (cx < (from ? 0 : 2) || cx >= (from ? 2 : 4) || cy < 0 || cy >= 2)) { return {}; }
  const int x = static_cast<int>(std::floor(cx * sx / view.pixelAspectRatio));
  const int y = static_cast<int>(std::floor(cy * sy));
  if (x < view.x || x >= view.x + view.width || y < view.y || y >= view.y + view.height) { return {}; }
  const auto* pixels = static_cast<const OfxRGBAColourF*>(view.pixels);
  const auto& p = pixels[size_t(view.y + view.height - 1 - y) * view.width + (x - view.x)];
  return {p.r,p.g,p.b,p.a};
}
constexpr const char* identifier = "org.mondrian.fixture.transition";
constexpr std::array<uint8_t,16> owner{9,7,5,3};
int create(const char* binary, const char* bundle, Session& session, const MondrianOpenFxFrameInfo& info,
           const std::array<MondrianOpenFxNamedInput,2>& inputs, const std::array<MondrianOpenFxParameter,2>& parameters,
           const MondrianOpenFxInvocationControl* control) {
  return mondrian_openfx_session_create_named(binary,bundle,identifier,1,0,3,owner.data(),
      size_t(info.width) * info.height * sizeof(OfxRGBAColourF),&info,inputs.data(),inputs.size(),
      parameters.data(),parameters.size(),control,nullptr,&session.value);
}
void scenario(const char* binary, const char* bundle, const char* mode, bool geometry, Trace& trace) {
  environment("MONDRIAN_OPENFX_TRANSITION_MODE", mode);
  Inputs data(3.25, geometry);
  MondrianOpenFxFrameInfo info{};
  info.width = info.project_width = geometry ? 5 : 4; info.height = info.project_height = geometry ? 4 : 2;
  info.pixel_aspect_ratio = info.project_pixel_aspect_ratio = 1; info.render_scale[0] = .5; info.render_scale[1] = 1;
  data.refreshMetadata(.5, 1);
  info.frame = data.from.time; info.frame_rate = 30000.0 / 1001; info.first_frame = -8; info.last_frame = 16;
  std::array<MondrianOpenFxParameter,2> parameters{};
  parameters[0].name = "Transition"; parameters[0].kind = 1; parameters[0].value[0] = .25;
  parameters[1].name = "SampleOffset"; parameters[1].kind = 1;
  Provider a, b;
  MondrianOpenFxSourceProvider pa{&a,Provider::fetch,Provider::geometry,nullptr}, pb{&b,Provider::fetch,Provider::geometry,nullptr};
  if (!std::strcmp(mode,"deferred_current")) {
    // Original port facts are available before pixels. Both actual input
    // images are requested later, at independent historical native times.
    for (auto& input : data.values) { input.frames = nullptr; input.frame_count = 0; }
    data.values[0].provider = &pa; data.values[1].provider = &pb;
  }
  Control control; auto abi = control.abi();
  Session session;
  require(create(binary,bundle,session,info,data.values,parameters,&abi) == 0 && session.value, "actual named owner creation");
  require(!a.calls && !b.calls, "creation does not borrow pixels to discover port metadata");
  const auto* retained = session.value;
  auto report = std::make_unique<MondrianOpenFxRenderReport>();
  std::vector<OfxRGBAColourF> output(size_t(info.width) * info.height);
  const auto render = [&](const auto& inputs, void* destination) {
    return mondrian_openfx_session_render_named(session.value,destination,output.size() * sizeof(OfxRGBAColourF),
        &info,inputs.data(),inputs.size(),parameters.data(),parameters.size(),report.get(),&abi,nullptr);
  };
  const auto expectPixels = [&](const MondrianOpenFxSourceFrame& expectedA, const MondrianOpenFxSourceFrame& expectedB, double amount) {
    for (int y = 0; y < info.height; ++y) {
      for (int x = 0; x < info.width; ++x) {
        const double cx = (x + .5) * info.pixel_aspect_ratio / info.render_scale[0], cy = (y + .5) / info.render_scale[1];
        const auto av = sample(expectedA,cx,cy,info.render_scale[0],info.render_scale[1],!std::strcmp(mode,"roi"),true);
        const auto bv = sample(expectedB,cx,cy,info.render_scale[0],info.render_scale[1],!std::strcmp(mode,"roi"),false);
        const auto& pixel = output[size_t(info.height - 1 - y) * info.width + x];
        const std::array<float,4> actual{pixel.r,pixel.g,pixel.b,pixel.a};
        for (size_t lane = 0; lane < actual.size(); ++lane) {
          require(actual[lane] == static_cast<float>(av[lane] + amount * (bv[lane] - av[lane])), "independent complete negative/HDR RGBA and placement");
        }
      }
    }
  };
  if (!geometry && !std::strcmp(mode,"normal")) {
    const auto actions = trace.size();
    Session second;
    require(create(binary,bundle,second,info,data.values,parameters,&abi) == MONDRIAN_OPENFX_HOST_BUSY &&
        !second.value && trace.size() == actions, "second host owner refuses immediately without disturbing first");
    auto invalid = data.values; invalid[1] = invalid[0];
    require(render(invalid,output.data()) == 2 && trace.size() == actions, "duplicate refused before actions");
    invalid = data.values; invalid[1].clip_name = "OtherTo"; invalid[1].clip_name_length = std::strlen("OtherTo");
    require(render(invalid,output.data()) == 2 && trace.size() == actions, "unknown input refused before actions");
    invalid = data.values; invalid[1].last_frame = invalid[1].first_frame - 1;
    require(render(invalid,output.data()) == 2 && trace.size() == actions, "invalid nominal range before actions");
    const auto savedA = data.a, savedB = data.b;
    require(render(data.values,data.a.data() + 4) == 2 && trace.size() == actions &&
        !std::memcmp(savedA.data(),data.a.data(),sizeof(savedA)) && !std::memcmp(savedB.data(),data.b.data(),sizeof(savedB)), "partial output overlap refused before mutation/actions");
    control.stop = true;
    require(render(data.values,output.data()) == 6 && trace.size() == actions, "original stop before actions");
    control.stop = false;
    const double saved = parameters[0].value[0]; parameters[0].value[0] = 1.25;
    require(render(data.values,output.data()) == 2 && trace.size() == actions, "invalid host progress before actions");
    parameters[0].value[0] = saved;
    require(mondrian_openfx_session_render(session.value,data.a.data(),output.data(),output.size() * sizeof(OfxRGBAColourF),
        &info,parameters.data(),parameters.size(),report.get(),&abi,nullptr) == 2 && trace.size() == actions, "legacy render cannot borrow named owner");
  }
  if (geometry) {
    control.allow = false;
    require(render(data.values,output.data()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_MEMORY_REFUSED &&
        report->required_transient_bytes > 0, "full union backing requires original memory grant");
    control.allow = true;
  }
  const std::array<double,5> amounts{0.0,.25,.5,.75,1.0};
  for (double amount : amounts) {
    parameters[0].value[0] = amount;
    auto inputs = data.values;
    auto expectedA = data.from, expectedB = data.to;
    if (!std::strcmp(mode,"temporal") || !std::strcmp(mode,"deferred_current")) {
      parameters[1].value[0] = .5;
      a.frame = expectedA; a.frame.pixels = data.temporalA.data(); a.expected = info.frame + .5;
      b.frame = expectedB; b.frame.pixels = data.temporalB.data(); b.expected = info.frame - .5;
      expectedA = a.frame; expectedB = b.frame;
      inputs[0].provider = &pa; inputs[1].provider = &pb;
    }
    std::swap(inputs[0], inputs[1]); // Array order cannot rename either input.
    require(render(inputs,output.data()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME && report->output_alpha == 0,
        "actual two-input frame publication after refusal/rebind");
    expectPixels(expectedA,expectedB,amount);
    require(session.value == retained, "one retained native owner");
  }
  if (!std::strcmp(mode,"temporal") || !std::strcmp(mode,"deferred_current")) { require(a.calls == amounts.size() && b.calls == amounts.size() && !a.wrongTime && !b.wrongTime, "independent actual temporal providers"); }
  if (!geometry && !std::strcmp(mode,"normal")) {
    auto labels = data.values;
    const double infinity = std::numeric_limits<double>::infinity();
    for (const auto& range : {std::array<double, 2>{-11, 17}, {-infinity, infinity}, {3, 9}}) {
      labels[1].first_frame = range[0]; labels[1].last_frame = range[1];
      require(render(labels,output.data()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME &&
          session.value == retained, "Transition nominal range updates keep the original owner");
      expectPixels(data.from,data.to,parameters[0].value[0]);
    }
    require(render(data.values,output.data()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,
        "original Transition nominal range recovers on the same owner");
    expectPixels(data.from,data.to,parameters[0].value[0]);
    // Changing an input's domain at the same authored time must invalidate a
    // plugin's cached Clip metadata even when output/parameter shape is stable.
    --data.from.x; --data.from.rod.x1; --data.from.rod.x2;
    data.refreshMetadata(info.render_scale[0], info.render_scale[1]);
    parameters[0].value[0] = .5;
    const auto savedOutput = output;
    const auto actions = trace.size();
    parameters[1].name = "UnknownOffset";
    require(render(data.values,output.data()) == 4 && trace.size() == actions &&
        !std::memcmp(output.data(),savedOutput.data(),output.size() * sizeof(OfxRGBAColourF)),
        "rejected snapshot publishes no pixels or Clip notifications");
    parameters[1].name = "SampleOffset";
    require(render(data.values,output.data()) == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,
        "same-time input geometry edit reaches Clip change notifications");
    expectPixels(data.from,data.to,parameters[0].value[0]);
  }
}

struct Description {
  unsigned count = 0;
  bool progress = false, offset = false;
  static int parameter(void* raw, const MondrianOpenFxParameterInfo* info) {
    auto& value = *static_cast<Description*>(raw);
    if (!info || !info->name || !info->label) { return 1; }
    ++value.count;
    const std::string name(info->name,info->name_length);
    if (name == "Transition") {
      value.progress = info->kind == 1 && info->double_type == 0 &&
          info->minimum[0] == 0 && info->maximum[0] == 1 &&
          std::string(info->label,info->label_length) == "Transition";
    } else if (name == "SampleOffset") { value.offset = info->kind == 1; }
    else { return 1; }
    return 0;
  }
};

void describeTransition(const char* binary, const char* bundle) {
  // Static declaration admission must not fabricate pixels, dimensions or PAR
  // to make an otherwise valid description look like an active render.
  for (const char* mode : {"normal","single_par","optional_extra","missing_from","missing_to",
                          "missing_output","missing_parameter","tuple_parameter","required_extra"}) {
    environment("MONDRIAN_OPENFX_TRANSITION_MODE",mode);
    Description result;
    std::array<char,1024> label{}; size_t length = 0;
    auto notices = std::make_unique<MondrianOpenFxDescribeNotices>();
    const int status = mondrian_openfx_describe(binary,bundle,identifier,1,0,3,
        label.data(),label.size(),&length,Description::parameter,&result,notices.get());
    const bool valid = !std::strcmp(mode,"normal") || !std::strcmp(mode,"single_par") ||
        !std::strcmp(mode,"optional_extra");
    if (valid) {
      require(status == 0 && result.count == 2 && result.progress && result.offset &&
          std::string(label.data(),length) == "Transition input probe" && notices->complete && !notices->fatal,
          "actual Transition metadata without current images or per-frame PAR assumptions");
    } else {
      require(status == 7 && result.count == 0 && length == 0,
          "invalid Transition clip or mandated parameter declarations refuse before metadata publication");
    }
  }
  environment("MONDRIAN_OPENFX_TRANSITION_MODE",nullptr);
}
}
int main(int argc, char** argv) {
  try {
    require(argc == 3, "fixture binary and bundle required");
    Trace trace;
    {
      Inputs data(3.25,false); MondrianOpenFxFrameInfo info{};
      info.width = info.project_width = 4; info.height = info.project_height = 2;
      info.pixel_aspect_ratio = info.project_pixel_aspect_ratio = info.render_scale[0] = info.render_scale[1] = 1;
      info.frame = data.from.time; info.frame_rate = 48; info.first_frame = -8; info.last_frame = 16;
      std::array<MondrianOpenFxParameter,2> parameters{};
      parameters[0].name="Transition"; parameters[0].kind=1; parameters[0].value[0]=.5;
      parameters[1].name="SampleOffset"; parameters[1].kind=1;
      Session session;
      require(mondrian_openfx_session_create(argv[1],argv[2],identifier,1,0,3,owner.data(),data.a.data(),
          data.from.bytes,&info,parameters.data(),parameters.size(),nullptr,&session.value) == 2 && !session.value && !trace.size(),
          "legacy create does not advertise named context");
      auto invalid=data.values; invalid[1]=invalid[0];
      require(create(argv[1],argv[2],session,info,invalid,parameters,nullptr) == 2 && !session.value && !trace.size(), "duplicate create before foreign load");
      invalid=data.values; invalid[1].clip_name="Unmapped"; invalid[1].clip_name_length=std::strlen("Unmapped");
      require(create(argv[1],argv[2],session,info,invalid,parameters,nullptr) == 2 && !session.value && !trace.size(), "unknown create before foreign load");
      require(mondrian_openfx_session_create_named(argv[1],argv[2],identifier,1,0,3,owner.data(),data.from.bytes,&info,
          data.values.data(),1,parameters.data(),parameters.size(),nullptr,nullptr,&session.value) == 2 && !session.value && !trace.size(), "missing create input before foreign load");
    }
    describeTransition(argv[1],argv[2]);
    scenario(argv[1],argv[2],"normal",false,trace);
    scenario(argv[1],argv[2],"roi",false,trace);
    scenario(argv[1],argv[2],"temporal",false,trace);
    scenario(argv[1],argv[2],"deferred_current",true,trace);
    scenario(argv[1],argv[2],"normal",true,trace);
    for (const char* mode : {"components","depth","par","premult","continuous","missing_parameter","tuple_parameter","required_extra","single_par"}) {
      environment("MONDRIAN_OPENFX_TRANSITION_MODE",mode);
      Inputs data(3.25,true); MondrianOpenFxFrameInfo info{};
      info.width = info.project_width = 5; info.height = info.project_height = 4;
      info.pixel_aspect_ratio = info.project_pixel_aspect_ratio = info.render_scale[0] = info.render_scale[1] = 1;
      info.frame = data.from.time; info.frame_rate = 48; info.first_frame = -8; info.last_frame = 16;
      std::array<MondrianOpenFxParameter,2> parameters{};
      parameters[0].name="Transition"; parameters[0].kind=1; parameters[0].value[0]=.5;
      parameters[1].name="SampleOffset"; parameters[1].kind=1;
      Session session; const int status = create(argv[1],argv[2],session,info,data.values,parameters,nullptr);
      if (!std::strcmp(mode,"missing_parameter") || !std::strcmp(mode,"tuple_parameter") || !std::strcmp(mode,"required_extra") || !std::strcmp(mode,"single_par")) {
        require(status == 7 && !session.value, "invalid descriptor/capability refused");
      } else {
        require(status == 0 && session.value, "valid preference-test owner");
        auto report = std::make_unique<MondrianOpenFxRenderReport>(); std::array<OfxRGBAColourF,20> output{};
        require(mondrian_openfx_session_render_named(session.value,output.data(),sizeof(output),&info,data.values.data(),data.values.size(),
            parameters.data(),parameters.size(),report.get(),nullptr,nullptr) != 0 && report->completion == MONDRIAN_OPENFX_RENDER_UNSET,
            "Transition cannot renegotiate pixel preferences");
      }
    }
    std::puts("TransitionExecution PASS: same-owner named input RGBA/PAR/ROI/temporal processing, host parameter, atomic refusals/stop/memory and preference constraints; no Product graph qualification");
    return 0;
  } catch (const std::exception& error) { std::fprintf(stderr,"TransitionExecution FAILED: %s\n",error.what()); return 1; }
}
