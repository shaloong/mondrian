// SPDX-License-Identifier: BSD-3-Clause
#include "opencl_gl_bridge.h"

#if defined(_WIN32) || defined(__linux__)
#include "external_output_handle.h"
#include "render.h"

#ifdef _WIN32
#include "wgl_offscreen_context.h"
#else
#include <GL/glx.h>
#include <dlfcn.h>
#endif

#include <algorithm>
#include <cstring>
#include <string_view>
#include <thread>

namespace MondrianOpenFx {
namespace {

#ifdef _WIN32
using SharingContext = WglOffscreenContext;
constexpr std::intptr_t displayProperty = 0x200b; // CL_WGL_HDC_KHR
constexpr GLenum opaqueHandle = 0x9587; // GL_HANDLE_TYPE_OPAQUE_WIN32_EXT
using PlatformHandle = void*;
PlatformHandle platformHandle(const ImportHandle& handle) {
  return reinterpret_cast<void*>(handle.property());
}
constexpr char memoryImport[] = "glImportMemoryWin32HandleEXT";
constexpr char semaphoreImport[] = "glImportSemaphoreWin32HandleEXT";
constexpr char memoryExtension[] = "GL_EXT_memory_object_win32";
constexpr char semaphoreExtension[] = "GL_EXT_semaphore_win32";
#else
constexpr std::intptr_t displayProperty = 0x200a; // CL_GLX_DISPLAY_KHR
constexpr GLenum opaqueHandle = 0x9586; // GL_HANDLE_TYPE_OPAQUE_FD_EXT
using PlatformHandle = int;
PlatformHandle platformHandle(const ImportHandle& handle) {
  return static_cast<int>(handle.property());
}
constexpr char memoryImport[] = "glImportMemoryFdEXT";
constexpr char semaphoreImport[] = "glImportSemaphoreFdEXT";
constexpr char memoryExtension[] = "GL_EXT_memory_object_fd";
constexpr char semaphoreExtension[] = "GL_EXT_semaphore_fd";

class SharingContext {
  void* x11 = dlopen("libX11.so.6", RTLD_NOW | RTLD_LOCAL);
  void* gl = dlopen("libGL.so.1", RTLD_NOW | RTLD_LOCAL);
  template<class T>
  static T load(void* library, const char* name) {
    return library ? reinterpret_cast<T>(dlsym(library, name)) : nullptr;
  }
  decltype(&XCloseDisplay) closeDisplay = load<decltype(closeDisplay)>(x11, "XCloseDisplay");
  decltype(&glXDestroyContext) destroyContext = load<decltype(destroyContext)>(gl, "glXDestroyContext");
  decltype(&glXDestroyPbuffer) destroyPbuffer = load<decltype(destroyPbuffer)>(gl, "glXDestroyPbuffer");
  decltype(&glXMakeContextCurrent) makeCurrent = load<decltype(makeCurrent)>(gl, "glXMakeContextCurrent");
  decltype(&glXGetCurrentContext) currentContext = load<decltype(currentContext)>(gl, "glXGetCurrentContext");
  decltype(&glXGetCurrentDisplay) currentDisplay = load<decltype(currentDisplay)>(gl, "glXGetCurrentDisplay");
  decltype(&glXGetCurrentReadDrawable) currentRead = load<decltype(currentRead)>(gl, "glXGetCurrentReadDrawable");
  decltype(&glXGetCurrentDrawable) currentDraw = load<decltype(currentDraw)>(gl, "glXGetCurrentDrawable");
  decltype(&glXGetProcAddressARB) getProc = load<decltype(getProc)>(gl, "glXGetProcAddressARB");
  GLXPbuffer surface = 0;
public:
  Display* dc = nullptr;
  GLXContext handle = nullptr;

  SharingContext() {
    const auto openDisplay = load<decltype(&XOpenDisplay)>(x11, "XOpenDisplay");
    const auto screen = load<decltype(&XDefaultScreen)>(x11, "XDefaultScreen");
    const auto freeX = load<decltype(&XFree)>(x11, "XFree");
    const auto choose = load<decltype(&glXChooseFBConfig)>(gl, "glXChooseFBConfig");
    const auto createContext = load<decltype(&glXCreateNewContext)>(gl, "glXCreateNewContext");
    const auto createPbuffer = load<decltype(&glXCreatePbuffer)>(gl, "glXCreatePbuffer");
    if (!closeDisplay || !openDisplay || !screen || !freeX || !choose || !createContext ||
        !createPbuffer || !destroyContext || !destroyPbuffer || !makeCurrent || !currentContext ||
        !currentDisplay || !currentRead || !currentDraw || !getProc) return;
    dc = openDisplay(nullptr);
    if (!dc) return;
    const int attributes[]{GLX_DRAWABLE_TYPE, GLX_PBUFFER_BIT, GLX_RENDER_TYPE, GLX_RGBA_BIT, None};
    int count = 0;
    const auto matches = choose(dc, screen(dc), attributes, &count);
    if (!matches) return;
    if (count) {
      const int size[]{GLX_PBUFFER_WIDTH, 1, GLX_PBUFFER_HEIGHT, 1, None};
      surface = createPbuffer(dc, matches[0], size);
      if (surface) handle = createContext(dc, matches[0], GLX_RGBA_TYPE, nullptr, True);
    }
    freeX(matches);
  }
  SharingContext(const SharingContext&) = delete;
  ~SharingContext() {
    if (handle) destroyContext(dc, handle);
    if (surface) destroyPbuffer(dc, surface);
    if (dc) closeDisplay(dc);
    if (gl) dlclose(gl);
    if (x11) dlclose(x11);
  }

  auto proc(const char* name) const {
    return getProc(reinterpret_cast<const GLubyte*>(name));
  }

  struct Current {
    const SharingContext& owner;
    const GLXContext previous;
    Display* const display;
    const GLXDrawable read, draw;
    const bool bound;
    explicit Current(const SharingContext& context)
        : owner(context),
          previous(owner.handle ? owner.currentContext() : nullptr),
          display(owner.handle ? owner.currentDisplay() : nullptr),
          read(owner.handle ? owner.currentRead() : 0),
          draw(owner.handle ? owner.currentDraw() : 0),
          bound(owner.handle && owner.makeCurrent(owner.dc, owner.surface, owner.surface, owner.handle)) {}
    ~Current() {
      if (bound) owner.makeCurrent(display ? display : owner.dc, draw, read, previous);
    }
  };
};
#endif

constexpr GLenum dedicatedMemory = 0x9581; // GL_DEDICATED_MEMORY_OBJECT_EXT
constexpr GLenum deviceUuid = 0x9597; // GL_DEVICE_UUID_EXT
constexpr GLenum driverUuid = 0x9598; // GL_DRIVER_UUID_EXT
constexpr GLenum deviceCount = 0x9596; // GL_NUM_DEVICE_UUIDS_EXT
constexpr GLenum glExtensions = 0x1f03;

bool hasExtension(std::string_view extensions, std::string_view token) {
  for (auto pos = extensions.find(token); pos != std::string_view::npos;
       pos = extensions.find(token, pos + token.size())) {
    if ((!pos || extensions[pos - 1] == ' ') &&
        (pos + token.size() == extensions.size() || extensions[pos + token.size()] == ' ')) return true;
  }
  return false;
}

}

struct OpenClGlBridge::Impl {
  SharingContext context;
  const std::thread::id thread = std::this_thread::get_id();
  bool matches = false;
  template<class T> T load(const char* name) const {
    return reinterpret_cast<T>(context.proc(name));
  }

  using Objects = void (APIENTRY *)(GLsizei, GLuint*);
  using Delete = void (APIENTRY *)(GLsizei, const GLuint*);
  using Parameter = void (APIENTRY *)(GLuint, GLenum, const GLint*);
  using ImportMemory = void (APIENTRY *)(GLuint, std::uint64_t, GLenum, PlatformHandle);
  using ImportSemaphore = void (APIENTRY *)(GLuint, GLenum, PlatformHandle);
  using Storage = void (APIENTRY *)(GLuint, std::intptr_t, GLuint, std::uint64_t);
  using StageStorage = void (APIENTRY *)(GLuint, std::intptr_t, const void*, GLbitfield);
  using Semaphore = void (APIENTRY *)(GLuint, GLuint, const GLuint*, GLuint, const GLuint*, const GLenum*);
  using Copy = void (APIENTRY *)(GLuint, GLuint, std::intptr_t, std::intptr_t, std::intptr_t);
  Objects createMemory = nullptr, createBuffer = nullptr, createSemaphore = nullptr;
  Delete deleteMemory = nullptr, deleteBuffer = nullptr, deleteSemaphore = nullptr;
  Parameter memoryParameter = nullptr;
  ImportMemory importMemory = nullptr;
  ImportSemaphore importSemaphore = nullptr;
  Storage storage = nullptr;
  StageStorage stageStorage = nullptr;
  Semaphore waitSemaphore = nullptr, signalSemaphore = nullptr;
  Copy copy = nullptr;
  decltype(&glFinish) finish = nullptr;
  decltype(&glGetError) error = nullptr;

  explicit Impl(const MondrianOpenFxVulkanDevice& expected) {
    const SharingContext::Current current(context);
    if (!current.bound) return;
    const auto string = load<decltype(&glGetString)>("glGetString");
    const auto integers = load<decltype(&glGetIntegerv)>("glGetIntegerv");
    const auto getUuid = load<void (APIENTRY *)(GLenum, GLubyte*)>("glGetUnsignedBytevEXT");
    const auto getDevice = load<void (APIENTRY *)(GLenum, GLuint, GLubyte*)>("glGetUnsignedBytei_vEXT");
    error = load<decltype(error)>("glGetError");
    if (!string || !integers || !getUuid || !getDevice || !error) return;
    const auto* text = reinterpret_cast<const char*>(string(glExtensions));
    if (!text || !hasExtension(text, memoryExtension) || !hasExtension(text, semaphoreExtension)) return;
    GLubyte driver[16]{};
    getUuid(driverUuid, driver);
    if (error() != GL_NO_ERROR || std::memcmp(driver, expected.driver_uuid, sizeof(driver))) return;
    GLint count = 0;
    integers(deviceCount, &count);
    if (error() != GL_NO_ERROR || count <= 0 || count > 32) return;
    for (GLint i = 0; i < count; ++i) {
      GLubyte device[16]{};
      getDevice(deviceUuid, i, device);
      if (error() != GL_NO_ERROR) return;
      if (!std::memcmp(device, expected.device_uuid, sizeof(device))) {
        matches = bind();
        return;
      }
    }
  }

  bool bind() {
    createMemory = load<Objects>("glCreateMemoryObjectsEXT");
    createBuffer = load<Objects>("glCreateBuffers");
    createSemaphore = load<Objects>("glGenSemaphoresEXT");
    deleteMemory = load<Delete>("glDeleteMemoryObjectsEXT");
    deleteBuffer = load<Delete>("glDeleteBuffers");
    deleteSemaphore = load<Delete>("glDeleteSemaphoresEXT");
    memoryParameter = load<Parameter>("glMemoryObjectParameterivEXT");
    importMemory = load<ImportMemory>(memoryImport);
    importSemaphore = load<ImportSemaphore>(semaphoreImport);
    storage = load<Storage>("glNamedBufferStorageMemEXT");
    stageStorage = load<StageStorage>("glNamedBufferStorage");
    waitSemaphore = load<Semaphore>("glWaitSemaphoreEXT");
    signalSemaphore = load<Semaphore>("glSignalSemaphoreEXT");
    copy = load<Copy>("glCopyNamedBufferSubData");
    finish = load<decltype(finish)>("glFinish");
    return createMemory && createBuffer && createSemaphore && deleteMemory && deleteBuffer &&
        deleteSemaphore && memoryParameter && importMemory && importSemaphore && storage &&
        stageStorage && waitSemaphore && signalSemaphore && copy && finish;
  }
};

OpenClGlBridge::OpenClGlBridge(const MondrianOpenFxVulkanDevice& expected)
    : impl(std::make_unique<Impl>(expected)) {}
OpenClGlBridge::~OpenClGlBridge() = default;
bool OpenClGlBridge::ready() const noexcept { return impl->matches; }

bool OpenClGlBridge::runCurrent(Action action, void* opaque) {
  if (!ready() || impl->thread != std::this_thread::get_id()) return false;
  const SharingContext::Current current(impl->context);
  return current.bound && action(opaque, reinterpret_cast<std::intptr_t>(impl->context.handle),
                                 displayProperty, reinterpret_cast<std::intptr_t>(impl->context.dc));
}

OpenClGlBridge::Output::Output(OpenClGlBridge& owner, std::size_t extent)
    : bridge(owner), bytes(extent) {}

OpenClGlBridge::Output::~Output() {
  auto& gl = *bridge.impl;
  const SharingContext::Current current(gl.context);
  if (!current.bound) return;
  if (stagingBuffer) gl.deleteBuffer(1, &stagingBuffer);
  if (externalBuffer) gl.deleteBuffer(1, &externalBuffer);
  if (semaphore) gl.deleteSemaphore(1, &semaphore);
  if (memory) gl.deleteMemory(1, &memory);
}

bool OpenClGlBridge::Output::importAndWait(const MondrianOpenFxOpenClOutput& loan) {
  auto& gl = *bridge.impl;
  const SharingContext::Current current(gl.context);
  if (!current.bound || gl.error() != GL_NO_ERROR) return false;
  gl.createMemory(1, &memory);
  gl.createSemaphore(1, &semaphore);
  gl.createBuffer(1, &externalBuffer);
  if (!memory || !semaphore || !externalBuffer || gl.error() != GL_NO_ERROR) return false;
  const GLint dedicated = loan.dedicated ? GL_TRUE : GL_FALSE;
  gl.memoryParameter(memory, dedicatedMemory, &dedicated);
  if (gl.error() != GL_NO_ERROR) return false;
  ImportHandle allocation(loan.memory);
  gl.importMemory(memory, loan.allocation_bytes, opaqueHandle, platformHandle(allocation));
  if (gl.error() != GL_NO_ERROR) return false;
  allocation.imported();
  ImportHandle signal(loan.semaphore);
  gl.importSemaphore(semaphore, opaqueHandle, platformHandle(signal));
  if (gl.error() != GL_NO_ERROR) return false;
  signal.imported();
  gl.storage(externalBuffer, bytes, memory, 0);
  if (gl.error() != GL_NO_ERROR) return false;
  gl.waitSemaphore(semaphore, 1, &externalBuffer, 0, nullptr, nullptr);
  gl.finish();
  return gl.error() == GL_NO_ERROR;
}

unsigned OpenClGlBridge::Output::allocateStaging() {
  auto& gl = *bridge.impl;
  // The caller has bound the sharing context while creating the CL object.
  gl.createBuffer(1, &stagingBuffer);
  if (!stagingBuffer || gl.error() != GL_NO_ERROR) return 0;
  gl.stageStorage(stagingBuffer, bytes, nullptr, 0);
  gl.finish();
  return gl.error() == GL_NO_ERROR ? stagingBuffer : 0;
}

bool OpenClGlBridge::Output::signalReturn() noexcept {
  auto& gl = *bridge.impl;
  const SharingContext::Current current(gl.context);
  if (!current.bound || gl.error() != GL_NO_ERROR) return false;
  if (stagingBuffer) {
    gl.copy(stagingBuffer, externalBuffer, 0, 0, bytes);
    if (gl.error() != GL_NO_ERROR) return false;
  }
  gl.signalSemaphore(semaphore, 1, &externalBuffer, 0, nullptr, nullptr);
  gl.finish();
  return gl.error() == GL_NO_ERROR;
}
}
#endif
