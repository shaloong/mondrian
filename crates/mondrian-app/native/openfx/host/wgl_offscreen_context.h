// SPDX-License-Identifier: BSD-3-Clause
#pragma once

#ifdef _WIN32
#include <windows.h>
#include <GL/gl.h>
#include <cstdint>

namespace MondrianOpenFx {
class WglOffscreenContext {
public:
  struct DeferredInitialization {};

  HWND window = nullptr;
  HDC dc = nullptr;
  HGLRC handle = nullptr;

  WglOffscreenContext() : WglOffscreenContext(DeferredInitialization{}) { initialize(); }

  explicit WglOffscreenContext(DeferredInitialization) {
    window = CreateWindowExW(0, L"STATIC", L"", WS_POPUP, 0, 0, 1, 1,
                            nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (window) dc = GetDC(window);
  }

  // Call once, with exclusive use of the DC. Creation and release of the
  // window/DC remain on their owner thread, even when initialization moves.
  bool initialize() {
    if (!dc) return false;
    PIXELFORMATDESCRIPTOR format{};
    format.nSize = sizeof(format);
    format.nVersion = 1;
    format.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL;
    format.iPixelType = PFD_TYPE_RGBA;
    format.cColorBits = 32;
    format.iLayerType = PFD_MAIN_PLANE;
    const int index = ChoosePixelFormat(dc, &format);
    if (index && SetPixelFormat(dc, index, &format)) handle = wglCreateContext(dc);
    return handle != nullptr;
  }
  WglOffscreenContext(const WglOffscreenContext&) = delete;
  ~WglOffscreenContext() {
    if (handle) wglDeleteContext(handle);
    if (dc) ReleaseDC(window, dc);
    if (window) DestroyWindow(window);
  }

  bool isCurrent() const { return wglGetCurrentContext() == handle && wglGetCurrentDC() == dc; }

  static void (*proc(const char* name))() {
    const auto address = wglGetProcAddress(name);
    const auto value = reinterpret_cast<std::uintptr_t>(address);
    if (value > 3 && value != UINTPTR_MAX) return reinterpret_cast<void (*)()>(address);
    return reinterpret_cast<void (*)()>(GetProcAddress(GetModuleHandleW(L"opengl32.dll"), name));
  }

  struct Current {
    const HDC previousDc = wglGetCurrentDC();
    const HGLRC previousContext = wglGetCurrentContext();
    const bool bound;
    explicit Current(const WglOffscreenContext& context)
        : bound(context.handle && wglMakeCurrent(context.dc, context.handle)) {}
    ~Current() { if (bound) wglMakeCurrent(previousDc, previousContext); }
  };
};
}
#endif
