// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "parametric_background.h"

#ifdef _WIN32
#include <windows.h>
#include <GL/gl.h>
#elif defined(__APPLE__)
#define GL_SILENCE_DEPRECATION
#include <OpenGL/OpenGL.h>
#include <OpenGL/gl.h>
#else
#include <EGL/egl.h>
#include <GL/gl.h>
#endif

#include <algorithm>
#include <array>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <thread>
#include <vector>

namespace {
using MondrianOpenFx::LegacyGlSurface;
constexpr std::array<double, 4> axes{-2.0, -1.0, 6.0, 7.0};

auto currentContext() {
#ifdef _WIN32
  return wglGetCurrentContext();
#elif defined(__APPLE__)
  return CGLGetCurrentContext();
#else
  return eglGetCurrentContext();
#endif
}

void require(bool success, const char* description) {
  if (success) return;
  std::fprintf(stderr, "%s\n", description);
  std::exit(1);
}

bool paint(void*) {
  // The lower/upper and left/right edges land exactly on pixel boundaries.
  glColor4ub(255, 0, 128, 255);
  glBegin(GL_QUADS);
  glVertex2d(-2, 3);
  glVertex2d(2, 3);
  glVertex2d(2, 7);
  glVertex2d(-2, 7);
  glEnd();
  glPixelStorei(GL_PACK_ROW_LENGTH, 32);
  glPixelStorei(GL_PACK_SKIP_ROWS, 3);
  return glGetError() == GL_NO_ERROR;
}

void checkRectangle(const std::vector<std::uint8_t>& bytes, unsigned width, unsigned height,
                    const std::array<unsigned, 4>& bounds) {
  const auto [left, top, right, bottom] = bounds;
  const std::array<std::uint8_t, 4> painted{255, 0, 128, 255};
  const std::array<std::uint8_t, 4> clear{};
  require(bytes.size() == width * height * 4, "RGBA storage extent");
  for (unsigned y = 0; y < height; ++y) {
    for (unsigned x = 0; x < width; ++x) {
      const auto& expected = left <= x && x < right && top <= y && y < bottom ? painted : clear;
      require(std::equal(expected.begin(), expected.end(), bytes.data() + (y * width + x) * 4),
              "projected coverage, row orientation, or pixel pack state");
    }
  }
}

void checkPixels(const std::vector<std::uint8_t>& bytes, unsigned width, unsigned height) {
  checkRectangle(bytes, width, height, {0, 0, width / 2, height / 2});
}

bool nestedDraw(void* previous) {
  require(currentContext() && currentContext() != previous, "nested draw has its own context");
  return paint(nullptr);
}

bool drawAfterNested(void* instance) {
  const auto previous = currentContext();
  auto& inner = *static_cast<LegacyGlSurface*>(instance);
  std::vector<std::uint8_t> bytes(4 * 4 * 4);
  require(inner.draw(4, 4, axes, bytes.data(), bytes.size(), nestedDraw,
                     reinterpret_cast<void*>(previous)), "nested context must draw");
  checkPixels(bytes, 4, 4);
  require(currentContext() == previous, "nested draw restored its caller's context");
  return paint(nullptr);
}

struct BackgroundFacts {
  int described = 0;
  int created = 0;
  int drawn = 0;
  int destroyed = 0;
  bool refuseDescribeMemory = false;
  bool refuseCreateMemory = false;
  bool refuseDrawMemory = false;
  const void* descriptor = nullptr;
  const void* instance = nullptr;
  GLuint texture = 0;
  decltype(currentContext()) context = nullptr;
} facts;

OfxStatus background(const char* action, const void* handle, OfxPropertySetHandle in,
                     OfxPropertySetHandle) {
  if (std::strcmp(action, kOfxActionDescribe) == 0) {
    require(currentContext() != nullptr, "Describe has the owned compatibility context");
    ++facts.described;
    require(!facts.descriptor || facts.descriptor == handle, "Describe retry keeps its descriptor");
    facts.descriptor = handle;
    return facts.refuseDescribeMemory ? kOfxStatErrMemory : kOfxStatOK;
  }
  const auto* inter = static_cast<const OfxInteractSuiteV1*>(OFX::Host::Interact::GetSuite(1));
  const auto* prop = static_cast<const OfxPropertySuiteV1*>(OFX::Host::Property::GetSuite(1));
  auto native = static_cast<OfxInteractHandle>(const_cast<void*>(handle));
  OfxPropertySetHandle props = nullptr;
  void* effect = nullptr;
  require(inter->interactGetPropertySet(native, &props) == kOfxStatOK &&
          prop->propGetPointer(props, kOfxPropEffectInstance, 0, &effect) == kOfxStatOK && effect == &facts,
          "Interact sees the original effect");
  if (std::strcmp(action, kOfxActionCreateInstance) == 0) {
    ++facts.created;
    require(!facts.instance || facts.instance == handle, "Create retry keeps its instance");
    facts.instance = handle;
    if (facts.refuseCreateMemory) return kOfxStatErrMemory;
    facts.context = currentContext();
    glGenTextures(1, &facts.texture);
    glBindTexture(GL_TEXTURE_2D, facts.texture);
    glBindTexture(GL_TEXTURE_2D, 0);
    return facts.context && facts.texture ? kOfxStatOK : kOfxStatFailed;
  }
  require(currentContext() == facts.context && glIsTexture(facts.texture),
          "Interact retained its Create context and resource");
  if (std::strcmp(action, kOfxActionDestroyInstance) == 0) {
    ++facts.destroyed;
    glDeleteTextures(1, &facts.texture);
    return kOfxStatOK;
  }
  require(std::strcmp(action, kOfxInteractActionDraw) == 0, "unexpected background input");
  double time = 0, scale[2]{};
  require(in && prop->propGetDouble(in, kOfxPropTime, 0, &time) == kOfxStatOK &&
          time == 3.25 &&
          prop->propGetDoubleN(in, kOfxInteractPropPixelScale, 2, scale) == kOfxStatOK &&
          scale[0] == 1.0 && scale[1] == 8.0 / 6.0,
          "parameter units per pixel and effect time");
  ++facts.drawn;
  require(inter->interactSwapBuffers(native) == kOfxStatOK &&
          inter->interactRedraw(native) == kOfxStatOK, "offscreen Interact services");
  if (facts.refuseDrawMemory) return kOfxStatErrMemory;
  return paint(nullptr) ? kOfxStatOK : kOfxStatFailed;
}
}

int main() {
  const auto previous = currentContext();
#ifdef _WIN32
  {
    using namespace std::chrono_literals;
    using Preparation = LegacyGlSurface::Preparation;
    LegacyGlSurface prepared(LegacyGlSurface::Backing::Invocation);
    const auto deadline = std::chrono::steady_clock::now() + 5s;
    auto status = prepared.prepare();
    while (status == Preparation::Pending && std::chrono::steady_clock::now() < deadline) {
      std::this_thread::sleep_for(2ms);
      status = prepared.prepare();
    }
    require(status == Preparation::Ready, "deferred WGL preparation completed");
    bool wrongThreadDrew = false;
    std::thread other([&] { wrongThreadDrew = prepared.withCurrent(paint, nullptr); });
    other.join();
    require(!wrongThreadDrew, "prepared WGL surface still requires its owner thread");
    std::vector<std::uint8_t> pixels(8 * 6 * 4);
    require(prepared.draw(8, 6, axes, pixels.data(), pixels.size(), paint, nullptr),
            "owner thread draws on asynchronously prepared backing");
    checkPixels(pixels, 8, 6);
    require(currentContext() == previous, "prepared Draw restores the caller's context");

    LegacyGlSurface abandoned(LegacyGlSurface::Backing::Invocation);
    require(abandoned.prepare() != Preparation::Unavailable, "second WGL preparation starts");
    // Neither adopt the second context nor enter any plugin callback before destruction.
  }
  require(currentContext() == previous, "abandoned preparation restores the caller's context");
#endif
  LegacyGlSurface surface;
  {
    LegacyGlSurface inner;
    std::vector<std::uint8_t> bytes(8 * 6 * 4);
    require(surface.draw(8, 6, axes, bytes.data(), bytes.size(), drawAfterNested, &inner),
            "compatibility context and pixel transfer");
    checkPixels(bytes, 8, 6);
  }
  require(currentContext() == previous, "draw restored the original context");
  std::vector<std::uint8_t> bytes(12 * 4 * 4, 0xff);
  const auto refuse = [](void*) {
    glEnable(0); // A failing Draw can leave a GL error queued in this context.
    return false;
  };
  require(!surface.draw(12, 4, axes, bytes.data(), bytes.size(), refuse, nullptr),
          "failed callback must not publish pixels");
  require(std::all_of(bytes.begin(), bytes.end(), [](auto byte) { return byte == 0xff; }),
          "failed callback touched caller storage");
  require(surface.draw(12, 4, axes, bytes.data(), bytes.size(), paint, nullptr),
          "surface must draw again after callback refusal and resize");
  checkPixels(bytes, 12, 4);
  require(currentContext() == previous, "resize restored the original context");
  const auto paintWithRejectedCommand = [](void*) {
    if (!paint(nullptr)) return false;
    glLineWidth(0.f); // Ignored by GL, but leaves GL_INVALID_VALUE pending.
    return true;
  };
  require(surface.draw(12, 4, axes, bytes.data(), bytes.size(), paintWithRejectedCommand, nullptr),
          "successful Draw with a rejected GL command must allow independent host readback");
  checkPixels(bytes, 12, 4);
  require(currentContext() == previous, "successful Draw restored the original context");

  // Rotate the upper-left canonical quadrant by 90 degrees and shift it right.
  const LegacyGlSurface::ClipProjection rotated{0, -0.25, 1.25, 0.25, 0, -0.5};
  require(surface.drawProjected(12, 4, rotated, bytes.data(), bytes.size(), paint, nullptr),
          "rotated and translated canonical overlay");
  checkRectangle(bytes, 12, 4, {3, 2, 9, 4});
  // A mirrored placement is still invertible and uses the same top-down raster.
  const LegacyGlSurface::ClipProjection reflected{-0.25, 0, 0.5, 0, 0.25, -0.75};
  require(surface.drawProjected(12, 4, reflected, bytes.data(), bytes.size(), paint, nullptr),
          "mirrored canonical overlay");
  checkRectangle(bytes, 12, 4, {6, 0, 12, 2});
  // A translated overlay can cross the viewport edge without painting outside it.
  const LegacyGlSurface::ClipProjection clipped{0, -0.25, 2.25, 0.25, 0, -0.5};
  require(surface.drawProjected(12, 4, clipped, bytes.data(), bytes.size(), paint, nullptr),
          "partly clipped canonical overlay");
  checkRectangle(bytes, 12, 4, {9, 2, 12, 4});
  std::fill(bytes.begin(), bytes.end(), 0xff);
  const LegacyGlSurface::ClipProjection singular{1, 0, 0, 1, 0, 0};
  require(!surface.drawProjected(12, 4, singular, bytes.data(), bytes.size(), paint, nullptr),
          "collapsed canonical projection is rejected");
  require(std::all_of(bytes.begin(), bytes.end(), [](auto byte) { return byte == 0xff; }),
          "invalid projection touched caller storage");
  require(currentContext() == previous, "affine draw and refusal restore the caller context");
  {
    MondrianOpenFx::ParametricBackground interact(background,
        reinterpret_cast<OfxImageEffectHandle>(&facts));
    const MondrianOpenFx::ParametricBackgroundView view{axes, 8, 6, 3.25, {1, 1}};
    bytes.assign(view.width * view.height * 4, 0xff);
    const auto expectMemoryRefusal = [&](const char* phase) {
      bool redraw = true;
      require(interact.draw(view, bytes.data(), bytes.size(), redraw) == kOfxStatErrMemory && !redraw, phase);
      require(std::all_of(bytes.begin(), bytes.end(), [](auto byte) { return byte == 0xff; }),
              "memory refusal must not publish pixels");
      require(currentContext() == previous, "memory refusal restores the original context");
    };
    facts.refuseDescribeMemory = true;
    expectMemoryRefusal("OFX background reports Describe memory refusal");
    require(facts.created == 0 && facts.drawn == 0 && facts.destroyed == 0, "Describe refusal stops the action");
    facts.refuseDescribeMemory = false;
    facts.refuseCreateMemory = true;
    expectMemoryRefusal("OFX background reports Create memory refusal");
    require(facts.drawn == 0 && facts.destroyed == 0, "Create refusal stops the action");
    facts.refuseCreateMemory = false;
    facts.refuseDrawMemory = true;
    expectMemoryRefusal("OFX background reports Draw memory refusal");
    facts.refuseDrawMemory = false;
    bool redraw = false;
    for (int i = 0; i != 2; ++i) {
      redraw = false;
      require(interact.draw(view, bytes.data(), bytes.size(), redraw) == kOfxStatOK && redraw,
              "OFX background Draw");
      checkPixels(bytes, view.width, view.height);
      require(currentContext() == previous, "background restored the original context");
    }
    require(facts.described == 2 && facts.created == 2 && facts.drawn == 3 && facts.destroyed == 0,
            "Describe and Create are independent of repeated Draw");
  }
  require(facts.destroyed == 1 && currentContext() == previous, "background teardown and context restore");
  std::puts("Offscreen OpenGL surface and OFX background Interact passed");
}
