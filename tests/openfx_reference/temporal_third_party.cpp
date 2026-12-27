// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
// Supervised, actual product C ABI with the published OpenFX-Misc TimeBlur 1.0.
// This finite native control does not qualify Timeline/Preview/Export or RT.
#include "render.h"
#include "ofxCore.h"
#include "ofxPixels.h"
#include "thread_suite.h"
#include <algorithm>
#include <array>
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstring>
#include <condition_variable>
#include <memory>
#include <mutex>
#include <stdexcept>
#include <thread>
#include <vector>

namespace {
void require(bool value, const char* message) {
  if (!value) { throw std::runtime_error(message); }
}
struct CallbackBatch {
  MondrianOpenFx::ThreadSuite& suite;
  unsigned width;
  std::thread::id caller = std::this_thread::get_id();
  std::mutex lock;
  std::condition_variable ready;
  unsigned seen = 0;
  bool valid = true;
};
void noopCallback(unsigned, unsigned, void*) {}
void checkCallback(unsigned index, unsigned width, void* context) {
  auto& batch = *static_cast<CallbackBatch*>(context);
  unsigned reported = 0;
  const bool identity = width == batch.width && index < width &&
      std::this_thread::get_id() != batch.caller &&
      batch.suite.index(&reported) == kOfxStatOK && reported == index &&
      batch.suite.isSpawned() &&
      batch.suite.run(noopCallback, 1, nullptr) == kOfxStatErrExists;
  std::unique_lock<std::mutex> lock(batch.lock);
  if (!identity || (batch.seen & (1U << index))) {
    batch.valid = false;
    batch.ready.notify_all();
    return;
  }
  batch.seen |= 1U << index;
  batch.ready.notify_all();
  const auto complete = [&] { return !batch.valid || batch.seen == (1U << width) - 1; };
  if (!batch.ready.wait_for(lock, std::chrono::seconds(5), complete)) {
    batch.valid = false;
    batch.ready.notify_all();
  }
}
void qualifyCallbackPool(unsigned grant) {
  MondrianOpenFx::ThreadSuite suite(grant);
  unsigned reported = 0;
  require(suite.numCPUs(&reported) == kOfxStatOK && reported == grant,
          "reported callback capacity belongs to the instance");
  for (const unsigned requested : {1U, grant + 1, 2U, grant, 1U}) {
    CallbackBatch batch{suite, std::min(grant, requested)};
    require(suite.run(checkCallback, requested, &batch) == kOfxStatOK &&
                batch.valid && batch.seen == (1U << batch.width) - 1,
            "each granted callback joins the same batch exactly once");
  }
  require(suite.exchangeActionWidth(grant + 1) == 0, "an action cannot enlarge the existing pool");
  unsigned previous = grant;
  for (const unsigned width : {1U, grant, 1U, grant}) {
    require(suite.exchangeActionWidth(width) == previous &&
                suite.numCPUs(&reported) == kOfxStatOK && reported == width,
            "the current action advertises exactly its own width");
    CallbackBatch batch{suite, width};
    require(suite.run(checkCallback, grant + 1, &batch) == kOfxStatOK &&
                batch.valid && batch.seen == (1U << width) - 1,
            "the resident pool obeys each action's smaller or larger grant");
    previous = width;
  }
}
using Pixels = std::vector<OfxRGBAColourF>;
Pixels sourcePixels(double time, float seed, size_t count) {
  Pixels result(count);
  for (size_t i = 0; i < result.size(); ++i) {
    const float base = float(i % 16) / 16;
    result[i] = {base + float(time) + seed, -base - 2 * float(time) - seed,
                 4 * base + float(time * time) + seed, 1};
  }
  return result;
}
struct Sources {
  const size_t count;
  const double first, last;
  const int width, height;
  std::array<double, 8> times{};
  std::array<Pixels, 8> pixels;
  mutable std::atomic<unsigned> fetched{0};
  Sources(double time, float seed, size_t divisions, double begin, double end,
          int width, int height)
      : count(divisions), first(begin), last(end), width(width), height(height) {
    for (size_t i = 0; i < count; ++i) {
      times[i] = time - .5 + double(i) / divisions;
      pixels[i] = sourcePixels(times[i], seed, size_t(width) * size_t(height));
    }
  }
  bool hasImage(double time) const noexcept { return time >= first && time <= last; }

  static int fetch(const void* context, double time, int, int, MondrianOpenFxSourceFrame* output,
                   size_t* index) noexcept {
    const auto& self = *static_cast<const Sources*>(context);
    if (!self.hasImage(time)) { return kOfxStatFailed; }
    for (size_t i = 0; i < self.count; ++i) {
      if (time != self.times[i]) { continue; }
      *output = {time, self.pixels[i].data(), self.pixels[i].size() * sizeof(OfxRGBAColourF),
                 0, 0, self.width, self.height, 0, 1,
                 {0, 0, self.width, self.height},
                 {0, 0, static_cast<double>(self.width), static_cast<double>(self.height)}};
      *index = i + 1;
      self.fetched.fetch_or(1u << i);
      return kOfxStatOK;
    }
    return kOfxStatFailed;
  }
  static int geometry(const void* context, double time, MondrianOpenFxSourceGeometry* output) noexcept {
    const auto& self = *static_cast<const Sources*>(context);
    for (size_t i = 0; i < self.count; ++i) {
      if (time != self.times[i]) { continue; }
      *output = self.hasImage(time)
          ? MondrianOpenFxSourceGeometry{time, 0, 0, self.width, self.height, 1,
                                         {0, 0, static_cast<double>(self.width),
                                          static_cast<double>(self.height)}}
          : MondrianOpenFxSourceGeometry{time, 0, 0, 0, 0, 1, {0, 0, 0, 0}};
      return kOfxStatOK;
    }
    return kOfxStatFailed;
  }
};
struct Description {
  unsigned division = 0, shutter = 0, offset = 0;
  static int observe(void* context, const MondrianOpenFxParameterInfo* parameter) {
    auto& self = *static_cast<Description*>(context);
    if (std::strcmp(parameter->name, "division") == 0 && parameter->kind == 3) { ++self.division; }
    if (std::strcmp(parameter->name, "shutter") == 0 && parameter->kind == 1) { ++self.shutter; }
    if (std::strcmp(parameter->name, "shutterOffset") == 0 && parameter->kind == 4) { ++self.offset; }
    return 0;
  }
};
struct Session {
  MondrianOpenFxSession* value = nullptr;
  ~Session() { if (value) { mondrian_openfx_session_destroy(value); } }
};
}

int main(int argc, char** argv) {
  try {
    require(argc == 3 || argc == 4 ||
                (argc == 5 && std::strcmp(argv[4], "--hd") == 0),
            "usage: TemporalThirdParty <Misc binary> <Misc bundle> [workers [--hd]]");
    unsigned callbackWorkers = 1;
    if (argc >= 4) {
      const auto input = argv[3];
      require(std::strlen(input) == 1 && input[0] >= '1' &&
                  unsigned(input[0] - '0') <= MondrianOpenFx::ThreadSuite::maxWorkers,
              "valid callback grant");
      callbackWorkers = unsigned(input[0] - '0');
    }
    const bool measureHd = argc == 5;
    const int width = measureHd ? 1280 : 3;
    const int height = measureHd ? 720 : 2;
    const size_t pixelCount = size_t(width) * size_t(height);
    const size_t pixelBytes = pixelCount * sizeof(OfxRGBAColourF);
    qualifyCallbackPool(callbackWorkers);
    const char* identifier = "net.sf.openfx.TimeBlur";
    Description description;
    auto notices = std::make_unique<MondrianOpenFxDescribeNotices>();
    char label[256]{};
    size_t length = 0;
    require(mondrian_openfx_describe(argv[1], argv[2], identifier, 1, 0, 0,
        label, sizeof(label), &length, Description::observe, &description, notices.get()) == 0,
        "admit actual published TimeBlur descriptor");
    require(std::strcmp(label, "TimeBlurOFX") == 0 && description.division == 1 &&
        description.shutter == 1 && description.offset == 1, "exact external parameter kinds");
    std::array<MondrianOpenFxParameter, 3> parameters{};
    parameters[0].name = "division"; parameters[0].kind = 3; parameters[0].value[0] = 4;
    parameters[1].name = "shutter"; parameters[1].kind = 1; parameters[1].value[0] = 1;
    parameters[2].name = "shutterOffset"; parameters[2].kind = 4; parameters[2].value[0] = 0;
    MondrianOpenFxFrameInfo info{};
    info.width = info.project_width = width;
    info.height = info.project_height = height;
    info.pixel_aspect_ratio = info.project_pixel_aspect_ratio = 1;
    info.render_scale[0] = info.render_scale[1] = 1;
    info.frame = 2; info.frame_rate = 24; info.first_frame = 0; info.last_frame = 10;
    Pixels current = sourcePixels(2, 0, pixelCount), output(pixelCount);
    const std::array<uint8_t, 16> identity{9, 8, 7, 6};
    const MondrianOpenFxSessionOptions options{0, 0, 0, 0, MONDRIAN_OPENFX_RENDER_CPU,
                                               callbackWorkers};
    struct SuiteGrant {
      mutable std::atomic<size_t> peak{0};
      static bool acquire(const void* context, size_t total) noexcept {
        auto& peak = static_cast<const SuiteGrant*>(context)->peak;
        auto previous = peak.load(std::memory_order_relaxed);
        while (previous < total && !peak.compare_exchange_weak(previous, total, std::memory_order_relaxed)) {}
        return true;
      }
    } suite;
    MondrianOpenFxInvocationControl control{};
    control.context = &suite;
    control.acquire_suite_memory = SuiteGrant::acquire;
    Session session;
    require(mondrian_openfx_session_create(argv[1], argv[2], identifier, 1, 0, 0,
        identity.data(), current.data(), pixelBytes, &info, parameters.data(),
        int(parameters.size()), &options, &session.value, &control) == 0 && session.value,
        "create actual temporal owner");
    const auto creationPeak = suite.peak.load(std::memory_order_relaxed);
    info.callback_workers = callbackWorkers + 1;
    auto refused = std::make_unique<MondrianOpenFxRenderReport>();
    const auto untouched = output;
    require(mondrian_openfx_session_render_resolved(session.value, current.data(), output.data(),
        pixelBytes, &info, parameters.data(), int(parameters.size()), refused.get(),
        nullptr, nullptr, nullptr, 0, nullptr) == 2 &&
        std::memcmp(output.data(), untouched.data(), pixelBytes) == 0,
        "refuse excess callback width before changing the frame");
    const auto owner = session.value;
    // Unit centered shutter excludes its end. Divisions8 also exercises the
    // plugin's multi-pass ImageMemory accumulator. Independent moment literals.
    struct Case {
      double frame;
      size_t divisions;
      unsigned fetched;
      float coverage, mean, squareMean;
      double firstAvailable = 0;
    };
    const std::array<Case, 7> cases{{
      {2, 4, 0b1011, 1, 1.875f, 3.59375f},
      {3, 8, 0b11101111, 1, 2.9375f, 8.7109375f},
      {2, 4, 0b1011, 1, 1.875f, 3.59375f},
      {2, 1, 1, 1, 1.5f, 2.25f},
      // The producer explicitly has no image outside [0,10].
      {0, 4, 0b1000, .5f, .0625f, .015625f},
      {10, 4, 0b0011, .75f, 7.3125f, 71.328125f},
      // The same nominal FrameRange may also have valid negative samples.
      {0, 4, 0b1011, 1, -.125f, .09375f, -.5},
    }};
    for (size_t pass = 0; pass < cases.size(); ++pass) {
      const auto& test = cases[pass];
      info.frame = test.frame;
      info.callback_workers = pass == 2 ? 1 : callbackWorkers;
      const float seed = float(pass) / 4;
      parameters[0].value[0] = double(test.divisions);
      current = sourcePixels(info.frame, seed, pixelCount);
      const auto original = current;
      Sources sources(info.frame, seed, test.divisions, test.firstAvailable, 10, width, height);
      const MondrianOpenFxSourceProvider provider{&sources, Sources::fetch, Sources::geometry, nullptr};
      auto report = std::make_unique<MondrianOpenFxRenderReport>();
      const auto start = std::chrono::steady_clock::now();
      const int status = mondrian_openfx_session_render_resolved(session.value,
          current.data(), output.data(), pixelBytes, &info, parameters.data(),
          int(parameters.size()), report.get(), &control, nullptr, nullptr, 0, &provider);
      if (measureHd) {
        const auto elapsed = std::chrono::steady_clock::now() - start;
        std::printf("TimeBlur native case %zu, %zu samples, %lld us\n", pass, test.divisions,
            static_cast<long long>(
                std::chrono::duration_cast<std::chrono::microseconds>(elapsed).count()));
      }
      if (status != 0) { std::fprintf(stderr, "TimeBlur pass %zu native status %d\n", pass, status); }
      require(status == 0 && report->completion == MONDRIAN_OPENFX_RENDER_FRAME,
          "actual TimeBlur processing succeeds");
      require(report->retained_suite_memory_bytes <= suite.peak.load(std::memory_order_relaxed),
          "settled suite backing stays inside the admitted grant");
      require(session.value == owner && std::memcmp(current.data(), original.data(), pixelBytes) == 0,
          "same native owner and immutable current input");
      require(sources.fetched.load() == test.fetched, "exact fractional historical/future sources");
      for (size_t i = 0; i < output.size(); ++i) {
        const float base = float(i % 16) / 16;
        const float weight = test.coverage;
        const OfxRGBAColourF expected{weight * base + test.mean + weight * seed,
                                     -weight * base - 2 * test.mean - weight * seed,
                                     4 * weight * base + test.squareMean + weight * seed, weight};
        require(std::memcmp(&output[i], &expected, sizeof(expected)) == 0, "independent full Float32 RGBA oracle");
      }
    }
    require(suite.peak.load(std::memory_order_relaxed) > creationPeak,
        "actual TimeBlur accumulator must request native memory during Render");
    std::puts("TemporalThirdParty PASS: TimeBlur1.0 exact fractional RGBA, transparent absence, available out-of-range Source, accumulator and temporal Identity on the same owner");
    return 0;
  } catch (const std::exception& error) {
    std::fprintf(stderr, "TemporalThirdParty FAILED: %s\n", error.what());
    return 1;
  }
}
