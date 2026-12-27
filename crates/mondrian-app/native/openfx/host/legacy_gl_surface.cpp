// Copyright Mondrian contributors.
// SPDX-License-Identifier: BSD-3-Clause
#include "legacy_gl_surface.h"

#include <algorithm>
#include <cassert>
#include <cmath>
#include <limits>
#include <thread>

#ifdef _WIN32
#include <chrono>
#include <future>
#include <windows.h>
#include <GL/gl.h>
#include "wgl_offscreen_context.h"
#elif defined(__APPLE__)
#define GL_SILENCE_DEPRECATION
#include <OpenGL/OpenGL.h>
#include <OpenGL/gl.h>
#include <dlfcn.h>
#else
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GL/gl.h>
#include <dlfcn.h>
#endif

#ifndef APIENTRY
#define APIENTRY
#endif

namespace MondrianOpenFx {
namespace {
using Proc = void (*)();

#if !defined(_WIN32) && !defined(__APPLE__)
// EGL displays are shared by the driver, even when several contexts request
// them separately. Only the worker's process lifetime terminates the display.
struct EglDriver {
  void* library = dlopen("libEGL.so.1", RTLD_NOW | RTLD_LOCAL);
  void* glLibrary = dlopen("libGL.so.1", RTLD_NOW | RTLD_LOCAL);

  template<class T> T load(const char* name) const {
    return reinterpret_cast<T>(library ? dlsym(library, name) : nullptr);
  }

  decltype(&eglGetProcAddress) getProc = load<decltype(&eglGetProcAddress)>("eglGetProcAddress");
  decltype(&eglGetDisplay) getDisplay = load<decltype(&eglGetDisplay)>("eglGetDisplay");
  decltype(&eglInitialize) initialize = load<decltype(&eglInitialize)>("eglInitialize");
  decltype(&eglTerminate) terminate = load<decltype(&eglTerminate)>("eglTerminate");
  decltype(&eglBindAPI) bindApi = load<decltype(&eglBindAPI)>("eglBindAPI");
  decltype(&eglQueryAPI) queryApi = load<decltype(&eglQueryAPI)>("eglQueryAPI");
  decltype(&eglChooseConfig) chooseConfig = load<decltype(&eglChooseConfig)>("eglChooseConfig");
  decltype(&eglCreateContext) createContext = load<decltype(&eglCreateContext)>("eglCreateContext");
  decltype(&eglDestroyContext) destroyContext = load<decltype(&eglDestroyContext)>("eglDestroyContext");
  decltype(&eglCreatePbufferSurface) pbuffer = load<decltype(&eglCreatePbufferSurface)>("eglCreatePbufferSurface");
  decltype(&eglDestroySurface) destroySurface = load<decltype(&eglDestroySurface)>("eglDestroySurface");
  decltype(&eglMakeCurrent) makeCurrent = load<decltype(&eglMakeCurrent)>("eglMakeCurrent");
  decltype(&eglGetCurrentDisplay) currentDisplay = load<decltype(&eglGetCurrentDisplay)>("eglGetCurrentDisplay");
  decltype(&eglGetCurrentContext) currentContext = load<decltype(&eglGetCurrentContext)>("eglGetCurrentContext");
  decltype(&eglGetCurrentSurface) currentSurface = load<decltype(&eglGetCurrentSurface)>("eglGetCurrentSurface");
  EGLDisplay display = EGL_NO_DISPLAY;
  EGLConfig config = nullptr;

  EglDriver() {
    if (!getProc || !getDisplay || !initialize || !terminate || !bindApi || !queryApi || !chooseConfig ||
        !createContext || !destroyContext || !pbuffer || !destroySurface || !makeCurrent ||
        !currentDisplay || !currentContext || !currentSurface) return;
    const auto accept = [&](EGLDisplay candidate) {
      if (candidate == EGL_NO_DISPLAY || !initialize(candidate, nullptr, nullptr)) return false;
      const EGLint attributes[] = {
          EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT, EGL_NONE,
      };
      EGLint count = 0;
      if (!chooseConfig(candidate, attributes, &config, 1, &count) || !count) {
        terminate(candidate);
        return false;
      }
      display = candidate;
      return true;
    };
    const auto platformDisplay = reinterpret_cast<PFNEGLGETPLATFORMDISPLAYEXTPROC>(
        getProc("eglGetPlatformDisplayEXT"));
    if (platformDisplay &&
        accept(platformDisplay(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, nullptr))) return;
    if (accept(getDisplay(EGL_DEFAULT_DISPLAY))) return;
    const auto queryDevices = reinterpret_cast<PFNEGLQUERYDEVICESEXTPROC>(getProc("eglQueryDevicesEXT"));
    std::array<EGLDeviceEXT, 8> devices{};
    EGLint count = 0;
    if (platformDisplay && queryDevices && queryDevices(devices.size(), devices.data(), &count)) {
      for (EGLint i = 0; i < std::min(count, static_cast<EGLint>(devices.size())); ++i) {
        if (accept(platformDisplay(EGL_PLATFORM_DEVICE_EXT, devices[i], nullptr))) return;
      }
    }
  }

  ~EglDriver() {
    if (display != EGL_NO_DISPLAY) terminate(display);
    if (glLibrary) dlclose(glLibrary);
    if (library) dlclose(library);
  }
};

EglDriver& egl() {
  static EglDriver driver;
  return driver;
}
#endif

#ifdef _WIN32
using Context = WglOffscreenContext;
#else
struct Context {
#ifdef __APPLE__
  CGLContextObj handle = nullptr;

  Context() {
    const CGLPixelFormatAttribute attributes[] = {
        kCGLPFAOpenGLProfile, static_cast<CGLPixelFormatAttribute>(kCGLOGLPVersion_Legacy),
        kCGLPFAColorSize, static_cast<CGLPixelFormatAttribute>(32),
        static_cast<CGLPixelFormatAttribute>(0),
    };
    CGLPixelFormatObj format = nullptr;
    GLint count = 0;
    if (CGLChoosePixelFormat(attributes, &format, &count) == kCGLNoError && format) {
      CGLCreateContext(format, nullptr, &handle);
      CGLReleasePixelFormat(format);
    }
  }
  ~Context() { if (handle) CGLReleaseContext(handle); }
  bool isCurrent() const { return CGLGetCurrentContext() == handle; }
  static Proc proc(const char* name) { return reinterpret_cast<Proc>(dlsym(RTLD_DEFAULT, name)); }
  struct Current {
    const CGLContextObj previous = CGLGetCurrentContext();
    const bool bound;
    explicit Current(const Context& context)
        : bound(context.handle && CGLSetCurrentContext(context.handle) == kCGLNoError) {}
    ~Current() { if (bound) CGLSetCurrentContext(previous); }
  };
#else
  EGLContext handle = EGL_NO_CONTEXT;
  EGLSurface surface = EGL_NO_SURFACE;

  Context() {
    auto& driver = egl();
    if (driver.display == EGL_NO_DISPLAY) return;
    const auto api = driver.queryApi();
    if (!driver.bindApi(EGL_OPENGL_API)) return;
    const EGLint size[] = {EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE};
    surface = driver.pbuffer(driver.display, driver.config, size);
    if (surface != EGL_NO_SURFACE)
      handle = driver.createContext(driver.display, driver.config, EGL_NO_CONTEXT, nullptr);
    driver.bindApi(api);
  }
  ~Context() {
    auto& driver = egl();
    if (handle != EGL_NO_CONTEXT) driver.destroyContext(driver.display, handle);
    if (surface != EGL_NO_SURFACE) driver.destroySurface(driver.display, surface);
  }
  bool isCurrent() const { return egl().currentContext() == handle; }
  static Proc proc(const char* name) {
    auto& driver = egl();
    if (const auto address = driver.getProc(name)) return reinterpret_cast<Proc>(address);
    return driver.glLibrary ? reinterpret_cast<Proc>(dlsym(driver.glLibrary, name)) : nullptr;
  }
  struct Current {
    EglDriver& driver = egl();
    const bool available = driver.display != EGL_NO_DISPLAY;
    const EGLenum api = available ? driver.queryApi() : EGL_NONE;
    const EGLDisplay display = available ? driver.currentDisplay() : EGL_NO_DISPLAY;
    const EGLContext previous = available ? driver.currentContext() : EGL_NO_CONTEXT;
    const EGLSurface read = available ? driver.currentSurface(EGL_READ) : EGL_NO_SURFACE;
    const EGLSurface draw = available ? driver.currentSurface(EGL_DRAW) : EGL_NO_SURFACE;
    const bool bound;
    explicit Current(const Context& context)
        : bound(context.handle != EGL_NO_CONTEXT && driver.bindApi(EGL_OPENGL_API) &&
                driver.makeCurrent(driver.display, context.surface, context.surface, context.handle)) {}
    ~Current() {
      if (!available) return;
      driver.bindApi(api);
      if (bound) driver.makeCurrent(display == EGL_NO_DISPLAY ? driver.display : display,
                                   draw, read, previous);
    }
  };
#endif
};
#endif

template<class T>
T loadGl(const char* core, const char* extension = nullptr) {
  auto proc = Context::proc(core);
  if (!proc && extension) proc = Context::proc(extension);
  return reinterpret_cast<T>(proc);
}

// FBO constants and signatures are shared by the core and EXT entry points.
constexpr GLenum framebuffer = 0x8D40;
constexpr GLenum renderbuffer = 0x8D41;
constexpr GLenum colorAttachment = 0x8CE0;
constexpr GLenum framebufferComplete = 0x8CD5;
constexpr GLenum maxRenderbufferSize = 0x84E8;
constexpr GLenum pixelPackBuffer = 0x88EB;
}

struct LegacyGlSurface::Impl {
  const std::thread::id thread = std::this_thread::get_id();
  Context context;
  GLuint fbo = 0;
  GLuint color = 0;
  std::array<std::uint32_t, 2> extent{};
  GLint extentLimit = 0;

  using MakeObjects = void (APIENTRY *)(GLsizei, GLuint*);
  using BindObject = void (APIENTRY *)(GLenum, GLuint);
  using Storage = void (APIENTRY *)(GLenum, GLenum, GLsizei, GLsizei);
  using Attach = void (APIENTRY *)(GLenum, GLenum, GLenum, GLuint);
  using Status = GLenum (APIENTRY *)(GLenum);
  BindObject bindFbo = nullptr;
  BindObject bindRenderbuffer = nullptr;
  BindObject bindBuffer = nullptr;
  Storage storage = nullptr;
  Status status = nullptr;
  decltype(&glGetError) error = nullptr;
  decltype(&glReadBuffer) readBuffer = nullptr;
  decltype(&glDrawBuffer) drawBuffer = nullptr;
  decltype(&glViewport) viewport = nullptr;
  decltype(&glDisable) disable = nullptr;
  decltype(&glColorMask) colorMask = nullptr;
  decltype(&glClearColor) clearColor = nullptr;
  decltype(&glClear) clear = nullptr;
  decltype(&glMatrixMode) matrixMode = nullptr;
  decltype(&glLoadIdentity) identity = nullptr;
  decltype(&glLoadMatrixd) loadMatrix = nullptr;
  decltype(&glPixelStorei) pixelStore = nullptr;
  decltype(&glReadPixels) readPixels = nullptr;
  bool ready = false;

#ifdef _WIN32
  std::future<bool> preparing;
#endif

  explicit Impl(bool defer = false)
#ifdef _WIN32
      : context(Context::DeferredInitialization{})
#endif
  {
#ifdef _WIN32
    if (defer) {
      preparing = std::async(std::launch::async, [this]() noexcept {
        return context.initialize() && setup(true);
      });
      return;
    }
    if (!context.initialize()) return;
#else
    (void)defer;
#endif
    ready = setup();
  }

  bool setup(bool warmReadback = false) {
    const Context::Current current(context);
    if (!current.bound || !initialize()) return false;
    if (warmReadback) {
      // Initialize the driver's clear/readback paths on the 1×1 host FBO.
      // The real viewport remains invocation-budgeted and uses its own pixels.
      std::array<std::uint8_t, 4> pixel{};
      drawBuffer(colorAttachment);
      readBuffer(colorAttachment);
      clearColor(0.f, 0.f, 0.f, 0.f);
      clear(GL_COLOR_BUFFER_BIT);
      readPixels(0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel.data());
    }
    return true;
  }

  bool isPreparing() const noexcept {
#ifdef _WIN32
    return preparing.valid() &&
           preparing.wait_for(std::chrono::seconds(0)) != std::future_status::ready;
#else
    return false;
#endif
  }

  void waitForPreparation() const noexcept {
#ifdef _WIN32
    if (preparing.valid()) preparing.wait();
#endif
  }

  Preparation preparation() {
    assert(thread == std::this_thread::get_id());
#ifdef _WIN32
    if (preparing.valid()) {
      if (isPreparing()) return Preparation::Pending;
      ready = preparing.get();
    }
#endif
    return ready ? Preparation::Ready : Preparation::Unavailable;
  }

  ~Impl() { assert(thread == std::this_thread::get_id()); }

  bool initialize() {
    const auto makeFbo = loadGl<MakeObjects>("glGenFramebuffers", "glGenFramebuffersEXT");
    const auto makeRenderbuffer = loadGl<MakeObjects>("glGenRenderbuffers", "glGenRenderbuffersEXT");
    const auto attach = loadGl<Attach>("glFramebufferRenderbuffer", "glFramebufferRenderbufferEXT");
    bindFbo = loadGl<BindObject>("glBindFramebuffer", "glBindFramebufferEXT");
    bindRenderbuffer = loadGl<BindObject>("glBindRenderbuffer", "glBindRenderbufferEXT");
    bindBuffer = loadGl<BindObject>("glBindBuffer");
    storage = loadGl<Storage>("glRenderbufferStorage", "glRenderbufferStorageEXT");
    status = loadGl<Status>("glCheckFramebufferStatus", "glCheckFramebufferStatusEXT");
    error = loadGl<decltype(error)>("glGetError");
    readBuffer = loadGl<decltype(readBuffer)>("glReadBuffer");
    drawBuffer = loadGl<decltype(drawBuffer)>("glDrawBuffer");
    viewport = loadGl<decltype(viewport)>("glViewport");
    disable = loadGl<decltype(disable)>("glDisable");
    colorMask = loadGl<decltype(colorMask)>("glColorMask");
    clearColor = loadGl<decltype(clearColor)>("glClearColor");
    clear = loadGl<decltype(clear)>("glClear");
    matrixMode = loadGl<decltype(matrixMode)>("glMatrixMode");
    identity = loadGl<decltype(identity)>("glLoadIdentity");
    loadMatrix = loadGl<decltype(loadMatrix)>("glLoadMatrixd");
    pixelStore = loadGl<decltype(pixelStore)>("glPixelStorei");
    readPixels = loadGl<decltype(readPixels)>("glReadPixels");
    if (!makeFbo || !makeRenderbuffer || !attach || !bindFbo || !bindRenderbuffer ||
        !bindBuffer || !storage || !status || !error || !readBuffer || !drawBuffer ||
        !viewport || !disable || !colorMask || !clearColor || !clear || !matrixMode ||
        !identity || !loadMatrix || !pixelStore || !readPixels) return false;
    const auto getInteger = loadGl<decltype(&glGetIntegerv)>("glGetIntegerv");
    if (!getInteger) return false;
    getInteger(maxRenderbufferSize, &extentLimit);
    if (extentLimit <= 0 || error() != GL_NO_ERROR) return false;
    makeFbo(1, &fbo);
    makeRenderbuffer(1, &color);
    if (!fbo || !color) return false;
    bindFbo(framebuffer, fbo);
    bindRenderbuffer(renderbuffer, color);
    storage(renderbuffer, GL_RGBA8, 1, 1);
    attach(framebuffer, colorAttachment, renderbuffer, color);
    return status(framebuffer) == framebufferComplete && error() == GL_NO_ERROR;
  }
};

LegacyGlSurface::LegacyGlSurface(Backing backing) : retainRaster_(backing == Backing::Retained) {}
LegacyGlSurface::~LegacyGlSurface() {
  // The helper borrows Impl. End its loan before Impl begins destruction,
  // then release the window and DC on the thread that acquired them.
  if (impl_) impl_->waitForPreparation();
}

LegacyGlSurface::Preparation LegacyGlSurface::prepare() {
  if (!impl_) impl_ = std::make_unique<Impl>(true);
  return impl_->preparation();
}

bool LegacyGlSurface::isPreparing() const noexcept {
  return impl_ && impl_->isPreparing();
}

bool LegacyGlSurface::withCurrent(Draw action, void* context) {
  if (!impl_ || !action || impl_->thread != std::this_thread::get_id() ||
      impl_->preparation() != Preparation::Ready) return false;
  const Context::Current current(impl_->context);
  return current.bound && action(context) && impl_->context.isCurrent();
}

bool LegacyGlSurface::draw(std::uint32_t width, std::uint32_t height,
                           const std::array<double, 4>& axes, std::uint8_t* rgba,
                           std::size_t bytes, Draw drawBackground, void* context) {
  const auto [left, bottom, right, top] = axes;
  const double spanX = right - left, spanY = top - bottom;
  if (!std::isfinite(spanX) || !std::isfinite(spanY) || spanX <= 0.0 || spanY <= 0.0) return false;
  const double scaleX = 2.0 / spanX, scaleY = 2.0 / spanY;
  const ClipProjection projection{
      scaleX, 0.0, -1.0 - left * scaleX,
      0.0, scaleY, -1.0 - bottom * scaleY,
  };
  return drawProjected(width, height, projection, rgba, bytes, drawBackground, context);
}

bool LegacyGlSurface::drawProjected(std::uint32_t width, std::uint32_t height,
                                    const ClipProjection& projection, std::uint8_t* rgba,
                                    std::size_t bytes, Draw draw, void* context) {
  // Inspector backgrounds keep the existing cache bound. The Viewer lends
  // a budgeted invocation target at its real extent, within the GL limit.
  constexpr std::uint32_t cachedExtentLimit = 2048;
  if (!width || !height ||
      (retainRaster_ && (width > cachedExtentLimit || height > cachedExtentLimit)) ||
      width > std::numeric_limits<std::size_t>::max() / height / 4 ||
      !rgba || !draw || bytes != std::size_t(width) * height * 4 ||
      !std::all_of(projection.begin(), projection.end(), [](double value) { return std::isfinite(value); })) {
    return false;
  }
  const auto [xx, xy, tx, yx, yy, ty] = projection;
  const double determinant = xx * yy - xy * yx;
  if (!std::isfinite(determinant) || determinant == 0.0) return false;
  const std::array<double, 16> clipMatrix{
      xx, yx, 0.0, 0.0, xy, yy, 0.0, 0.0,
      0.0, 0.0, -1.0, 0.0, tx, ty, 0.0, 1.0,
  };
  if (!impl_) impl_ = std::make_unique<Impl>();
  auto& gl = *impl_;
  if (gl.thread != std::this_thread::get_id() || gl.preparation() != Preparation::Ready ||
      width > static_cast<std::uint32_t>(gl.extentLimit) ||
      height > static_cast<std::uint32_t>(gl.extentLimit)) return false;
  const Context::Current current(gl.context);
  if (!current.bound) return false;
  // Clear errors from a previous refused callback. A lost context need not
  // clear its error flag, so the drain has a fixed upper bound.
  for (int attempt = 0; gl.error() != GL_NO_ERROR; ++attempt) {
    if (attempt == 7) return false;
  }

  struct RasterRelease {
    Impl& gl;
    bool release;
    ~RasterRelease() {
      if (!release || !gl.context.isCurrent()) return;
      // Keep the compatibility context and plugin resources, releasing the
      // host's temporary viewport backing before its caller drops the grant.
      gl.bindRenderbuffer(renderbuffer, gl.color);
      gl.storage(renderbuffer, GL_RGBA8, 1, 1);
      gl.extent = {};
    }
  } rasterRelease{gl, !retainRaster_};

  gl.bindFbo(framebuffer, gl.fbo);
  if (gl.extent != std::array<std::uint32_t, 2>{width, height}) {
    gl.bindRenderbuffer(renderbuffer, gl.color);
    gl.storage(renderbuffer, GL_RGBA8, width, height);
    if (gl.status(framebuffer) != framebufferComplete || gl.error() != GL_NO_ERROR) return false;
    gl.extent = {width, height};
  }
  gl.drawBuffer(colorAttachment);
  gl.viewport(0, 0, width, height);
  gl.disable(GL_SCISSOR_TEST);
  gl.disable(GL_DEPTH_TEST);
  gl.disable(GL_STENCIL_TEST);
  gl.disable(GL_BLEND);
  gl.colorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
  gl.clearColor(0.f, 0.f, 0.f, 0.f);
  gl.clear(GL_COLOR_BUFFER_BIT);
  gl.matrixMode(GL_PROJECTION);
  gl.loadMatrix(clipMatrix.data());
  gl.matrixMode(GL_MODELVIEW);
  gl.identity();
  if (gl.error() != GL_NO_ERROR || !draw(context) || !gl.context.isCurrent()) return false;

  // The successful plug-in action and the host readback share a context,
  // including its sticky error flags. GL ignores these rejected commands.
  // State damage and resource or context failures still refuse this Draw.
  for (int attempt = 0;; ++attempt) {
    const auto error = gl.error();
    if (error == GL_NO_ERROR) break;
    if (attempt == 7 || (error != GL_INVALID_ENUM && error != GL_INVALID_VALUE &&
                        error != GL_INVALID_OPERATION)) return false;
  }

  gl.bindFbo(framebuffer, gl.fbo);
  if (gl.status(framebuffer) != framebufferComplete) return false;
  gl.readBuffer(colorAttachment);
  gl.bindBuffer(pixelPackBuffer, 0);
  gl.pixelStore(GL_PACK_ALIGNMENT, 1);
  gl.pixelStore(GL_PACK_ROW_LENGTH, 0);
  gl.pixelStore(GL_PACK_SKIP_ROWS, 0);
  gl.pixelStore(GL_PACK_SKIP_PIXELS, 0);
  if (gl.error() != GL_NO_ERROR) return false;
  gl.readPixels(0, 0, width, height, GL_RGBA, GL_UNSIGNED_BYTE, rgba);
  if (gl.error() != GL_NO_ERROR) return false;
  const auto stride = std::size_t(width) * 4;
  for (std::uint32_t y = 0; y < height / 2; ++y) {
    auto* row = rgba + y * stride;
    std::swap_ranges(row, row + stride, rgba + (height - 1 - y) * stride);
  }
  return true;
}
}
